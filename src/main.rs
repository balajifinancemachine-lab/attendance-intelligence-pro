#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod config;
pub mod db;
pub mod export;
pub mod models;
pub mod pg;
pub mod ui;
pub mod whatsapp;
pub mod zk;

use chrono::{Datelike, Local, NaiveDate};
use clap::Parser;
use config::{load_config, log_path};
use log::{LevelFilter, Metadata, Record};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "attendance_register",
    about = "Attendance Register Pro — Unified App & Daily WhatsApp CLI"
)]
struct Cli {
    /// Run daily sync, A4 JPG export & WhatsApp send in CLI mode
    #[arg(long)]
    daily_report: bool,

    /// Run monthly sync, all-staff PDF export (last month by default) & WhatsApp send
    #[arg(long)]
    monthly_report: bool,

    /// Target date YYYY-MM-DD for --daily-report (default: today)
    #[arg(long, default_value = "")]
    date: String,

    /// Target month YYYY-MM for --monthly-report (default: previous month)
    #[arg(long, default_value = "")]
    month: String,

    /// Comma-separated WhatsApp phone numbers (overrides config)
    #[arg(long, default_value = "")]
    phones: String,

    /// Generate report file without sending via WhatsApp
    #[arg(long)]
    no_send: bool,
}

struct RotatingFileLogger {
    path: PathBuf,
    max_bytes: u64,
    backup_count: usize,
    file: Mutex<Option<File>>,
}

impl RotatingFileLogger {
    fn init(path: PathBuf, max_bytes: u64, backup_count: usize) {
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        let logger = Box::new(Self {
            path,
            max_bytes,
            backup_count,
            file: Mutex::new(file),
        });
        if log::set_boxed_logger(logger).is_ok() {
            log::set_max_level(LevelFilter::Info);
        }
    }

    fn rotate_if_needed(&self, guard: &mut Option<File>) {
        let size = guard
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        if size < self.max_bytes {
            return;
        }
        *guard = None;
        for i in (1..self.backup_count).rev() {
            let src = PathBuf::from(format!("{}.{}", self.path.display(), i));
            let dst = PathBuf::from(format!("{}.{}", self.path.display(), i + 1));
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        if self.backup_count >= 1 && self.path.exists() {
            let dst = PathBuf::from(format!("{}.1", self.path.display()));
            let _ = fs::rename(&self.path, &dst);
        }
        *guard = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .ok();
    }
}

impl log::Log for RotatingFileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= LevelFilter::Info
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let now = Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        let line = format!("{} [{}] {}\n", now, record.level(), record.args());
        if let Ok(mut guard) = self.file.lock() {
            self.rotate_if_needed(&mut guard);
            if let Some(ref mut f) = *guard {
                let _ = f.write_all(line.as_bytes());
                let _ = f.flush();
            }
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.file.lock() {
            if let Some(ref mut f) = *guard {
                let _ = f.flush();
            }
        }
    }
}

