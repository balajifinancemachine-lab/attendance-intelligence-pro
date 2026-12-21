use crate::config::{base_dir, save_config, AppConfig};
use crate::db::{fetch_monthly_report, fetch_raw_punches, get_available_months, get_saved_devices};
use crate::export::{
    export_combined_months_pdf, export_employee_csv, export_employee_pdf, generate_daily_single_a4,
};
use crate::models::{DayRecord, EmployeeReport, MonthlyReportData, RawPunch, SavedDevice};
use crate::pg::test_pg_connection;
use crate::whatsapp::{find_whatsapp_window, focus_hwnd, send_via_whatsapp_app};
use crate::zk::{scan_lan_devices, sync_all_sources};
use anyhow::Result;
use chrono::{Duration as ChronoDuration, Local, NaiveDate};
use eframe::egui::{
    self, Align, Color32, Context, CornerRadius, FontId, Frame, Layout, Margin, RichText,
    ScrollArea, Stroke, TextureHandle, Vec2,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// =============================================================================
// Exact Light Palette (matching AttendanceRegister.pyw)
// =============================================================================
const NAVY: Color32 = Color32::from_rgb(0x17, 0x36, 0x5D);
const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xEB);
const BG: Color32 = Color32::from_rgb(0xF3, 0xF6, 0xFC);
const CARD: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
const SURFACE: Color32 = Color32::from_rgb(0xF8, 0xFA, 0xFD);
const STRIPE: Color32 = Color32::from_rgb(0xF7, 0xF9, 0xFC);
const AMBER_FILL: Color32 = Color32::from_rgb(0xFF, 0xF8, 0xE8);
const AMBER_TEXT: Color32 = Color32::from_rgb(0xB4, 0x53, 0x09);
const GREEN: Color32 = Color32::from_rgb(0x05, 0x96, 0x69);
const GREEN_BG: Color32 = Color32::from_rgb(0xE8, 0xF8, 0xF1);
const GREEN_BORDER: Color32 = Color32::from_rgb(0xA7, 0xF3, 0xD0);
const DARK_GREEN: Color32 = Color32::from_rgb(0x04, 0x78, 0x57);
const RED: Color32 = Color32::from_rgb(0xDC, 0x26, 0x26);
const BORDER: Color32 = Color32::from_rgb(0xD8, 0xE1, 0xED);
const TEXT: Color32 = Color32::from_rgb(0x18, 0x25, 0x38);
const MUTED: Color32 = Color32::from_rgb(0x64, 0x74, 0x8B);
const SELECT_BG: Color32 = Color32::from_rgb(0xE0, 0xEC, 0xFF);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Preview,
    Summary,
    Raw,
    Daily,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DayFilter {
    All,
    Present,
    Missing,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BulkExportMode {
    Separate,
    Combined,
}

enum UiEvent {
    Notify { msg: String, is_error: bool },
    DailyLog(String),
    ScanFinished {
        devices: Vec<SavedDevice>,
        found: Vec<SavedDevice>,
        error: Option<String>,
        auto_sync: bool,
    },
    SyncFinished {
        summary_msg: Option<String>,
        error: Option<String>,
    },
    DailyPreviewReady(PathBuf),
    DailyTaskDone,
    BulkProgress { pct: f32, msg: String },
    BulkDone { last_pdf: PathBuf, msg: String },
    BulkError(String),
    BrowseExportDirResult(String),
}

struct SettingsForm {
    app_title: String,
    register_title: String,
    daily_title: String,
    export_dir: String,
    source_mode: String,
    attsite_ini_path: String,
    pg_host: String,
    pg_port: u16,
    pg_dbname: String,
    pg_user: String,
    pg_password: String,
    manual_device_ip: String,
    zk_port: u16,
    zk_commkey: u32,
    auto_sync_interval_sec: u32,
    whatsapp_phones: String,
    whatsapp_caption_template: String,
    daily_jpg_dpi: u32,
    daily_jpg_quality: u8,
    daily_schedule_time: String,
}

impl SettingsForm {
    fn from_config(c: &AppConfig) -> Self {
        Self {
            app_title: c.app_title.clone(),
            register_title: c.register_title.clone(),
            daily_title: c.daily_title.clone(),
            export_dir: c.export_dir.clone(),
            source_mode: c.source_mode.clone(),
            attsite_ini_path: c.attsite_ini_path.clone(),
            pg_host: c.pg_host.clone(),
            pg_port: c.pg_port,
            pg_dbname: c.pg_dbname.clone(),
            pg_user: c.pg_user.clone(),
            pg_password: c.pg_password.clone(),
            manual_device_ip: c.manual_device_ip.clone(),
            zk_port: c.zk_port,
            zk_commkey: c.zk_commkey,
            auto_sync_interval_sec: c.auto_sync_interval_sec,
            whatsapp_phones: c.whatsapp_phones.join(","),
            whatsapp_caption_template: c.whatsapp_caption_template.clone(),
            daily_jpg_dpi: c.daily_jpg_dpi,
            daily_jpg_quality: c.daily_jpg_quality,
            daily_schedule_time: c.daily_schedule_time.clone(),
        }
    }

    fn apply_to_config(&self, c: &mut AppConfig) {
        c.app_title = non_empty_or(&self.app_title, "Attendance Register Pro");
        c.register_title = non_empty_or(&self.register_title, "MONTHLY ATTENDANCE REGISTER");
        c.daily_title = non_empty_or(&self.daily_title, "DAILY ATTENDANCE");
        c.export_dir = non_empty_or(
            &self.export_dir,
            &base_dir().join("export").to_string_lossy(),
        );
        c.source_mode = non_empty_or(&self.source_mode, "auto");
        c.attsite_ini_path = non_empty_or(&self.attsite_ini_path, r"C:\easytime\attsite.ini");
        c.pg_host = non_empty_or(&self.pg_host, "127.0.0.1");
        c.pg_port = self.pg_port.max(1);
        c.pg_dbname = non_empty_or(&self.pg_dbname, "biotime");
        c.pg_user = non_empty_or(&self.pg_user, "postgres");
        c.pg_password = self.pg_password.clone();
        c.manual_device_ip = self.manual_device_ip.trim().to_string();
        c.zk_port = self.zk_port.max(1);
        c.zk_commkey = self.zk_commkey;
        c.auto_sync_interval_sec = self.auto_sync_interval_sec.clamp(10, 3600);
        c.whatsapp_phones = self
            .whatsapp_phones
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        c.whatsapp_caption_template = if self.whatsapp_caption_template.trim().is_empty() {
            "Daily Attendance\n{date}".to_string()
        } else {
            self.whatsapp_caption_template.clone()
        };
        c.daily_jpg_dpi = self.daily_jpg_dpi.clamp(100, 300);
        c.daily_jpg_quality = self.daily_jpg_quality.clamp(50, 100);
        c.daily_schedule_time = non_empty_or(&self.daily_schedule_time, "23:55");
    }
}

struct BulkDialogState {
    open: bool,
    months: Vec<(i32, u32)>,
    checked: Vec<bool>,
    mode: BulkExportMode,
    filtered_only: bool,
    busy: bool,
    progress: f32,
    progress_text: String,
}

impl Default for BulkDialogState {
    fn default() -> Self {
        Self {
            open: false,
            months: Vec::new(),
            checked: Vec::new(),
            mode: BulkExportMode::Separate,
            filtered_only: false,
            busy: false,
            progress: 0.0,
            progress_text: String::new(),
        }
    }
}

struct AttendanceApp {
    cfg: AppConfig,
    available_months: Vec<(i32, u32)>,
    selected_month_idx: usize,
    report: Option<MonthlyReportData>,
    filtered_employees: Vec<EmployeeReport>,
    selected_emp_idx: usize,
    devices: Vec<SavedDevice>,
    search_query: String,
    active_tab: ActiveTab,
    day_filter: DayFilter,
    last_exported_pdf: Option<PathBuf>,
    last_daily_jpg: Option<PathBuf>,
    daily_texture: Option<TextureHandle>,
    daily_date_str: String,
    daily_phones_str: String,
    daily_logs: Vec<String>,
    daily_busy: bool,
    scan_busy: bool,
    sync_busy: bool,
    sync_lock: Arc<Mutex<()>>,
    last_auto_sync: Instant,
    raw_cache_key: Option<(String, i32, u32)>,
    raw_punches: Vec<RawPunch>,
    raw_error: Option<String>,
    settings_form: SettingsForm,
    bulk: BulkDialogState,
    status_msg: Option<(String, bool, Instant)>,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
}

impl AttendanceApp {
    fn new(cc: &eframe::CreationContext<'_>, cfg: AppConfig) -> Self {
        setup_light_style(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let daily_date_str = Local::now().date_naive().format("%Y-%m-%d").to_string();
        let daily_phones_str = cfg.whatsapp_phones.join(",");
        let settings_form = SettingsForm::from_config(&cfg);

        let mut app = Self {
            cfg,
            available_months: Vec::new(),
            selected_month_idx: 0,
            report: None,
            filtered_employees: Vec::new(),
            selected_emp_idx: 0,
            devices: Vec::new(),
            search_query: String::new(),
            active_tab: ActiveTab::Preview,
            day_filter: DayFilter::All,
            last_exported_pdf: None,
            last_daily_jpg: None,
            daily_texture: None,
            daily_date_str,
            daily_phones_str,
            daily_logs: Vec::new(),
            daily_busy: false,
            scan_busy: false,
            sync_busy: false,
            sync_lock: Arc::new(Mutex::new(())),
            last_auto_sync: Instant::now(),
            raw_cache_key: None,
            raw_punches: Vec::new(),
            raw_error: None,
            settings_form,
            bulk: BulkDialogState::default(),
            status_msg: None,
            tx,
            rx,
        };

        app.load_initial_data(&cc.egui_ctx);
        app
    }

    fn notify(&mut self, msg: impl Into<String>, is_error: bool) {
        let text = msg.into();
        self.status_msg = Some((text, is_error, Instant::now()));
    }

    fn append_daily_log(&mut self, msg: impl Into<String>) {
        let now = Local::now().format("%H:%M:%S");
        self.daily_logs.push(format!("[{now}] {}", msg.into()));
        if self.daily_logs.len() > 500 {
            let drain_count = self.daily_logs.len() - 500;
            self.daily_logs.drain(..drain_count);
        }
    }

    fn update_device_badge_cache(&mut self) {
        if self.cfg.source_mode != "biotime" {
            if let Ok(devs) = get_saved_devices() {
                self.devices = devs;
            }
        }
    }

    fn device_badge_text(&self) -> String {
        if self.cfg.source_mode == "biotime" {
            return format!("BioTime DB ({}:{})", self.cfg.pg_host, self.cfg.pg_port);
        }
        match self.devices.len() {
            0 => "No devices yet — click Scan LAN".to_string(),
            1 => format!("{} ({})", self.devices[0].name, self.devices[0].ip),
            n => format!("{n} ZKTeco Devices"),
        }
    }

    fn load_initial_data(&mut self, ctx: &Context) {
        self.update_device_badge_cache();
        self.refresh_months_and_load();
        if self.cfg.source_mode != "biotime" {
            if self.devices.is_empty() {
                self.start_scan_lan(ctx, true);
            } else {
                self.start_sync_all(ctx);
            }
        }
    }

    fn refresh_months_and_load(&mut self) {
        let prev_ym = self
            .available_months
            .get(self.selected_month_idx)
            .copied();

        match get_available_months(&self.cfg) {
            Ok(months) => {
                self.available_months = months;
                if let Some(prev) = prev_ym {
                    if let Some(pos) = self.available_months.iter().position(|&m| m == prev) {
                        self.selected_month_idx = pos;
                    } else {
                        self.selected_month_idx = 0;
                    }
                } else {
                    self.selected_month_idx = 0;
                }
            }
            Err(e) => {
                self.notify(format!("Database error: {e}"), true);
                return;
            }
        }

        if let Some(&(yr, mo)) = self.available_months.get(self.selected_month_idx) {
            match fetch_monthly_report(&self.cfg, yr, mo) {
                Ok(rep) => {
                    self.report = Some(rep);
                    self.raw_cache_key = None;
                    self.apply_filter();
                }
                Err(e) => {
                    self.notify(format!("Failed to load report: {e}"), true);
                }
            }
        } else {
            self.report = None;
            self.filtered_employees.clear();
            self.selected_emp_idx = 0;
        }
    }

    fn apply_filter(&mut self) {
        let Some(ref rep) = self.report else {
            self.filtered_employees.clear();
            self.selected_emp_idx = 0;
            return;
        };

        let q = self.search_query.trim().to_lowercase();
        if q.is_empty() {
            self.filtered_employees = rep.employees.clone();
        } else {
            self.filtered_employees = rep
                .employees
                .iter()
                .filter(|e| {
                    e.name.to_lowercase().contains(&q) || e.emp_code.to_lowercase().contains(&q)
                })
                .cloned()
                .collect();
        }

        if self.filtered_employees.is_empty() {
            self.selected_emp_idx = 0;
        } else if self.selected_emp_idx >= self.filtered_employees.len() {
            self.selected_emp_idx = self.filtered_employees.len() - 1;
        }
        self.raw_cache_key = None;
    }

    fn ensure_raw_punches_loaded(&mut self) {
        let (Some(ref rep), Some(emp)) = (
            &self.report,
            self.filtered_employees.get(self.selected_emp_idx),
        ) else {
            self.raw_punches.clear();
            self.raw_error = None;
            return;
        };

        let key = (emp.emp_code.clone(), rep.year, rep.month);
        if self.raw_cache_key.as_ref() == Some(&key) {
            return;
        }

        match fetch_raw_punches(&self.cfg, rep.year, rep.month, &emp.emp_code) {
            Ok(rows) => {
                self.raw_punches = rows;
                self.raw_error = None;
            }
            Err(e) => {
                self.raw_punches.clear();
                self.raw_error = Some(format!("{e}"));
            }
        }
        self.raw_cache_key = Some(key);
    }

    fn start_scan_lan(&mut self, ctx: &Context, auto_sync: bool) {
        if self.scan_busy {
            return;
        }
        self.scan_busy = true;
        let port = self.cfg.zk_port;
        let commkey = self.cfg.zk_commkey;
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            match scan_lan_devices(port, commkey) {
                Ok(found) => {
                    let devices = get_saved_devices().unwrap_or_default();
                    let _ = tx.send(UiEvent::ScanFinished {
                        devices,
                        found,
                        error: None,
                        auto_sync,
                    });
                }
                Err(e) => {
                    let devices = get_saved_devices().unwrap_or_default();
                    let _ = tx.send(UiEvent::ScanFinished {
                        devices,
                        found: Vec::new(),
                        error: Some(format!("LAN scan error: {e}")),
                        auto_sync: false,
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn start_sync_all(&mut self, ctx: &Context) {
        if self.sync_busy {
            return;
        }
        self.sync_busy = true;
        let cfg = self.cfg.clone();
        let lock = Arc::clone(&self.sync_lock);
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let Ok(_guard) = lock.try_lock() else {
                let _ = tx.send(UiEvent::SyncFinished {
                    summary_msg: None,
                    error: None,
                });
                ctx.request_repaint();
                return;
            };

            match sync_all_sources(&cfg) {
                Ok(summary) => {
                    if summary.synced_ok > 0 {
                        let mut msg = format!(
                            "Synced {} device(s): {} logs read, {} new punches saved.",
                            summary.synced_ok, summary.total_logs, summary.total_new
                        );
                        if !summary.errors.is_empty() {
                            msg.push_str(&format!(" ({} unreachable)", summary.errors.len()));
                        }
                        let _ = tx.send(UiEvent::SyncFinished {
                            summary_msg: Some(msg),
                            error: None,
                        });
                    } else if !summary.errors.is_empty() {
                        let _ = tx.send(UiEvent::SyncFinished {
                            summary_msg: None,
                            error: Some(format!("Sync failed: {}", summary.errors.join("; "))),
                        });
                    } else {
                        let _ = tx.send(UiEvent::SyncFinished {
                            summary_msg: Some("Refreshed attendance data.".to_string()),
                            error: None,
                        });
                    }
                }
                Err(e) => {
                    let _ = tx.send(UiEvent::SyncFinished {
                        summary_msg: None,
                        error: Some(format!("Sync failed: {e}")),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn export_all_pdf(&mut self) {
        let Some(ref rep) = self.report else {
            return;
        };
        if rep.employees.is_empty() {
            return;
        }
        let dest = self.cfg.export_path().join(format!(
            "Attendance_{}_{:02}_A4_Pages.pdf",
            rep.year, rep.month
        ));
        match export_employee_pdf(
            rep,
            &dest,
            None,
            &self.cfg.register_title,
            &self.cfg.app_title,
        ) {
            Ok(pages) => {
                let fname = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.last_exported_pdf = Some(dest);
                self.notify(format!("Exported {pages}-page A4 PDF: {fname}"), false);
            }
            Err(e) => self.notify(format!("PDF export failed: {e}"), true),
        }
    }

    fn export_current_pdf(&mut self) {
        let (Some(ref rep), Some(emp)) = (
            &self.report,
            self.filtered_employees.get(self.selected_emp_idx),
        ) else {
            return;
        };
        let safe_name: String = emp
            .name
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let safe_name = safe_name.trim_matches('_');
        let safe_name = if safe_name.is_empty() {
            "Employee"
        } else {
            safe_name
        };
        let dest = self.cfg.export_path().join(format!(
            "Attendance_{}_{:02}_{}_{}.pdf",
            rep.year, rep.month, emp.emp_code, safe_name
        ));
        match export_employee_pdf(
            rep,
            &dest,
            Some(std::slice::from_ref(emp)),
            &self.cfg.register_title,
            &self.cfg.app_title,
        ) {
            Ok(_) => {
                let fname = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.last_exported_pdf = Some(dest);
                self.notify(format!("Exported PDF for {}: {fname}", emp.name), false);
            }
            Err(e) => self.notify(format!("Single PDF export failed: {e}"), true),
        }
    }

    fn export_csv(&mut self) {
        let Some(ref rep) = self.report else {
            return;
        };
        if rep.employees.is_empty() {
            return;
        }
        let dest = self.cfg.export_path().join(format!(
            "Attendance_{}_{:02}_Employee_Sections.csv",
            rep.year, rep.month
        ));
        match export_employee_csv(rep, &dest) {
            Ok(rows) => {
                let fname = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.notify(format!("Exported CSV ({rows} daily rows): {fname}"), false);
            }
            Err(e) => self.notify(format!("CSV export failed: {e}"), true),
        }
    }

    fn open_bulk_dialog(&mut self) {
        let months = if self.available_months.is_empty() {
            get_available_months(&self.cfg).unwrap_or_default()
        } else {
            self.available_months.clone()
        };
        if months.is_empty() {
            self.notify("No months available to export.", true);
            return;
        }
        let current_ym = self
            .available_months
            .get(self.selected_month_idx)
            .copied();
        let checked = months
            .iter()
            .map(|&ym| Some(ym) == current_ym || months.len() == 1)
            .collect();
        self.bulk = BulkDialogState {
            open: true,
            months,
            checked,
            mode: BulkExportMode::Separate,
            filtered_only: false,
            busy: false,
            progress: 0.0,
            progress_text: String::new(),
        };
    }

    fn start_bulk_export(&mut self, ctx: &Context) {
        let mut chosen: Vec<(i32, u32)> = self
            .bulk
            .months
            .iter()
            .zip(self.bulk.checked.iter())
            .filter_map(|(&ym, &c)| if c { Some(ym) } else { None })
            .collect();
        if chosen.is_empty() {
            return;
        }
        chosen.sort_unstable();

        let mode = self.bulk.mode;
        let emp_codes_filter: Option<std::collections::HashSet<String>> =
            if self.bulk.filtered_only && !self.search_query.trim().is_empty() {
                Some(
                    self.filtered_employees
                        .iter()
                        .map(|e| e.emp_code.clone())
                        .collect(),
                )
            } else {
                None
            };

        self.bulk.busy = true;
        self.bulk.progress = 0.0;
        self.bulk.progress_text = "Preparing bulk export...".to_string();

        let cfg = self.cfg.clone();
        let export_dir = cfg.export_path();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let total = chosen.len();
            let mut generated_files: Vec<PathBuf> = Vec::new();
            let mut total_pages = 0usize;

            if mode == BulkExportMode::Separate {
                for (idx, &(yr, mo)) in chosen.iter().enumerate() {
                    let pct = ((idx as f32) + 0.5) / (total as f32);
                    let _ = tx.send(UiEvent::BulkProgress {
                        pct,
                        msg: format!("Loading {} {yr} ({}/{total})...", month_name(mo), idx + 1),
                    });
                    ctx.request_repaint();

                    match fetch_monthly_report(&cfg, yr, mo) {
                        Ok(report) => {
                            let subset_vec: Option<Vec<EmployeeReport>> =
                                emp_codes_filter.as_ref().map(|codes| {
                                    report
                                        .employees
                                        .iter()
                                        .filter(|e| codes.contains(&e.emp_code))
                                        .cloned()
                                        .collect()
                                });
                            let is_empty = subset_vec
                                .as_ref()
                                .map(|s| s.is_empty())
                                .unwrap_or_else(|| report.employees.is_empty());
                            if is_empty {
                                continue;
                            }
                            let dest = export_dir.join(format!(
                                "MonthlyAttendanceSummary_{yr}_{mo:02}_Attendance_A4_Pages.pdf"
                            ));
                            match export_employee_pdf(
                                &report,
                                &dest,
                                subset_vec.as_deref(),
                                &cfg.register_title,
                                &cfg.app_title,
                            ) {
                                Ok(pages) => {
                                    generated_files.push(dest);
                                    total_pages += pages;
                                }
                                Err(e) => {
                                    let _ = tx.send(UiEvent::BulkError(format!(
                                        "Bulk PDF export failed: {e}"
                                    )));
                                    ctx.request_repaint();
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(UiEvent::BulkError(format!(
                                "Bulk PDF export failed: {e}"
                            )));
                            ctx.request_repaint();
                            return;
                        }
                    }
                }
            } else {
                let (fy, fm) = chosen[0];
                let (ly, lm) = chosen[chosen.len() - 1];
                let dest = export_dir.join(format!(
                    "MonthlyAttendanceSummary_Bulk_{fy}_{fm:02}_to_{ly}_{lm:02}.pdf"
                ));
                let _ = tx.send(UiEvent::BulkProgress {
                    pct: 0.5,
                    msg: format!("Generating combined {total}-month PDF..."),
                });
                ctx.request_repaint();
                match export_combined_months_pdf(&cfg, &chosen, &dest) {
                    Ok(pages) => {
                        total_pages = pages;
                        generated_files.push(dest);
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::BulkError(format!(
                            "Bulk PDF export failed: {e}"
                        )));
                        ctx.request_repaint();
                        return;
                    }
                }
            }

            if let Some(last_pdf) = generated_files.last().cloned() {
                let fname = last_pdf
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let msg = if mode == BulkExportMode::Combined {
                    format!("Bulk exported {total_pages}-page PDF ({total} months): {fname}")
                } else {
                    format!(
                        "Bulk exported {} monthly PDFs ({total_pages} total pages).",
                        generated_files.len()
                    )
                };
                let _ = tx.send(UiEvent::BulkDone { last_pdf, msg });
            } else {
                let _ = tx.send(UiEvent::BulkError(
                    "No employee records matched for the selected months.".to_string(),
                ));
            }
            ctx.request_repaint();
        });
    }

    fn run_daily_task(&mut self, ctx: &Context, do_sync: bool, do_gen: bool, do_send: bool) {
        if self.daily_busy {
            return;
        }
        let Ok(target_date) = NaiveDate::parse_from_str(self.daily_date_str.trim(), "%Y-%m-%d")
        else {
            self.notify("Target Date must be YYYY-MM-DD (e.g. 2026-12-21).", true);
            return;
        };

        let phones: Vec<String> = self
            .daily_phones_str
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if do_send && phones.is_empty() {
            self.notify("Please enter at least one WhatsApp phone number.", true);
            return;
        }

        self.daily_busy = true;
        self.notify("Running daily task...", false);
        let cfg = self.cfg.clone();
        let existing_jpg = self.last_daily_jpg.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            if do_sync {
                let _ = tx.send(UiEvent::Notify {
                    msg: "Syncing easyTimePro & ZKTeco LAN devices...".to_string(),
                    is_error: false,
                });
                let _ = tx.send(UiEvent::DailyLog(
                    "Syncing easyTimePro & ZKTeco LAN devices...".to_string(),
                ));
                ctx.request_repaint();
                match sync_all_sources(&cfg) {
                    Ok(s) => {
                        let _ = tx.send(UiEvent::DailyLog(format!(
                            "Sync complete: {} source(s), {} logs, {} new.",
                            s.synced_ok, s.total_logs, s.total_new
                        )));
                        let _ = tx.send(UiEvent::SyncFinished {
                            summary_msg: None,
                            error: None,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::DailyLog(format!("Sync warning: {e}")));
                    }
                }
            }

            let mut jpg_path = existing_jpg;
            if do_gen || (do_send && jpg_path.as_ref().is_none_or(|p| !p.exists())) {
                let _ = tx.send(UiEvent::Notify {
                    msg: "Generating Daily A4 JPG...".to_string(),
                    is_error: false,
                });
                let _ = tx.send(UiEvent::DailyLog("Generating Daily A4 JPG...".to_string()));
                ctx.request_repaint();
                match generate_daily_single_a4(&cfg, target_date) {
                    Ok(path) => {
                        let fname = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let _ = tx.send(UiEvent::DailyLog(format!("Generated {fname}")));
                        let _ = tx.send(UiEvent::DailyPreviewReady(path.clone()));
                        jpg_path = Some(path);
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::DailyLog(format!("Generate JPG error: {e}")));
                        let _ = tx.send(UiEvent::Notify {
                            msg: format!("Error: {e}"),
                            is_error: true,
                        });
                        let _ = tx.send(UiEvent::DailyTaskDone);
                        ctx.request_repaint();
                        return;
                    }
                }
            }

            if do_send {
                if let Some(ref jpg) = jpg_path {
                    let date_fmt = target_date.format("%d-%m-%Y").to_string();
                    let caption = cfg.whatsapp_caption_template.replace("{date}", &date_fmt);
                    let mut failures: Vec<String> = Vec::new();
                    for (idx, phone) in phones.iter().enumerate() {
                        let _ = tx.send(UiEvent::Notify {
                            msg: format!("Sending to WhatsApp {phone}..."),
                            is_error: false,
                        });
                        let _ = tx.send(UiEvent::DailyLog(format!(
                            "Sending JPG to WhatsApp {phone}..."
                        )));
                        ctx.request_repaint();
                        match send_via_whatsapp_app(phone, &caption, &[jpg.as_path()]) {
                            Ok(()) => {
                                let _ = tx.send(UiEvent::DailyLog(format!(
                                    "Sent JPG to WhatsApp {phone}"
                                )));
                            }
                            Err(e) => {
                                let err = format!("{phone}: {e}");
                                let _ = tx.send(UiEvent::DailyLog(format!(
                                    "Failed sending to {phone}: {e}"
                                )));
                                failures.push(err);
                            }
                        }
                        if idx + 1 < phones.len() {
                            std::thread::sleep(Duration::from_millis(2500));
                        }
                    }
                    if !failures.is_empty() {
                        let _ = tx.send(UiEvent::Notify {
                            msg: format!("WhatsApp send failed: {}", failures.join("; ")),
                            is_error: true,
                        });
                        let _ = tx.send(UiEvent::DailyTaskDone);
                        ctx.request_repaint();
                        return;
                    }
                }
            }

            let _ = tx.send(UiEvent::Notify {
                msg: "Daily task completed successfully.".to_string(),
                is_error: false,
            });
            let _ = tx.send(UiEvent::DailyTaskDone);
            ctx.request_repaint();
        });
    }

    fn load_daily_texture(&mut self, ctx: &Context, path: &Path) {
        self.last_daily_jpg = Some(path.to_path_buf());
        match image::open(path) {
            Ok(img) => {
                let rgb = img.to_rgb8();
                let size = [rgb.width() as usize, rgb.height() as usize];
                let color_image = egui::ColorImage::from_rgb(size, rgb.as_raw());
                let tex = ctx.load_texture(
                    "daily_jpg_preview",
                    color_image,
                    egui::TextureOptions::LINEAR,
                );
                self.daily_texture = Some(tex);
            }
            Err(e) => {
                self.append_daily_log(format!("Failed to load preview image: {e}"));
            }
        }
    }

    fn process_events(&mut self, ctx: &Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::Notify { msg, is_error } => self.notify(msg, is_error),
                UiEvent::DailyLog(line) => self.append_daily_log(line),
                UiEvent::ScanFinished {
                    devices,
                    found,
                    error,
                    auto_sync,
                } => {
                    self.scan_busy = false;
                    self.devices = devices;
                    if let Some(err) = error {
                        self.notify(err, true);
                    } else if found.is_empty() {
                        self.notify(
                            "No ZKTeco devices found on local LAN (port 4370).",
                            true,
                        );
                    } else {
                        let names: Vec<String> = found
                            .iter()
                            .map(|d| format!("{} ({})", d.name, d.ip))
                            .collect();
                        self.notify(
                            format!("Found {} device(s): {}", found.len(), names.join(", ")),
                            false,
                        );
                        if auto_sync {
                            self.start_sync_all(ctx);
                        }
                    }
                }
                UiEvent::SyncFinished { summary_msg, error } => {
                    self.sync_busy = false;
                    self.update_device_badge_cache();
                    self.refresh_months_and_load();
                    if let Some(err) = error {
                        self.notify(err, true);
                    } else if let Some(msg) = summary_msg {
                        self.notify(msg, false);
                    }
                }
                UiEvent::DailyPreviewReady(path) => {
                    self.load_daily_texture(ctx, &path);
                }
                UiEvent::DailyTaskDone => {
                    self.daily_busy = false;
                }
                UiEvent::BulkProgress { pct, msg } => {
                    self.bulk.progress = pct;
                    self.bulk.progress_text = msg;
                }
                UiEvent::BulkDone { last_pdf, msg } => {
                    self.bulk.busy = false;
                    self.bulk.open = false;
                    self.last_exported_pdf = Some(last_pdf);
                    self.notify(msg, false);
                }
                UiEvent::BulkError(err) => {
                    self.bulk.busy = false;
                    self.notify(err, true);
                }
                UiEvent::BrowseExportDirResult(dir) => {
                    self.settings_form.export_dir = dir;
                }
            }
        }
    }

    fn save_settings_from_form(&mut self) {
        self.settings_form.apply_to_config(&mut self.cfg);
        if let Err(e) = save_config(&self.cfg) {
            self.notify(format!("Failed to save config: {e}"), true);
            return;
        }
        self.daily_phones_str = self.cfg.whatsapp_phones.join(",");
        self.update_device_badge_cache();
        self.refresh_months_and_load();
        self.notify("Settings saved and applied.", false);
    }

    fn reset_settings_defaults(&mut self) {
        let mut cfg = AppConfig::default();
        cfg.seed_pg_from_ini();
        self.cfg = cfg;
        let _ = save_config(&self.cfg);
        self.settings_form = SettingsForm::from_config(&self.cfg);
        self.notify("Settings reset to defaults.", false);
    }

    fn seed_pg_fields_from_ini(&mut self) {
        let mut tmp = AppConfig {
            attsite_ini_path: non_empty_or(
                &self.settings_form.attsite_ini_path,
                r"C:\easytime\attsite.ini",
            ),
            ..AppConfig::default()
        };
        tmp.seed_pg_from_ini();
        self.settings_form.pg_host = tmp.pg_host;
        self.settings_form.pg_port = tmp.pg_port;
        self.settings_form.pg_dbname = tmp.pg_dbname;
        self.settings_form.pg_user = tmp.pg_user;
        self.settings_form.pg_password = tmp.pg_password;
        self.notify("Loaded PostgreSQL fields from attsite.ini.", false);
    }

    fn test_pg_from_settings(&mut self) {
        let tmp = AppConfig {
            pg_host: self.settings_form.pg_host.trim().to_string(),
            pg_port: self.settings_form.pg_port,
            pg_dbname: self.settings_form.pg_dbname.trim().to_string(),
            pg_user: self.settings_form.pg_user.trim().to_string(),
            pg_password: self.settings_form.pg_password.clone(),
            ..AppConfig::default()
        };
        match test_pg_connection(&tmp) {
            Ok(msg) => self.notify(msg, false),
            Err(e) => self.notify(format!("PostgreSQL test failed: {e}"), true),
        }
    }

    fn install_scheduled_task(&mut self) {
        let sched_time = non_empty_or(&self.settings_form.daily_schedule_time, "23:55");
        let valid_time = sched_time.len() == 5
            && sched_time.as_bytes()[2] == b':'
            && sched_time[..2].chars().all(|c| c.is_ascii_digit())
            && sched_time[3..].chars().all(|c| c.is_ascii_digit());
        if !valid_time {
            self.notify(
                "Schedule time must be HH:MM (24-hour), e.g. 23:55.",
                true,
            );
            return;
        }

        let runner_bat = base_dir().join("scripts").join("Run_Daily_WhatsApp_Report.bat");
        let task_cmd = if runner_bat.exists() {
            format!(r#"cmd /c ""{}"""#, runner_bat.display())
        } else if let Ok(exe) = std::env::current_exe() {
            format!(r#""{}" --daily-report"#, exe.display())
        } else {
            self.notify(
                format!("Missing launcher script: {}", runner_bat.display()),
                true,
            );
            return;
        };

        let mut cmd = Command::new("schtasks");
        cmd.args([
            "/Create",
            "/TN",
            "AttendanceDailyWhatsApp1155PM",
            "/TR",
            &task_cmd,
            "/SC",
            "DAILY",
            "/ST",
            &sched_time,
            "/F",
        ]);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        match cmd.output() {
            Ok(out) if out.status.success() => {
                self.notify(
                    format!("Scheduled daily task at {sched_time} successfully."),
                    false,
                );
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let out_s = String::from_utf8_lossy(&out.stdout);
                let msg = if err.trim().is_empty() {
                    out_s.trim().to_string()
                } else {
                    err.trim().to_string()
                };
                self.notify(format!("Task Scheduler error: {msg}"), true);
            }
            Err(e) => self.notify(format!("Task Scheduler error: {e}"), true),
        }
    }

    fn browse_export_dir(&self, ctx: &Context) {
        let initial = self.cfg.export_path().to_string_lossy().into_owned();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let escaped = initial.replace('\'', "''");
            let script = format!(
                "Add-Type -AssemblyName System.Windows.Forms; \
                 $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                 $d.Description = 'Select Export Directory'; \
                 $d.SelectedPath = '{escaped}'; \
                 if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.SelectedPath }}"
            );
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-STA", "-Command", &script]);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            if let Ok(out) = cmd.output() {
                if out.status.success() {
                    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !chosen.is_empty() {
                        let _ = tx.send(UiEvent::BrowseExportDirResult(chosen));
                        ctx.request_repaint();
                    }
                }
            }
        });
    }
}

impl eframe::App for AttendanceApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.process_events(ctx);

        // Auto-sync timer
        if self.cfg.auto_sync_enabled {
            let interval = Duration::from_secs(self.cfg.auto_sync_interval_sec.max(10) as u64);
            if self.last_auto_sync.elapsed() >= interval {
                self.last_auto_sync = Instant::now();
                self.start_sync_all(ctx);
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // Expire status notification after 6 seconds
        if let Some((_, _, at)) = self.status_msg {
            if at.elapsed() >= Duration::from_secs(6) {
                self.status_msg = None;
            }
        }

        self.render_header(ctx);
        self.render_status_bar(ctx);
        self.render_sidebar(ctx);
        self.render_main_workspace(ctx);
        self.render_bulk_modal(ctx);
    }
}

// =============================================================================
// UI Rendering Sections
// =============================================================================

impl AttendanceApp {
    fn render_header(&mut self, ctx: &Context) {
        egui::TopBottomPanel::top("header_bar")
            .frame(
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

                    // Navy icon badge
                    Frame::new()
                        .fill(NAVY)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("AR")
                                    .color(Color32::WHITE)
                                    .strong()
                                    .size(14.0),
                            );
                        });

                    // Title + subtitle
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new(&self.cfg.app_title)
                                .color(TEXT)
                                .strong()
                                .size(15.0),
                        );
                        ui.label(
                            RichText::new(
                                "BioTime DB + ZKTeco LAN + Daily WhatsApp + Settings",
                            )
                            .color(MUTED)
                            .size(11.0),
                        );
                    });

                    // Device / Source badge
                    Frame::new()
                        .fill(GREEN_BG)
                        .stroke(Stroke::new(1.0_f32, GREEN_BORDER))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::symmetric(10, 4))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(self.device_badge_text())
                                    .color(TEXT)
                                    .strong()
                                    .size(12.0),
                            );
                        });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Auto-sync checkbox
                        let auto_label = format!("Auto ({}s)", self.cfg.auto_sync_interval_sec);
                        if ui
                            .checkbox(&mut self.cfg.auto_sync_enabled, auto_label)
                            .changed()
                        {
                            let _ = save_config(&self.cfg);
                            let msg = if self.cfg.auto_sync_enabled {
                                format!(
                                    "Auto-Sync enabled (every {}s).",
                                    self.cfg.auto_sync_interval_sec
                                )
                            } else {
                                "Auto-Sync disabled.".to_string()
                            };
                            self.notify(msg, false);
                        }

                        // Open Export Folder
                        if ui
                            .add(styled_btn("Export Folder", CARD, TEXT, BORDER))
                            .on_hover_text("Open Export Folder")
                            .clicked()
                        {
                            let dir = self.cfg.export_path();
                            let _ = std::fs::create_dir_all(&dir);
                            if let Err(e) = open_path_in_shell(&dir) {
                                self.notify(format!("Could not open export folder: {e}"), true);
                            }
                        }

                        // Open Last PDF
                        if let Some(ref pdf_path) = self.last_exported_pdf.clone() {
                            if ui
                                .add(styled_btn("Open Last PDF", CARD, BLUE, BLUE))
                                .clicked()
                                && pdf_path.exists()
                            {
                                if let Err(e) = open_path_in_shell(pdf_path) {
                                    self.notify(format!("Could not open PDF: {e}"), true);
                                }
                            }
                        }

                        // Export Menu
                        ui.scope(|ui| {
                            let visuals = &mut ui.visuals_mut().widgets;
                            visuals.inactive.weak_bg_fill = GREEN;
                            visuals.inactive.bg_fill = GREEN;
                            visuals.hovered.weak_bg_fill = DARK_GREEN;
                            visuals.hovered.bg_fill = DARK_GREEN;
                            visuals.active.weak_bg_fill = DARK_GREEN;
                            visuals.active.bg_fill = DARK_GREEN;
                            ui.menu_button(
                                RichText::new("Export ▾")
                                    .color(Color32::WHITE)
                                    .strong()
                                    .size(12.5),
                                |ui| {
                                    if ui.button("Export All Staff PDF (This Month)").clicked() {
                                        ui.close_menu();
                                        self.export_all_pdf();
                                    }
                                    if ui.button("Export Current Employee PDF").clicked() {
                                        ui.close_menu();
                                        self.export_current_pdf();
                                    }
                                    if ui.button("Bulk Export Months PDF...").clicked() {
                                        ui.close_menu();
                                        self.open_bulk_dialog();
                                    }
                                    ui.separator();
                                    if ui.button("Export CSV (This Month)").clicked() {
                                        ui.close_menu();
                                        self.export_csv();
                                    }
                                },
                            );
                        });

                        // Sync All
                        let sync_lbl = if self.sync_busy {
                            "Syncing..."
                        } else {
                            "Sync All"
                        };
                        if ui
                            .add_enabled(
                                !self.sync_busy,
                                styled_btn(sync_lbl, BLUE, Color32::WHITE, BLUE),
                            )
                            .clicked()
                        {
                            self.start_sync_all(ctx);
                        }

                        // Scan LAN
                        let scan_lbl = if self.scan_busy {
                            "Scanning..."
                        } else {
                            "Scan LAN"
                        };
                        if ui
                            .add_enabled(
                                !self.scan_busy,
                                styled_btn(scan_lbl, CARD, NAVY, BORDER),
                            )
                            .clicked()
                        {
                            self.start_scan_lan(ctx, false);
                        }

                        // Employee search
                        let search_resp = ui.add_sized(
                            [160.0, 28.0],
                            egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text("Filter employee..."),
                        );
                        if search_resp.changed() {
                            self.apply_filter();
                        }

                        // Month selector
                        let selected_label = self
                            .available_months
                            .get(self.selected_month_idx)
                            .map(|&(y, m)| format!("{} {y}", month_name(m)))
                            .unwrap_or_else(|| "No Months".to_string());
                        let prev_idx = self.selected_month_idx;
                        egui::ComboBox::from_id_salt("month_selector")
                            .width(150.0)
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                for (idx, &(y, m)) in self.available_months.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.selected_month_idx,
                                        idx,
                                        format!("{} {y}", month_name(m)),
                                    );
                                }
                            });
                        if self.selected_month_idx != prev_idx {
                            self.refresh_months_and_load();
                        }
                    });
                });
            });
    }

    fn render_status_bar(&self, ctx: &Context) {
        let Some((ref msg, is_error, _)) = self.status_msg else {
            return;
        };
        let bg = if is_error { RED } else { NAVY };
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                Frame::new()
                    .fill(bg)
                    .inner_margin(Margin::symmetric(14, 6)),
            )
            .show(ctx, |ui| {
                ui.label(RichText::new(msg).color(Color32::WHITE).strong().size(12.5));
            });
    }

    fn render_sidebar(&mut self, ctx: &Context) {
        egui::SidePanel::left("sidebar")
            .exact_width(280.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                // Monthly KPI box
                Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        if let Some(ref rep) = self.report {
                            let emps = &rep.employees;
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} {}",
                                        month_name(rep.month),
                                        rep.year
                                    ))
                                    .color(NAVY)
                                    .strong()
                                    .size(13.0),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("{} Staff", emps.len()))
                                            .color(BLUE)
                                            .strong()
                                            .size(12.0),
                                    );
                                });
                            });
                            ui.add_space(6.0);
                            let total_present: u32 = emps.iter().map(|e| e.present_days).sum();
                            let total_complete: u32 = emps.iter().map(|e| e.complete_days).sum();
                            let total_single: u32 = emps.iter().map(|e| e.single_punch_days).sum();
                            ui.columns(3, |cols| {
                                draw_kpi_chip(
                                    &mut cols[0],
                                    "Present",
                                    &total_present.to_string(),
                                    BLUE,
                                );
                                draw_kpi_chip(
                                    &mut cols[1],
                                    "Complete",
                                    &total_complete.to_string(),
                                    GREEN,
                                );
                                draw_kpi_chip(
                                    &mut cols[2],
                                    "1-Punch",
                                    &total_single.to_string(),
                                    AMBER_TEXT,
                                );
                            });
                        } else {
                            ui.label(RichText::new("No report loaded").color(MUTED).size(12.0));
                        }
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("EMPLOYEES").color(MUTED).strong().size(11.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("Click to preview").color(MUTED).size(11.0));
                    });
                });
                ui.add_space(6.0);

                ScrollArea::vertical().id_salt("emp_sidebar_scroll").show(ui, |ui| {
                    let mut clicked_idx: Option<usize> = None;
                    for (idx, emp) in self.filtered_employees.iter().enumerate() {
                        let selected = idx == self.selected_emp_idx;
                        let bg = if selected { NAVY } else { CARD };
                        let fg = if selected { Color32::WHITE } else { TEXT };
                        let sub_fg = if selected {
                            Color32::from_rgb(0xDB, 0xEA, 0xFE)
                        } else {
                            MUTED
                        };
                        let border = if selected { NAVY } else { BORDER };

                        let resp = Frame::new()
                            .fill(bg)
                            .stroke(Stroke::new(1.0_f32, border))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(format!(
                                        "{}  ({}d)",
                                        emp.name, emp.present_days
                                    ))
                                    .color(fg)
                                    .strong()
                                    .size(12.5),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Code: {} | {} full • {} single",
                                        emp.emp_code, emp.complete_days, emp.single_punch_days
                                    ))
                                    .color(sub_fg)
                                    .size(11.0),
                                );
                            })
                            .response
                            .interact(egui::Sense::click());

                        if resp.clicked() {
                            clicked_idx = Some(idx);
                        }
                        ui.add_space(6.0);
                    }
                    if let Some(idx) = clicked_idx {
                        self.selected_emp_idx = idx;
                        self.raw_cache_key = None;
                    }
                });
            });
    }

    fn render_main_workspace(&mut self, ctx: &Context) {
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(16, 12)))
            .show(ctx, |ui| {
                // Navigation tabs + Day filter chips + Prev/Next employee
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

                    for (tab, label) in [
                        (ActiveTab::Preview, "A4 Register Preview"),
                        (ActiveTab::Summary, "Monthly Summary (All)"),
                        (ActiveTab::Raw, "Raw Device Punches"),
                        (ActiveTab::Daily, "Daily WhatsApp Sender"),
                        (ActiveTab::Settings, "Settings & Config"),
                    ] {
                        let active = self.active_tab == tab;
                        let bg = if active { NAVY } else { CARD };
                        let fg = if active { Color32::WHITE } else { TEXT };
                        let bd = if active { NAVY } else { BORDER };
                        if ui.add(styled_btn(label, bg, fg, bd)).clicked() {
                            self.active_tab = tab;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let total = self.filtered_employees.len();
                        let current = if total == 0 {
                            0
                        } else {
                            self.selected_emp_idx + 1
                        };

                        if ui
                            .add_enabled(
                                total > 0 && self.selected_emp_idx + 1 < total,
                                styled_btn("▶", CARD, TEXT, BORDER),
                            )
                            .clicked()
                        {
                            self.selected_emp_idx += 1;
                            self.raw_cache_key = None;
                        }

                        ui.label(
                            RichText::new(format!("Employee {current} of {total}"))
                                .color(MUTED)
                                .size(12.0),
                        );

                        if ui
                            .add_enabled(
                                self.selected_emp_idx > 0,
                                styled_btn("◀", CARD, TEXT, BORDER),
                            )
                            .clicked()
                        {
                            self.selected_emp_idx -= 1;
                            self.raw_cache_key = None;
                        }

                        if self.active_tab == ActiveTab::Preview {
                            ui.add_space(8.0);
                            for (flt, label) in [
                                (DayFilter::Absent, "Absent"),
                                (DayFilter::Missing, "Missing Punch"),
                                (DayFilter::Present, "Present"),
                                (DayFilter::All, "All Days"),
                            ] {
                                let active = self.day_filter == flt;
                                let bg = if active { BLUE } else { CARD };
                                let fg = if active { Color32::WHITE } else { TEXT };
                                let bd = if active { BLUE } else { BORDER };
                                if ui.add(styled_btn(label, bg, fg, bd)).clicked() {
                                    self.day_filter = flt;
                                }
                            }
                        }
                    });
                });

                ui.add_space(10.0);

                match self.active_tab {
                    ActiveTab::Preview => self.render_preview_tab(ui),
                    ActiveTab::Summary => self.render_summary_tab(ui),
                    ActiveTab::Raw => self.render_raw_tab(ui),
                    ActiveTab::Daily => self.render_daily_tab(ctx, ui),
                    ActiveTab::Settings => self.render_settings_tab(ctx, ui),
                }
            });
    }

    fn render_preview_tab(&self, ui: &mut egui::Ui) {
        let (Some(ref rep), Some(emp)) = (
            &self.report,
            self.filtered_employees.get(self.selected_emp_idx),
        ) else {
            card_frame().show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("No employee records for this month.")
                            .color(MUTED)
                            .size(14.0),
                    );
                });
            });
            return;
        };

        let visible_days: Vec<&DayRecord> = emp
            .days
            .iter()
            .filter(|d| match self.day_filter {
                DayFilter::All => true,
                DayFilter::Present => d.is_present(),
                DayFilter::Missing => d.is_missing(),
                DayFilter::Absent => !d.is_present(),
            })
            .collect();

        let idx = self.selected_emp_idx + 1;
        let total = self.filtered_employees.len();

        ScrollArea::vertical()
            .id_salt("a4_preview_scroll")
            .show(ui, |ui| {
                Frame::new()
                    .fill(CARD)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(22, 18))
                    .show(ui, |ui| {
                        // Navy Banner
                        Frame::new()
                            .fill(NAVY)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(16, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&self.cfg.register_title)
                                                .color(Color32::WHITE)
                                                .strong()
                                                .size(16.0),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "Period: {} to {}",
                                                rep.period_start.format("%d-%m-%y"),
                                                rep.period_end.format("%d-%m-%y")
                                            ))
                                            .color(Color32::from_rgb(0xDB, 0xEA, 0xFE))
                                            .size(11.0),
                                        );
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "Showing {} of {} days",
                                                visible_days.len(),
                                                emp.days.len()
                                            ))
                                            .color(Color32::from_rgb(0xBF, 0xDB, 0xFE))
                                            .size(11.0),
                                        );
                                    });
                                });
                            });

                        ui.add_space(10.0);
                        ui.label(RichText::new(&emp.name).color(TEXT).strong().size(20.0));
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Employee Code: {}", emp.emp_code))
                                    .color(MUTED)
                                    .size(12.0),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("Employee {idx} of {total}"))
                                        .color(MUTED)
                                        .size(12.0),
                                );
                            });
                        });

                        ui.add_space(8.0);
                        ui.columns(5, |cols| {
                            draw_kpi_chip(
                                &mut cols[0],
                                "Present Days",
                                &emp.present_days.to_string(),
                                BLUE,
                            );
                            draw_kpi_chip(
                                &mut cols[1],
                                "Complete (IN+OUT)",
                                &emp.complete_days.to_string(),
                                GREEN,
                            );
                            draw_kpi_chip(
                                &mut cols[2],
                                "Single Punch",
                                &emp.single_punch_days.to_string(),
                                AMBER_TEXT,
                            );
                            draw_kpi_chip(
                                &mut cols[3],
                                "Absent Days",
                                &emp.absent_days.to_string(),
                                RED,
                            );
                            draw_kpi_chip(
                                &mut cols[4],
                                "Total Work Hours",
                                &emp.total_work_str(),
                                NAVY,
                            );
                        });

                        ui.add_space(10.0);

                        // 4-column table: DATE, WEEKDAY, TIME IN, TIME OUT
                        let avail_w = ui.available_width();
                        let col_w = (avail_w / 4.0).max(80.0);
                        Frame::new()
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .corner_radius(CornerRadius::same(6))
                            .show(ui, |ui| {
                                egui::Grid::new("a4_preview_table")
                                    .num_columns(4)
                                    .spacing([0.0, 0.0])
                                    .min_col_width(col_w)
                                    .max_col_width(col_w)
                                    .show(ui, |ui| {
                                        for h in ["DATE", "WEEKDAY", "TIME IN", "TIME OUT"] {
                                            table_header_cell(ui, h, col_w);
                                        }
                                        ui.end_row();

                                        for (r_idx, d) in visible_days.iter().enumerate() {
                                            let row_bg = if d.is_missing() {
                                                AMBER_FILL
                                            } else if r_idx % 2 == 0 {
                                                CARD
                                            } else {
                                                STRIPE
                                            };
                                            let in_col = if d.time_in == "-" {
                                                AMBER_TEXT
                                            } else {
                                                TEXT
                                            };
                                            let out_col = if d.time_out == "-" {
                                                AMBER_TEXT
                                            } else {
                                                TEXT
                                            };
                                            table_body_cell(
                                                ui,
                                                &d.date_str,
                                                row_bg,
                                                TEXT,
                                                col_w,
                                                true,
                                            );
                                            table_body_cell(
                                                ui,
                                                &d.weekday,
                                                row_bg,
                                                TEXT,
                                                col_w,
                                                true,
                                            );
                                            table_body_cell(
                                                ui,
                                                &d.time_in,
                                                row_bg,
                                                in_col,
                                                col_w,
                                                true,
                                            );
                                            table_body_cell(
                                                ui,
                                                &d.time_out,
                                                row_bg,
                                                out_col,
                                                col_w,
                                                true,
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });

                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Source: {}", rep.source_label))
                                    .color(MUTED)
                                    .size(11.0),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("Page {idx} of {total}"))
                                        .color(MUTED)
                                        .size(11.0),
                                );
                            });
                        });
                    });
            });
    }

    fn render_summary_tab(&mut self, ui: &mut egui::Ui) {
        let Some(ref rep) = self.report else {
            card_frame().show(ui, |ui| {
                ui.label(RichText::new("No monthly report loaded.").color(MUTED));
            });
            return;
        };
        let title = format!("Monthly Summary — {} {}", month_name(rep.month), rep.year);
        let mut jump_to: Option<usize> = None;

        card_frame().show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).color(NAVY).strong().size(16.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new("Click any employee row to open A4 preview")
                            .color(MUTED)
                            .size(12.0),
                    );
                });
            });
            ui.add_space(8.0);

            let avail_w = ui.available_width();
            let code_w = 90.0;
            let num_w = ((avail_w - code_w) * 0.11).max(65.0);
            let name_w = (avail_w - code_w - num_w * 5.0).max(150.0);
            let widths = [code_w, name_w, num_w, num_w, num_w, num_w, num_w];

            ScrollArea::vertical()
                .id_salt("summary_table_scroll")
                .show(ui, |ui| {
                    Frame::new()
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .show(ui, |ui| {
                            egui::Grid::new("summary_grid")
                                .num_columns(7)
                                .spacing([0.0, 0.0])
                                .show(ui, |ui| {
                                    for (i, h) in [
                                        "Code",
                                        "Employee Name",
                                        "Present",
                                        "Complete",
                                        "1-Punch",
                                        "Absent",
                                        "Work Hours",
                                    ]
                                    .iter()
                                    .enumerate()
                                    {
                                        table_header_cell(ui, h, widths[i]);
                                    }
                                    ui.end_row();

                                    for (r_idx, emp) in self.filtered_employees.iter().enumerate() {
                                        let row_bg = if r_idx == self.selected_emp_idx {
                                            SELECT_BG
                                        } else if r_idx % 2 == 0 {
                                            CARD
                                        } else {
                                            STRIPE
                                        };
                                        let vals = [
                                            (emp.emp_code.clone(), TEXT, false),
                                            (emp.name.clone(), NAVY, false),
                                            (emp.present_days.to_string(), BLUE, true),
                                            (emp.complete_days.to_string(), GREEN, true),
                                            (emp.single_punch_days.to_string(), AMBER_TEXT, true),
                                            (emp.absent_days.to_string(), RED, true),
                                            (emp.total_work_str(), TEXT, true),
                                        ];
                                        let mut row_clicked = false;
                                        for (c_idx, (val, col, centered)) in vals.iter().enumerate() {
                                            if table_body_cell_clickable(
                                                ui,
                                                val,
                                                row_bg,
                                                *col,
                                                widths[c_idx],
                                                *centered,
                                            ) {
                                                row_clicked = true;
                                            }
                                        }
                                        ui.end_row();
                                        if row_clicked {
                                            jump_to = Some(r_idx);
                                        }
                                    }
                                });
                        });
                });
        });

        if let Some(idx) = jump_to {
            self.selected_emp_idx = idx;
            self.raw_cache_key = None;
            self.active_tab = ActiveTab::Preview;
        }
    }

    fn render_raw_tab(&mut self, ui: &mut egui::Ui) {
        self.ensure_raw_punches_loaded();

        card_frame().show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if let Some(ref err) = self.raw_error {
                ui.label(
                    RichText::new(format!("Failed to load raw punches: {err}"))
                        .color(RED)
                        .strong()
                        .size(15.0),
                );
                return;
            }

            let title = if let Some(emp) = self.filtered_employees.get(self.selected_emp_idx) {
                format!(
                    "Raw Device Punches — {} (Code: {}) • {} punches",
                    emp.name,
                    emp.emp_code,
                    self.raw_punches.len()
                )
            } else {
                "Raw Device Punches".to_string()
            };
            ui.label(RichText::new(title).color(NAVY).strong().size(16.0));
            ui.add_space(8.0);

            let avail_w = ui.available_width();
            let col_w = (avail_w / 5.0).max(90.0);

            ScrollArea::vertical()
                .id_salt("raw_punches_scroll")
                .show(ui, |ui| {
                    Frame::new()
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(CornerRadius::same(6))
                        .show(ui, |ui| {
                            egui::Grid::new("raw_punches_grid")
                                .num_columns(5)
                                .spacing([0.0, 0.0])
                                .min_col_width(col_w)
                                .max_col_width(col_w)
                                .show(ui, |ui| {
                                    for h in
                                        ["Date", "Day", "Time", "Terminal SN", "Synced / Uploaded"]
                                    {
                                        table_header_cell(ui, h, col_w);
                                    }
                                    ui.end_row();

                                    for (r_idx, p) in self.raw_punches.iter().enumerate() {
                                        let row_bg = if r_idx % 2 == 0 { CARD } else { STRIPE };
                                        table_body_cell(ui, &p.date_str, row_bg, TEXT, col_w, true);
                                        table_body_cell(ui, &p.weekday, row_bg, TEXT, col_w, true);
                                        table_body_cell(ui, &p.time_str, row_bg, TEXT, col_w, true);
                                        table_body_cell(
                                            ui,
                                            &p.terminal_sn,
                                            row_bg,
                                            TEXT,
                                            col_w,
                                            false,
                                        );
                                        table_body_cell(
                                            ui,
                                            &p.synced_at,
                                            row_bg,
                                            TEXT,
                                            col_w,
                                            false,
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                });
        });
    }

    fn render_daily_tab(&mut self, ctx: &Context, ui: &mut egui::Ui) {
        // Control card
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                ui.label(RichText::new("Target Date:").color(TEXT));
                ui.add_sized(
                    [115.0, 26.0],
                    egui::TextEdit::singleline(&mut self.daily_date_str).hint_text("YYYY-MM-DD"),
                );
                if ui.add(styled_btn("Today", CARD, TEXT, BORDER)).clicked() {
                    self.daily_date_str = Local::now().date_naive().format("%Y-%m-%d").to_string();
                }
                if ui
                    .add(styled_btn("Yesterday", CARD, TEXT, BORDER))
                    .clicked()
                {
                    let yest = Local::now().date_naive() - ChronoDuration::days(1);
                    self.daily_date_str = yest.format("%Y-%m-%d").to_string();
                }

                ui.add_space(10.0);
                ui.label(RichText::new("WhatsApp Phones:").color(TEXT));
                let phone_w = (ui.available_width() - 10.0).max(200.0);
                ui.add_sized(
                    [phone_w, 26.0],
                    egui::TextEdit::singleline(&mut self.daily_phones_str).hint_text(
                        "Comma-separated with country code, e.g. 919167298798",
                    ),
                );
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                if ui
                    .add_enabled(
                        !self.daily_busy,
                        styled_btn("1. Sync Sources", NAVY, Color32::WHITE, NAVY),
                    )
                    .clicked()
                {
                    self.run_daily_task(ctx, true, false, false);
                }
                if ui
                    .add_enabled(
                        !self.daily_busy,
                        styled_btn("2. Generate A4 JPG", BLUE, Color32::WHITE, BLUE),
                    )
                    .clicked()
                {
                    self.run_daily_task(ctx, false, true, false);
                }
                if ui
                    .add_enabled(
                        !self.daily_busy,
                        styled_btn("3. Send via WhatsApp", GREEN, Color32::WHITE, GREEN),
                    )
                    .clicked()
                {
                    self.run_daily_task(ctx, false, true, true);
                }
                if ui
                    .add_enabled(
                        !self.daily_busy,
                        styled_btn(
                            "Run Full Pipeline (Sync + Generate + Send)",
                            DARK_GREEN,
                            Color32::WHITE,
                            DARK_GREEN,
                        ),
                    )
                    .clicked()
                {
                    self.run_daily_task(ctx, true, true, true);
                }
                if ui
                    .add(styled_btn("Test WhatsApp Window", CARD, TEXT, BORDER))
                    .clicked()
                {
                    match find_whatsapp_window() {
                        Some(hwnd) => match focus_hwnd(hwnd) {
                            Ok(()) => self.notify(
                                format!("WhatsApp Desktop ready and focused (HWND {hwnd})."),
                                false,
                            ),
                            Err(e) => self.notify(
                                format!("WhatsApp focus test failed: {e}"),
                                true,
                            ),
                        },
                        None => self.notify(
                            "WhatsApp Desktop window not found. Open WhatsApp Desktop and sign in.",
                            true,
                        ),
                    }
                }
                if ui
                    .add(styled_btn("Open JPG", CARD, TEXT, BORDER))
                    .clicked()
                {
                    if let Some(ref jpg) = self.last_daily_jpg {
                        if jpg.exists() {
                            if let Err(e) = open_path_in_shell(jpg) {
                                self.notify(format!("Could not open JPG: {e}"), true);
                            }
                        } else {
                            self.notify("Generate a Daily A4 JPG first.", true);
                        }
                    } else {
                        self.notify("Generate a Daily A4 JPG first.", true);
                    }
                }
            });
        });

        ui.add_space(10.0);

        // Split 3:2 preview + log
        let total_w = ui.available_width();
        let total_h = ui.available_height().max(260.0);
        let left_w = ((total_w - 10.0) * 0.6).max(260.0);
        let right_w = (total_w - 10.0 - left_w).max(200.0);

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, total_h),
                Layout::top_down(Align::LEFT),
                |ui| {
                    card_frame().show(ui, |ui| {
                        ui.set_min_size(Vec2::new(left_w - 28.0, total_h - 24.0));
                        ui.label(
                            RichText::new("Generated Daily A4 JPG Preview")
                                .color(NAVY)
                                .strong()
                                .size(13.0),
                        );
                        ui.add_space(6.0);
                        ScrollArea::vertical()
                            .id_salt("daily_jpg_scroll")
                            .show(ui, |ui| {
                                if let Some(ref tex) = self.daily_texture {
                                    let tex_size = tex.size_vec2();
                                    let target_w = (ui.available_width() - 8.0).clamp(240.0, 520.0);
                                    let scale = target_w / tex_size.x.max(1.0);
                                    ui.image((tex.id(), tex_size * scale));
                                } else {
                                    ui.add_space(40.0);
                                    ui.centered_and_justified(|ui| {
                                        ui.label(
                                            RichText::new(
                                                "Click '2. Generate A4 JPG' to preview today's register.",
                                            )
                                            .color(MUTED),
                                        );
                                    });
                                }
                            });
                    });
                },
            );

            ui.allocate_ui_with_layout(
                Vec2::new(right_w, total_h),
                Layout::top_down(Align::LEFT),
                |ui| {
                    card_frame().show(ui, |ui| {
                        ui.set_min_size(Vec2::new(right_w - 28.0, total_h - 24.0));
                        ui.label(
                            RichText::new("Activity Log")
                                .color(NAVY)
                                .strong()
                                .size(13.0),
                        );
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(SURFACE)
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_min_size(Vec2::new(
                                    ui.available_width(),
                                    (total_h - 70.0).max(150.0),
                                ));
                                ScrollArea::vertical()
                                    .id_salt("daily_log_scroll")
                                    .stick_to_bottom(true)
                                    .show(ui, |ui| {
                                        for line in &self.daily_logs {
                                            ui.label(
                                                RichText::new(line)
                                                    .font(FontId::monospace(11.5))
                                                    .color(TEXT),
                                            );
                                        }
                                    });
                            });
                    });
                },
            );
        });
    }

    fn render_settings_tab(&mut self, ctx: &Context, ui: &mut egui::Ui) {
        let mut do_browse = false;
        let mut do_seed_ini = false;
        let mut do_test_pg = false;
        let mut do_sched = false;
        let mut do_reset = false;
        let mut do_save = false;

        ScrollArea::vertical()
            .id_salt("settings_scroll")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;

                // 1. General & Branding
                settings_group(ui, "General & Branding", |ui| {
                    egui::Grid::new("settings_gen_grid")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            form_text_row(
                                ui,
                                "Application Title:",
                                &mut self.settings_form.app_title,
                            );
                            form_text_row(
                                ui,
                                "Monthly Register Heading:",
                                &mut self.settings_form.register_title,
                            );
                            form_text_row(
                                ui,
                                "Daily Report Heading:",
                                &mut self.settings_form.daily_title,
                            );
                            ui.label("Export Directory:");
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [360.0, 26.0],
                                    egui::TextEdit::singleline(&mut self.settings_form.export_dir),
                                );
                                if ui
                                    .add(styled_btn("Browse...", CARD, TEXT, BORDER))
                                    .clicked()
                                {
                                    do_browse = true;
                                }
                            });
                            ui.end_row();
                        });
                });

                // 2. Data Source & BioTime PostgreSQL
                settings_group(ui, "Data Source & BioTime / easyTimePro PostgreSQL", |ui| {
                    egui::Grid::new("settings_pg_grid")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Source Mode:");
                            let mode_label = match self.settings_form.source_mode.as_str() {
                                "biotime" => "BioTime PostgreSQL Direct",
                                "portable" => "Portable SQLite + ZKTeco LAN Only",
                                _ => "Auto (BioTime DB + ZKTeco LAN -> SQLite)",
                            };
                            egui::ComboBox::from_id_salt("settings_source_mode")
                                .width(320.0)
                                .selected_text(mode_label)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.settings_form.source_mode,
                                        "auto".to_string(),
                                        "Auto (BioTime DB + ZKTeco LAN -> SQLite)",
                                    );
                                    ui.selectable_value(
                                        &mut self.settings_form.source_mode,
                                        "biotime".to_string(),
                                        "BioTime PostgreSQL Direct",
                                    );
                                    ui.selectable_value(
                                        &mut self.settings_form.source_mode,
                                        "portable".to_string(),
                                        "Portable SQLite + ZKTeco LAN Only",
                                    );
                                });
                            ui.end_row();

                            form_text_row(
                                ui,
                                "attsite.ini Path:",
                                &mut self.settings_form.attsite_ini_path,
                            );
                            form_text_row(
                                ui,
                                "PostgreSQL Host:",
                                &mut self.settings_form.pg_host,
                            );
                            ui.label("PostgreSQL Port:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings_form.pg_port)
                                    .range(1..=65535),
                            );
                            ui.end_row();
                            form_text_row(
                                ui,
                                "Database Name:",
                                &mut self.settings_form.pg_dbname,
                            );
                            form_text_row(ui, "Username:", &mut self.settings_form.pg_user);
                            ui.label("Password:");
                            ui.add_sized(
                                [360.0, 26.0],
                                egui::TextEdit::singleline(&mut self.settings_form.pg_password)
                                    .password(true),
                            );
                            ui.end_row();
                            ui.label("");
                            ui.horizontal(|ui| {
                                if ui
                                    .add(styled_btn(
                                        "Load from attsite.ini",
                                        CARD,
                                        TEXT,
                                        BORDER,
                                    ))
                                    .clicked()
                                {
                                    do_seed_ini = true;
                                }
                                if ui
                                    .add(styled_btn(
                                        "Test PostgreSQL Connection",
                                        CARD,
                                        TEXT,
                                        BORDER,
                                    ))
                                    .clicked()
                                {
                                    do_test_pg = true;
                                }
                            });
                            ui.end_row();
                        });
                });

                // 3. ZKTeco Devices & Auto-Sync
                settings_group(ui, "ZKTeco Devices & Auto-Sync", |ui| {
                    egui::Grid::new("settings_zk_grid")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("Manual Device IP:");
                            ui.add_sized(
                                [360.0, 26.0],
                                egui::TextEdit::singleline(
                                    &mut self.settings_form.manual_device_ip,
                                )
                                .hint_text("Optional manual IP e.g. 192.168.0.240"),
                            );
                            ui.end_row();

                            ui.label("ZKTeco TCP Port:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings_form.zk_port)
                                    .range(1..=65535),
                            );
                            ui.end_row();

                            ui.label("Device CommKey:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings_form.zk_commkey)
                                    .range(0..=999_999),
                            );
                            ui.end_row();

                            ui.label("Auto-Sync Interval:");
                            ui.add(
                                egui::DragValue::new(
                                    &mut self.settings_form.auto_sync_interval_sec,
                                )
                                .range(10..=3600)
                                .suffix(" seconds"),
                            );
                            ui.end_row();
                        });
                });

                // 4. Daily WhatsApp Report & Task Scheduler
                settings_group(ui, "Daily WhatsApp Report & Task Scheduler", |ui| {
                    egui::Grid::new("settings_wa_grid")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            form_text_row(
                                ui,
                                "Default WhatsApp Phones:",
                                &mut self.settings_form.whatsapp_phones,
                            );
                            ui.label("Caption Template ({date}):");
                            ui.add_sized(
                                [360.0, 64.0],
                                egui::TextEdit::multiline(
                                    &mut self.settings_form.whatsapp_caption_template,
                                ),
                            );
                            ui.end_row();

                            ui.label("Daily JPG DPI:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings_form.daily_jpg_dpi)
                                    .range(100..=300),
                            );
                            ui.end_row();

                            ui.label("Daily JPG Quality:");
                            ui.add(
                                egui::DragValue::new(&mut self.settings_form.daily_jpg_quality)
                                    .range(50..=100),
                            );
                            ui.end_row();

                            ui.label("Daily Schedule Time:");
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [120.0, 26.0],
                                    egui::TextEdit::singleline(
                                        &mut self.settings_form.daily_schedule_time,
                                    )
                                    .hint_text("HH:MM (24-hour, e.g. 23:55)"),
                                );
                                if ui
                                    .add(styled_btn(
                                        "Install / Update Windows Daily Task",
                                        CARD,
                                        TEXT,
                                        BORDER,
                                    ))
                                    .clicked()
                                {
                                    do_sched = true;
                                }
                            });
                            ui.end_row();
                        });
                });

                // Save / Reset
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(styled_btn(
                                "Save & Apply Settings",
                                GREEN,
                                Color32::WHITE,
                                GREEN,
                            ))
                            .clicked()
                        {
                            do_save = true;
                        }
                        if ui
                            .add(styled_btn("Reset to Defaults", CARD, TEXT, BORDER))
                            .clicked()
                        {
                            do_reset = true;
                        }
                    });
                });
            });

        if do_browse {
            self.browse_export_dir(ctx);
        }
        if do_seed_ini {
            self.seed_pg_fields_from_ini();
        }
        if do_test_pg {
            self.test_pg_from_settings();
        }
        if do_sched {
            self.install_scheduled_task();
        }
        if do_reset {
            self.reset_settings_defaults();
        }
        if do_save {
            self.save_settings_from_form();
        }
    }

    fn render_bulk_modal(&mut self, ctx: &Context) {
        if !self.bulk.open {
            return;
        }
        let mut open_flag = self.bulk.open;
        let mut start_export = false;
        let mut close_modal = false;

        egui::Window::new("Bulk Export Monthly PDFs")
            .open(&mut open_flag)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(480.0)
            .min_width(480.0)
            .max_width(480.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Select months to export A4 attendance registers")
                        .color(MUTED)
                        .size(12.0),
                );
                ui.add_space(8.0);

                let selected_cnt = self.bulk.checked.iter().filter(|&&c| c).count();
                ui.horizontal(|ui| {
                    if ui.add(styled_btn("Select All", CARD, TEXT, BORDER)).clicked() {
                        self.bulk.checked.fill(true);
                    }
                    if ui.add(styled_btn("Last 3", CARD, TEXT, BORDER)).clicked() {
                        for (i, c) in self.bulk.checked.iter_mut().enumerate() {
                            *c = i < 3;
                        }
                    }
                    if ui.add(styled_btn("Clear", CARD, TEXT, BORDER)).clicked() {
                        self.bulk.checked.fill(false);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{selected_cnt} of {} selected",
                                self.bulk.months.len()
                            ))
                            .color(NAVY)
                            .strong()
                            .size(12.0),
                        );
                    });
                });

                ui.add_space(8.0);
                Frame::new()
                    .fill(BG)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ScrollArea::vertical()
                            .id_salt("bulk_months_scroll")
                            .max_height(190.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for (idx, &(yr, mo)) in self.bulk.months.iter().enumerate() {
                                    if let Some(checked) = self.bulk.checked.get_mut(idx) {
                                        ui.checkbox(checked, format!("{} {yr}", month_name(mo)));
                                    }
                                }
                            });
                    });

                ui.add_space(8.0);
                Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("Export Format")
                                .color(NAVY)
                                .strong()
                                .size(12.0),
                        );
                        ui.radio_value(
                            &mut self.bulk.mode,
                            BulkExportMode::Separate,
                            "Separate PDF per month (recommended)",
                        );
                        ui.radio_value(
                            &mut self.bulk.mode,
                            BulkExportMode::Combined,
                            "Combined single multi-month PDF",
                        );
                        ui.add_enabled(
                            !self.search_query.trim().is_empty(),
                            egui::Checkbox::new(
                                &mut self.bulk.filtered_only,
                                "Export currently filtered employees only",
                            ),
                        );
                    });

                if self.bulk.busy {
                    ui.add_space(8.0);
                    ui.add(egui::ProgressBar::new(self.bulk.progress).show_percentage());
                    ui.label(RichText::new(&self.bulk.progress_text).color(MUTED).size(12.0));
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.bulk.busy && selected_cnt > 0,
                                styled_btn("Export PDFs", GREEN, Color32::WHITE, GREEN),
                            )
                            .clicked()
                        {
                            start_export = true;
                        }
                        if ui
                            .add_enabled(
                                !self.bulk.busy,
                                styled_btn("Cancel", CARD, TEXT, BORDER),
                            )
                            .clicked()
                        {
                            close_modal = true;
                        }
                    });
                });
            });

        self.bulk.open = open_flag && !close_modal;
        if start_export {
            self.start_bulk_export(ctx);
        }
    }
}

