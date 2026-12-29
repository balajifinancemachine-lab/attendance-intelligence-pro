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
use std::path::PathBuf;
use std::process::ExitCode;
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

fn rotate_log_if_needed(path: &std::path::Path, max_bytes: u64, backup_count: usize) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() < max_bytes || backup_count == 0 {
        return;
    }
    for i in (1..backup_count).rev() {
        let from = path.with_extension(format!("log.{i}"));
        let to = path.with_extension(format!("log.{}", i + 1));
        if from.exists() {
            let _ = std::fs::rename(&from, &to);
        }
    }
    let first = path.with_extension("log.1");
    let _ = std::fs::rename(path, first);
}

fn init_file_logger(path: PathBuf, max_bytes: u64, backup_count: usize) {
    use flexi_logger::{FileSpec, Logger};
    rotate_log_if_needed(&path, max_bytes, backup_count);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("attendance");
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("log");
    let spec = FileSpec::default()
        .directory(dir)
        .basename(stem)
        .suffix(ext)
        .suppress_timestamp();
    let _ = Logger::try_with_str("info")
        .and_then(|l| {
            l.log_to_file(spec)
                .append()
                .format(|w, now, record| {
                    write!(
                        w,
                        "{} [{}] {}",
                        now.format("%Y-%m-%d %H:%M:%S,%3f"),
                        record.level(),
                        record.args()
                    )
                })
                .start()
        });
}

fn run_daily_cli(cli: &Cli, cfg: &config::AppConfig) -> ExitCode {
    let run_t0 = std::time::Instant::now();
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
        let mut sent_ok = 0usize;

        if phones.is_empty() {
            log::warn!("No WhatsApp phone numbers configured for daily report; skipping send.");
        }
        for (idx, phone) in phones.iter().enumerate() {
            match whatsapp::send_via_whatsapp_app(phone, &caption, &[jpg_path.as_path()]) {
                Ok(()) => {
                    sent_ok += 1;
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
        db::record_report_run(
            "daily",
            &target_date.format("%Y-%m-%d").to_string(),
            failures == 0,
            sent_ok,
            failures,
            &cfg.source_mode,
            "wa-bridge",
            run_t0.elapsed().as_millis() as u64,
            &sync_note,
        );
        if failures > 0 {
            return ExitCode::FAILURE;
        }
    } else {
        db::record_report_run(
            "daily_nosend",
            &target_date.format("%Y-%m-%d").to_string(),
            true,
            0,
            0,
            &cfg.source_mode,
            "",
            run_t0.elapsed().as_millis() as u64,
            &sync_note,
        );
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
    let run_t0 = std::time::Instant::now();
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
        let mut sent_ok = 0usize;

        if phones.is_empty() {
            log::warn!("No WhatsApp phone numbers configured for monthly report; skipping send.");
        }
        for (idx, phone) in phones.iter().enumerate() {
            match whatsapp::send_via_whatsapp_app(phone, &caption, &[pdf_path.as_path()]) {
                Ok(()) => {
                    sent_ok += 1;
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
        db::record_report_run(
            "monthly",
            &month_key,
            failures == 0,
            sent_ok,
            failures,
            &cfg.source_mode,
            "wa-bridge",
            run_t0.elapsed().as_millis() as u64,
            &sync_note,
        );
        if failures > 0 {
            return ExitCode::FAILURE;
        }
    } else {
        db::record_report_run(
            "monthly_nosend",
            &month_key,
            true,
            0,
            0,
            &cfg.source_mode,
            "",
            run_t0.elapsed().as_millis() as u64,
            &sync_note,
        );
    }

    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    init_file_logger(log_path(), 512 * 1024, 2);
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