fn run_daily_cli(cli: &Cli, cfg: &config::AppConfig) -> ExitCode {
    let target_date = if cli.date.trim().is_empty() {
        Local::now().date_naive()
    } else {
        match NaiveDate::parse_from_str(cli.date.trim(), "%Y-%m-%d") {
            Ok(d) => d,
            Err(e) => {
                log::error!("Invalid --date '{}': {}", cli.date, e);
                eprintln!("Invalid --date '{}': {}", cli.date, e);
                return ExitCode::FAILURE;
            }
        }
    };

    let mut sync_note = String::new();
    match zk::sync_all_sources(cfg) {
        Ok(sum) if sum.synced_ok == 0 => {
            let detail = if sum.errors.is_empty() {
                "no sources reachable".to_string()
            } else {
                sum.errors.join("; ")
            };
            log::error!("Daily CLI sync reached 0 sources ({detail}); proceeding with cached data warning.");
            sync_note = " (cached - sync failed)".to_string();
        }
        Ok(sum) if !sum.errors.is_empty() => {
            log::warn!("Daily CLI sync completed with {} error(s): {:?}", sum.errors.len(), sum.errors);
        }
        Ok(_) => {}
        Err(e) => {
            log::error!("Daily CLI sync failed (using cached data): {:#}", e);
            sync_note = " (cached - sync failed)".to_string();
        }
    }

    let jpg_path = match export::generate_daily_single_a4(cfg, target_date) {
        Ok(p) => {
            log::info!("Generated {}", p.file_name().unwrap_or_default().to_string_lossy());
            println!("JPG: {}", p.display());
            p
        }
        Err(e) => {
            log::error!("Daily report CLI failed generating JPG: {:#}", e);
            eprintln!("Failed to generate daily JPG: {:#}", e);
            return ExitCode::FAILURE;
        }
    };

    if !cli.no_send {
        let phones: Vec<String> = if cli.phones.trim().is_empty() {
            cfg.whatsapp_phones.clone()
        } else {
            cli.phones
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let date_formatted = target_date.format("%d-%m-%Y").to_string();
        let caption = format!(
            "{}{}",
            cfg.whatsapp_caption_template.replace("{date}", &date_formatted),
            sync_note
        );
        let mut failures = 0usize;

        if phones.is_empty() {
            log::warn!("No WhatsApp phone numbers configured for daily report; skipping send.");
        }
        for (idx, phone) in phones.iter().enumerate() {
            match whatsapp::send_via_whatsapp_app(phone, &caption, &[jpg_path.as_path()]) {
                Ok(()) => {
                    log::info!("Sent JPG to WhatsApp {}", phone);
                }
                Err(e) => {
                    failures += 1;
                    log::error!("Failed sending JPG to WhatsApp {}: {:#}", phone, e);
                    eprintln!("Failed sending JPG to {}: {:#}", phone, e);
                }
            }
            if idx + 1 < phones.len() {
                std::thread::sleep(Duration::from_millis(2500));
            }
        }
        if failures > 0 {
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}

fn previous_year_month(date: NaiveDate) -> (i32, u32) {
    if date.month() == 1 {
        (date.year() - 1, 12)
    } else {
        (date.year(), date.month() - 1)
    }
}

fn parse_year_month(raw: &str) -> Option<(i32, u32)> {
    let (y_s, m_s) = raw.trim().split_once('-')?;
    let y: i32 = y_s.parse().ok()?;
    let m: u32 = m_s.parse().ok()?;
    if (2000..=2100).contains(&y) && (1..=12).contains(&m) {
        Some((y, m))
    } else {
        None
    }
}

fn run_monthly_cli(cli: &Cli, cfg: &config::AppConfig) -> ExitCode {
    let (year, month) = if cli.month.trim().is_empty() {
        previous_year_month(Local::now().date_naive())
    } else {
        match parse_year_month(cli.month.trim()) {
            Some(ym) => ym,
            None => {
                log::error!("Invalid --month '{}' (expected YYYY-MM)", cli.month);
                eprintln!("Invalid --month '{}' (expected YYYY-MM)", cli.month);
                return ExitCode::FAILURE;
            }
        }
    };

    let mut sync_note = String::new();
    match zk::sync_all_sources(cfg) {
        Ok(sum) if sum.synced_ok == 0 => {
            let detail = if sum.errors.is_empty() {
                "no sources reachable".to_string()
            } else {
                sum.errors.join("; ")
            };
            log::error!("Monthly CLI sync reached 0 sources ({detail}); proceeding with cached data warning.");
            sync_note = " (cached - sync failed)".to_string();
        }
        Ok(sum) if !sum.errors.is_empty() => {
            log::warn!("Monthly CLI sync completed with {} error(s): {:?}", sum.errors.len(), sum.errors);
        }
        Ok(_) => {}
        Err(e) => {
            log::error!("Monthly CLI sync failed (using cached data): {:#}", e);
            sync_note = " (cached - sync failed)".to_string();
        }
    }

    let month_key = format!("{year:04}-{month:02}");
    let pdf_path = cfg
        .export_path()
        .join(format!("AllStaff_Attendance_{month_key}.pdf"));

    match export::export_combined_months_pdf(cfg, &[(year, month)], &pdf_path, None) {
        Ok(pages) => {
            log::info!(
                "Generated monthly all-staff PDF {} ({} page(s))",
                pdf_path.file_name().unwrap_or_default().to_string_lossy(),
                pages
            );
            println!("PDF: {} ({} pages)", pdf_path.display(), pages);
        }
        Err(e) => {
            log::error!("Monthly report CLI failed generating PDF for {}: {:#}", month_key, e);
            eprintln!("Failed to generate monthly PDF for {}: {:#}", month_key, e);
            return ExitCode::FAILURE;
        }
    }

    if !cli.no_send {
        let phones: Vec<String> = if cli.phones.trim().is_empty() {
            cfg.whatsapp_phones.clone()
        } else {
            cli.phones
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        let month_label = NaiveDate::from_ymd_opt(year, month, 1)
            .map(|d| d.format("%B %Y").to_string())
            .unwrap_or_else(|| month_key.clone());
        let caption = format!(
            "{}{}",
            cfg.monthly_whatsapp_caption_template.replace("{month}", &month_label),
            sync_note
        );
        let mut failures = 0usize;

        if phones.is_empty() {
            log::warn!("No WhatsApp phone numbers configured for monthly report; skipping send.");
        }
        for (idx, phone) in phones.iter().enumerate() {
            match whatsapp::send_via_whatsapp_app(phone, &caption, &[pdf_path.as_path()]) {
                Ok(()) => {
                    log::info!("Sent monthly PDF ({}) to WhatsApp {}", month_key, phone);
                }
                Err(e) => {
                    failures += 1;
                    log::error!(
                        "Failed sending monthly PDF ({}) to WhatsApp {}: {:#}",
                        month_key,
                        phone,
                        e
                    );
                    eprintln!("Failed sending monthly PDF to {}: {:#}", phone, e);
                }
            }
            if idx + 1 < phones.len() {
                std::thread::sleep(Duration::from_millis(2500));
            }
        }
        if failures > 0 {
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    RotatingFileLogger::init(log_path(), 512 * 1024, 2);
    let cli = Cli::parse();
    let cfg = load_config();

    if cli.monthly_report {
        return run_monthly_cli(&cli, &cfg);
    }

    if cli.daily_report {
        return run_daily_cli(&cli, &cfg);
    }

    match ui::run_gui(cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("GUI exited with error: {:#}", e);
            eprintln!("GUI error: {:#}", e);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_previous_year_month_rollover() {
        let jan = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        assert_eq!(previous_year_month(jan), (2026, 12));

        let mar = NaiveDate::from_ymd_opt(2027, 3, 1).unwrap();
        assert_eq!(previous_year_month(mar), (2027, 2));
    }

    #[test]
    fn test_parse_year_month() {
        assert_eq!(parse_year_month("2026-12"), Some((2026, 12)));
        assert_eq!(parse_year_month("2026-01"), Some((2026, 1)));
        assert_eq!(parse_year_month("2026-13"), None);
        assert_eq!(parse_year_month("invalid"), None);
    }
}