// =============================================================================
// Styling & Layout Helpers
// =============================================================================

fn setup_light_style(ctx: &Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = SURFACE;
    visuals.faint_bg_color = STRIPE;
    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.bg_fill = CARD;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.hovered.bg_fill = SURFACE;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.selection.bg_fill = SELECT_BG;
    visuals.selection.stroke = Stroke::new(1.0_f32, NAVY);
    ctx.set_visuals(visuals);
}

fn card_frame() -> Frame {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
}

fn styled_btn<'a>(
    label: &'a str,
    fill: Color32,
    text_color: Color32,
    border: Color32,
) -> egui::Button<'a> {
    egui::Button::new(RichText::new(label).color(text_color).strong().size(12.5))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(7))
}

fn draw_kpi_chip(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(6, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(value).color(color).strong().size(14.0));
                ui.label(RichText::new(label).color(MUTED).size(10.0));
            });
        });
}

fn table_header_cell(ui: &mut egui::Ui, text: &str, width: f32) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(0.5_f32, BORDER))
        .inner_margin(Margin::symmetric(8, 7))
        .show(ui, |ui| {
            ui.set_min_width((width - 16.0).max(20.0));
            ui.set_max_width((width - 16.0).max(20.0));
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(text).color(TEXT).strong().size(12.0));
            });
        });
}

fn table_body_cell(
    ui: &mut egui::Ui,
    text: &str,
    bg: Color32,
    fg: Color32,
    width: f32,
    centered: bool,
) {
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(0.5_f32, BORDER))
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.set_min_width((width - 16.0).max(20.0));
            ui.set_max_width((width - 16.0).max(20.0));
            if centered {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new(text).color(fg).size(12.0));
                });
            } else {
                ui.label(RichText::new(text).color(fg).size(12.0));
            }
        });
}

fn table_body_cell_clickable(
    ui: &mut egui::Ui,
    text: &str,
    bg: Color32,
    fg: Color32,
    width: f32,
    centered: bool,
) -> bool {
    let resp = Frame::new()
        .fill(bg)
        .stroke(Stroke::new(0.5_f32, BORDER))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_min_width((width - 16.0).max(20.0));
            ui.set_max_width((width - 16.0).max(20.0));
            if centered {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new(text).color(fg).size(12.0));
                });
            } else {
                ui.label(RichText::new(text).color(fg).size(12.0));
            }
        })
        .response
        .interact(egui::Sense::click());
    resp.clicked()
}

fn settings_group(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).color(NAVY).strong().size(13.5));
        ui.add_space(6.0);
        add_contents(ui);
    });
}

fn form_text_row(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.add_sized([360.0, 26.0], egui::TextEdit::singleline(value));
    ui.end_row();
}

fn non_empty_or(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "Unknown",
    }
}

fn open_path_in_shell(path: &Path) -> std::io::Result<()> {
    let path_str = path.to_string_lossy().into_owned();
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", &path_str]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

// =============================================================================
// Entry Point
// =============================================================================

pub fn run_gui(cfg: AppConfig) -> Result<()> {
    let title = format!(
        "{} — Unified Register, Daily Sender & Settings",
        cfg.app_title
    );
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_maximized(true)
            .with_min_inner_size([1020.0, 660.0])
            .with_inner_size([1400.0, 880.0]),
        ..Default::default()
    };

    eframe::run_native(
        &title,
        options,
        Box::new(move |cc| Ok(Box::new(AttendanceApp::new(cc, cfg)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}
