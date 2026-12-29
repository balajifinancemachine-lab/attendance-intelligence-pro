use crate::config::{base_dir, save_config, AppConfig};
use crate::db::{fetch_monthly_report, fetch_raw_punches, get_available_months, get_saved_devices};
use crate::export::{
    export_combined_months_pdf, export_employee_csv, export_employee_pdf, generate_daily_single_a4,
};
use crate::models::{EmployeeReport, MonthlyReportData, RawPunch, SavedDevice};
use crate::pg::test_pg_connection;
use crate::whatsapp::{self, send_via_whatsapp_app};
use crate::zk::{scan_lan_devices_with_hint, sync_all_sources};
use anyhow::Result;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::{Local, NaiveDate};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::{Icon, Window, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_ICON_BYTES: &[u8] = include_bytes!("../assets/app.ico");

enum UserEvent {
    IpcCommand(String),
    RefreshAfterDailySync,
    Js {
        ev_type: &'static str,
        payload: Value,
    },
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
    PdfExported {
        path: PathBuf,
        msg: String,
    },
    DailyPreviewReady {
        path: PathBuf,
        data_uri: String,
    },
    DailyTaskDone,
    BulkDone {
        path: PathBuf,
        msg: String,
    },
    BulkError {
        msg: String,
    },
    AutoSyncTick,
}

struct AppState {
    cfg: AppConfig,
    available_months: Vec<(i32, u32)>,
    selected_month: Option<(i32, u32)>,
    report: Option<MonthlyReportData>,
    devices: Vec<SavedDevice>,
    last_exported_pdf: Option<PathBuf>,
    last_daily_jpg: Option<PathBuf>,
    scan_busy: bool,
    sync_busy: bool,
    daily_busy: bool,
    bulk_busy: bool,
    sync_lock: Arc<Mutex<()>>,
    last_auto_sync: Instant,
}

impl AppState {
    fn new(cfg: AppConfig) -> Self {
        Self {
            cfg,
            available_months: Vec::new(),
            selected_month: None,
            report: None,
            devices: Vec::new(),
            last_exported_pdf: None,
            last_daily_jpg: None,
            scan_busy: false,
            sync_busy: false,
            daily_busy: false,
            bulk_busy: false,
            sync_lock: Arc::new(Mutex::new(())),
            last_auto_sync: Instant::now(),
        }
    }

    fn refresh_devices(&mut self) {
        if self.cfg.source_mode != "biotime" {
            match get_saved_devices() {
                Ok(devs) => self.devices = devs,
                Err(e) => log::warn!("Failed to read saved devices: {e}"),
            }
        }
    }

    fn refresh_months_and_report(&mut self) -> Result<()> {
        let prev = self.selected_month;
        let months = get_available_months(&self.cfg)?;
        self.available_months = months;
        self.selected_month = prev
            .filter(|m| self.available_months.contains(m))
            .or_else(|| self.available_months.first().copied());

        if let Some((yr, mo)) = self.selected_month {
            self.report = Some(fetch_monthly_report(&self.cfg, yr, mo)?);
        } else {
            self.report = None;
        }
        Ok(())
    }

    fn notify(&self, proxy: &EventLoopProxy<UserEvent>, msg: impl Into<String>, is_error: bool) {
        send_js(
            proxy,
            "notify",
            json!({ "msg": msg.into(), "is_error": is_error }),
        );
    }

    fn emit_report(&self, proxy: &EventLoopProxy<UserEvent>) {
        let months_json: Vec<[i64; 2]> = self
            .available_months
            .iter()
            .map(|&(y, m)| [y as i64, m as i64])
            .collect();
        let selected_json = self.selected_month.map(|(y, m)| [y as i64, m as i64]);
        let report_json = self.report.as_ref().map(serialize_report);
        send_js(
            proxy,
            "report_loaded",
            json!({
                "months": months_json,
                "selected_month": selected_json,
                "report": report_json,
            }),
        );
    }

    fn emit_devices(&self, proxy: &EventLoopProxy<UserEvent>) {
        send_js(
            proxy,
            "devices_updated",
            json!({ "devices": serialize_devices(&self.devices) }),
        );
    }

    fn handle_ipc(&mut self, raw: &str, proxy: &EventLoopProxy<UserEvent>, window: &Window) {
        let msg: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Invalid IPC JSON: {e}");
                self.notify(proxy, format!("Invalid UI command payload: {e}"), true);
                return;
            }
        };

        let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or("");
        match cmd {
            "init" => self.cmd_init(proxy),
            "select_month" => self.cmd_select_month(&msg, proxy),
            "fetch_raw_punches" => self.cmd_fetch_raw_punches(&msg, proxy),
            "scan_lan" => self.cmd_scan_lan(proxy, false),
            "sync_all" => self.cmd_sync_all(proxy),
            "toggle_auto_sync" => self.cmd_toggle_auto_sync(&msg, proxy),
            "export_all_pdf" => self.cmd_export_all_pdf(&msg, proxy),
            "export_single_pdf" => self.cmd_export_single_pdf(&msg, proxy),
            "export_csv" => self.cmd_export_csv(&msg, proxy),
            "bulk_export_pdf" => self.cmd_bulk_export_pdf(&msg, proxy),
            "open_last_pdf" => self.cmd_open_last_pdf(proxy),
            "open_export_folder" => self.cmd_open_export_folder(proxy),
            "run_daily_task" => self.cmd_run_daily_task(&msg, proxy),
            "test_whatsapp" => self.cmd_test_whatsapp(proxy),
            "open_daily_jpg" => self.cmd_open_daily_jpg(proxy),
            "browse_export_dir" => self.cmd_browse_export_dir(proxy),
            "seed_pg_ini" => self.cmd_seed_pg_ini(&msg, proxy),
            "test_pg" => self.cmd_test_pg(&msg, proxy),
            "install_scheduler" => self.cmd_install_scheduler(&msg, proxy),
            "install_monthly_scheduler" => self.cmd_install_monthly_scheduler(&msg, proxy),
            "run_monthly_now" => self.cmd_run_monthly_now(proxy),
            "save_settings" => self.cmd_save_settings(&msg, proxy, window),
            "reset_settings" => self.cmd_reset_settings(proxy, window),
            other => {
                log::warn!("Unknown IPC command: {other}");
                self.notify(proxy, format!("Unknown command: {other}"), true);
            }
        }
    }

    fn cmd_init(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        self.refresh_devices();
        if let Err(e) = self.refresh_months_and_report() {
            self.notify(proxy, format!("Database error: {e}"), true);
        }

        let months_json: Vec<[i64; 2]> = self
            .available_months
            .iter()
            .map(|&(y, m)| [y as i64, m as i64])
            .collect();
        let selected_json = self.selected_month.map(|(y, m)| [y as i64, m as i64]);
        let report_json = self.report.as_ref().map(serialize_report);

        send_js(
            proxy,
            "init_data",
            json!({
                "config": self.cfg,
                "devices": serialize_devices(&self.devices),
                "months": months_json,
                "selected_month": selected_json,
                "report": report_json,
            }),
        );

        if let Some(ref p) = self.last_exported_pdf {
            send_js(proxy, "last_pdf", json!({ "path": p.to_string_lossy() }));
        }

        if self.cfg.source_mode != "biotime" {
            if self.devices.is_empty() {
                self.cmd_scan_lan(proxy, true);
            } else {
                self.cmd_sync_all(proxy);
            }
        }
    }

    fn cmd_select_month(&mut self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let Some(year) = msg
            .get("year")
            .and_then(Value::as_i64)
            .filter(|&y| (2000..=2100).contains(&y))
            .map(|v| v as i32)
        else {
            self.notify(proxy, "Invalid year selected.", true);
            return;
        };
        let Some(month) = msg
            .get("month")
            .and_then(Value::as_u64)
            .filter(|&m| (1..=12).contains(&m))
            .map(|v| v as u32)
        else {
            self.notify(proxy, "Invalid month selected.", true);
            return;
        };

        self.selected_month = Some((year, month));
        match fetch_monthly_report(&self.cfg, year, month) {
            Ok(rep) => {
                self.report = Some(rep);
                self.emit_report(proxy);
            }
            Err(e) => {
                self.notify(proxy, format!("Failed to load report: {e}"), true);
            }
        }
    }

    fn cmd_fetch_raw_punches(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let Some(year) = msg
            .get("year")
            .and_then(Value::as_i64)
            .filter(|&y| (2000..=2100).contains(&y))
            .map(|v| v as i32)
        else {
            send_js(
                proxy,
                "raw_punches_loaded",
                json!({ "error": "Invalid year." }),
            );
            return;
        };
        let Some(month) = msg
            .get("month")
            .and_then(Value::as_u64)
            .filter(|&m| (1..=12).contains(&m))
            .map(|v| v as u32)
        else {
            send_js(
                proxy,
                "raw_punches_loaded",
                json!({ "error": "Invalid month." }),
            );
            return;
        };
        let emp_code = msg
            .get("emp_code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if emp_code.is_empty() {
            send_js(
                proxy,
                "raw_punches_loaded",
                json!({ "punches": [] }),
            );
            return;
        }

        let cfg = self.cfg.clone();
        let proxy = proxy.clone();
        std::thread::spawn(move || match fetch_raw_punches(&cfg, year, month, &emp_code) {
            Ok(rows) => send_js(
                &proxy,
                "raw_punches_loaded",
                json!({ "punches": serialize_raw_punches(&rows) }),
            ),
            Err(e) => send_js(
                &proxy,
                "raw_punches_loaded",
                json!({ "error": format!("{e}") }),
            ),
        });
    }

    fn cmd_scan_lan(&mut self, proxy: &EventLoopProxy<UserEvent>, auto_sync: bool) {
        if self.scan_busy || self.sync_busy {
            return;
        }
        self.scan_busy = true;
        send_js(proxy, "scan_state", json!({ "busy": true }));

        let port = self.cfg.zk_port;
        let commkey = self.cfg.zk_commkey;
        let manual_ip = self.cfg.manual_device_ip.clone();
        let sync_lock = self.sync_lock.clone();
        let proxy = proxy.clone();

        std::thread::spawn(move || {
            let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
            match scan_lan_devices_with_hint(port, commkey, &manual_ip) {
                Ok(found) => {
                    let devices = get_saved_devices().unwrap_or_default();
                    let _ = proxy.send_event(UserEvent::ScanFinished {
                        devices,
                        found,
                        error: None,
                        auto_sync,
                    });
                }
                Err(e) => {
                    let devices = get_saved_devices().unwrap_or_default();
                    let _ = proxy.send_event(UserEvent::ScanFinished {
                        devices,
                        found: Vec::new(),
                        error: Some(format!("LAN scan error: {e}")),
                        auto_sync: false,
                    });
                }
            }
        });
    }

    fn cmd_sync_all(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        if self.sync_busy {
            return;
        }
        self.sync_busy = true;
        send_js(proxy, "sync_state", json!({ "busy": true }));

        let cfg = self.cfg.clone();
        let lock = Arc::clone(&self.sync_lock);
        let proxy = proxy.clone();

        std::thread::spawn(move || {
            let Ok(_guard) = lock.try_lock() else {
                let _ = proxy.send_event(UserEvent::SyncFinished {
                    summary_msg: None,
                    error: None,
                });
                return;
            };

            match sync_all_sources(&cfg) {
                Ok(summary) => {
                    if summary.synced_ok > 0 {
                        let mut text = format!(
                            "Synced {} device(s): {} logs read, {} new punches saved.",
                            summary.synced_ok, summary.total_logs, summary.total_new
                        );
                        if !summary.errors.is_empty() {
                            text.push_str(&format!(" ({} unreachable)", summary.errors.len()));
                        }
                        let _ = proxy.send_event(UserEvent::SyncFinished {
                            summary_msg: Some(text),
                            error: None,
                        });
                    } else if !summary.errors.is_empty() {
                        let _ = proxy.send_event(UserEvent::SyncFinished {
                            summary_msg: None,
                            error: Some(format!("Sync failed: {}", summary.errors.join("; "))),
                        });
                    } else {
                        let _ = proxy.send_event(UserEvent::SyncFinished {
                            summary_msg: Some("Refreshed attendance data.".to_string()),
                            error: None,
                        });
                    }
                }
                Err(e) => {
                    let _ = proxy.send_event(UserEvent::SyncFinished {
                        summary_msg: None,
                        error: Some(format!("Sync failed: {e}")),
                    });
                }
            }
        });
    }

    fn cmd_toggle_auto_sync(&mut self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let enabled = msg.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        self.cfg.auto_sync_enabled = enabled;
        self.last_auto_sync = Instant::now();
        if let Err(e) = save_config(&self.cfg) {
            self.notify(proxy, format!("Failed to save config: {e}"), true);
            return;
        }
        send_js(proxy, "settings_updated", json!({ "config": self.cfg }));
        let state_lbl = if enabled { "enabled" } else { "disabled" };
        self.notify(
            proxy,
            format!(
                "Auto-sync {state_lbl} (every {}s).",
                self.cfg.auto_sync_interval_sec
            ),
            false,
        );
    }

    fn resolve_report_for_export(&self, msg: &Value) -> Result<MonthlyReportData> {
        let year = msg.get("year").and_then(Value::as_i64).map(|v| v as i32);
        let month = msg
            .get("month")
            .and_then(Value::as_u64)
            .filter(|&m| (1..=12).contains(&m))
            .map(|v| v as u32);

        if let (Some(y), Some(m)) = (year, month) {
            if let Some(ref rep) = self.report {
                if rep.year == y && rep.month == m {
                    return Ok(rep.clone());
                }
            }
            return fetch_monthly_report(&self.cfg, y, m);
        }

        if let Some(ref rep) = self.report {
            return Ok(rep.clone());
        }
        Err(anyhow::anyhow!("No monthly report loaded to export."))
    }

    fn cmd_export_all_pdf(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let rep = match self.resolve_report_for_export(msg) {
            Ok(r) => r,
            Err(e) => {
                self.notify(proxy, format!("PDF export failed: {e}"), true);
                return;
            }
        };
        if rep.employees.is_empty() {
            self.notify(proxy, "No employees in selected month to export.", true);
            return;
        }
        let cfg = self.cfg.clone();
        let proxy = proxy.clone();
        std::thread::spawn(move || {
            let dest = cfg.export_path().join(format!(
                "Attendance_{}_{:02}_A4_Pages.pdf",
                rep.year, rep.month
            ));
            match export_employee_pdf(
                &rep,
                &dest,
                None,
                &cfg.register_title,
                &cfg.app_title,
            ) {
                Ok(pages) => {
                    let fname = dest
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let _ = proxy.send_event(UserEvent::PdfExported {
                        path: dest,
                        msg: format!("Exported {pages}-page A4 PDF: {fname}"),
                    });
                }
                Err(e) => send_js(
                    &proxy,
                    "notify",
                    json!({ "msg": format!("PDF export failed: {e}"), "is_error": true }),
                ),
            }
        });
    }

    fn cmd_export_single_pdf(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let rep = match self.resolve_report_for_export(msg) {
            Ok(r) => r,
            Err(e) => {
                self.notify(proxy, format!("Single PDF export failed: {e}"), true);
                return;
            }
        };
        let emp_code = msg
            .get("emp_code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(emp) = rep.employees.iter().find(|e| e.emp_code == emp_code).cloned() else {
            self.notify(proxy, "Selected employee not found in report.", true);
            return;
        };

        let cfg = self.cfg.clone();
        let proxy = proxy.clone();
        std::thread::spawn(move || {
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
            let safe_code: String = emp
                .emp_code
                .chars()
                .map(|ch| if ch.is_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' })
                .collect();
            let safe_code = safe_code.trim_matches('_');
            let safe_code = if safe_code.is_empty() { "emp" } else { safe_code };
            let dest = cfg.export_path().join(format!(
                "Attendance_{}_{:02}_{}_{}.pdf",
                rep.year, rep.month, safe_code, safe_name
            ));
            match export_employee_pdf(
                &rep,
                &dest,
                Some(std::slice::from_ref(&emp)),
                &cfg.register_title,
                &cfg.app_title,
            ) {
                Ok(_) => {
                    let fname = dest
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let _ = proxy.send_event(UserEvent::PdfExported {
                        path: dest,
                        msg: format!("Exported PDF for {}: {fname}", emp.name),
                    });
                }
                Err(e) => send_js(
                    &proxy,
                    "notify",
                    json!({ "msg": format!("Single PDF export failed: {e}"), "is_error": true }),
                ),
            }
        });
    }

    fn cmd_export_csv(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let rep = match self.resolve_report_for_export(msg) {
            Ok(r) => r,
            Err(e) => {
                self.notify(proxy, format!("CSV export failed: {e}"), true);
                return;
            }
        };
        if rep.employees.is_empty() {
            self.notify(proxy, "No employees in selected month to export.", true);
            return;
        }
        let cfg = self.cfg.clone();
        let proxy = proxy.clone();
        std::thread::spawn(move || {
            let dest = cfg.export_path().join(format!(
                "Attendance_{}_{:02}_Employee_Sections.csv",
                rep.year, rep.month
            ));
            match export_employee_csv(&rep, &dest) {
                Ok(rows) => {
                    let fname = dest
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    send_js(
                        &proxy,
                        "notify",
                        json!({
                            "msg": format!("Exported CSV ({rows} daily rows): {fname}"),
                            "is_error": false
                        }),
                    );
                }
                Err(e) => send_js(
                    &proxy,
                    "notify",
                    json!({ "msg": format!("CSV export failed: {e}"), "is_error": true }),
                ),
            }
        });
    }

    fn cmd_bulk_export_pdf(&mut self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        if self.bulk_busy {
            send_js(
                proxy,
                "bulk_error",
                json!({ "msg": "A bulk export is already running." }),
            );
            return;
        }

        let mut chosen: Vec<(i32, u32)> = msg
            .get("months")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let pair = item.as_array()?;
                        let y = pair.first()?.as_i64()?;
                        let m = pair.get(1)?.as_u64()? as u32;
                        if (2000..=2100).contains(&y) && (1..=12).contains(&m) {
                            Some((y as i32, m))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        if chosen.is_empty() {
            send_js(
                proxy,
                "bulk_error",
                json!({ "msg": "Select at least one month to export." }),
            );
            return;
        }
        chosen.sort_unstable();
        chosen.dedup();

        let mode = msg
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("separate")
            .to_string();
        let emp_codes_filter: Option<HashSet<String>> = msg
            .get("emp_codes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.to_string())
                    .collect::<HashSet<_>>()
            })
            .filter(|s| !s.is_empty());

        self.bulk_busy = true;
        send_js(
            proxy,
            "bulk_progress",
            json!({ "pct": 0.05, "msg": "Preparing bulk export..." }),
        );

        let cfg = self.cfg.clone();
        let export_dir = cfg.export_path();
        let proxy = proxy.clone();

        std::thread::spawn(move || {
            let total = chosen.len();
            let mut generated_files: Vec<PathBuf> = Vec::new();
            let mut total_pages = 0usize;

            if mode == "combined" {
                let (fy, fm) = chosen[0];
                let (ly, lm) = chosen[chosen.len() - 1];
                let dest = export_dir.join(format!(
                    "MonthlyAttendanceSummary_Bulk_{fy}_{fm:02}_to_{ly}_{lm:02}.pdf"
                ));
                send_js(
                    &proxy,
                    "bulk_progress",
                    json!({
                        "pct": 0.5,
                        "msg": format!("Generating combined {total}-month PDF...")
                    }),
                );
                match export_combined_months_pdf(&cfg, &chosen, &dest, emp_codes_filter.as_ref()) {
                    Ok(pages) => {
                        total_pages = pages;
                        generated_files.push(dest);
                    }
                    Err(e) => {
                        let _ = proxy.send_event(UserEvent::BulkError {
                            msg: format!("Bulk PDF export failed: {e}"),
                        });
                        return;
                    }
                }
            } else {
                for (idx, &(yr, mo)) in chosen.iter().enumerate() {
                    let pct = ((idx as f32) + 0.5) / (total as f32);
                    send_js(
                        &proxy,
                        "bulk_progress",
                        json!({
                            "pct": pct,
                            "msg": format!("Loading {} {yr} ({}/{total})...", month_name(mo), idx + 1)
                        }),
                    );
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
                                    let _ = proxy.send_event(UserEvent::BulkError {
                                        msg: format!("Bulk PDF export failed: {e}"),
                                    });
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            let _ = proxy.send_event(UserEvent::BulkError {
                                msg: format!("Bulk PDF export failed: {e}"),
                            });
                            return;
                        }
                    }
                }
            }

            if let Some(last_pdf) = generated_files.last().cloned() {
                let fname = last_pdf
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let msg = if mode == "combined" {
                    format!("Bulk exported {total_pages}-page PDF ({total} months): {fname}")
                } else {
                    format!(
                        "Bulk exported {} monthly PDFs ({total_pages} total pages).",
                        generated_files.len()
                    )
                };
                let _ = proxy.send_event(UserEvent::BulkDone {
                    path: last_pdf,
                    msg,
                });
            } else {
                let _ = proxy.send_event(UserEvent::BulkError {
                    msg: "No employee records matched for the selected months.".to_string(),
                });
            }
        });
    }

    fn cmd_open_last_pdf(&self, proxy: &EventLoopProxy<UserEvent>) {
        match &self.last_exported_pdf {
            Some(path) if path.exists() => {
                if let Err(e) = open_path_in_explorer(path) {
                    self.notify(proxy, format!("Failed to open PDF: {e}"), true);
                }
            }
            _ => self.notify(proxy, "No exported PDF available yet.", true),
        }
    }

    fn cmd_open_export_folder(&self, proxy: &EventLoopProxy<UserEvent>) {
        let dir = self.cfg.export_path();
        if let Err(e) = fs::create_dir_all(&dir) {
            self.notify(proxy, format!("Failed to create export folder: {e}"), true);
            return;
        }
        if let Err(e) = open_path_in_explorer(&dir) {
            self.notify(proxy, format!("Failed to open export folder: {e}"), true);
        }
    }

    fn cmd_run_daily_task(&mut self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        if self.daily_busy {
            return;
        }
        let date_str = msg
            .get("date")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let Ok(target_date) = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d") else {
            self.notify(
                proxy,
                "Target Date must be YYYY-MM-DD (e.g. 2026-12-21).",
                true,
            );
            return;
        };

        let do_sync = msg.get("do_sync").and_then(Value::as_bool).unwrap_or(false);
        let do_gen = msg.get("do_gen").and_then(Value::as_bool).unwrap_or(false);
        let do_send = msg.get("do_send").and_then(Value::as_bool).unwrap_or(false);

        let phones: Vec<String> = msg
            .get("phones")
            .and_then(Value::as_str)
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if do_send && phones.is_empty() {
            self.notify(
                proxy,
                "Please enter at least one WhatsApp phone number.",
                true,
            );
            return;
        }

        self.daily_busy = true;
        send_js(proxy, "daily_state", json!({ "busy": true }));
        self.notify(proxy, "Running daily task...", false);

        let cfg = self.cfg.clone();
        let existing_jpg = self.last_daily_jpg.clone();
        let sync_lock = self.sync_lock.clone();
        let proxy = proxy.clone();

        std::thread::spawn(move || {
            if do_sync {
                send_js(
                    &proxy,
                    "notify",
                    json!({ "msg": "Syncing easyTimePro & ZKTeco LAN devices...", "is_error": false }),
                );
                send_daily_log(&proxy, "Syncing easyTimePro & ZKTeco LAN devices...");
                let sync_res = {
                    let _guard = sync_lock.lock().unwrap_or_else(|e| e.into_inner());
                    sync_all_sources(&cfg)
                };
                match sync_res {
                    Ok(s) => {
                        send_daily_log(
                            &proxy,
                            &format!(
                                "Sync complete: {} source(s), {} logs, {} new.",
                                s.synced_ok, s.total_logs, s.total_new
                            ),
                        );
                        let _ = proxy.send_event(UserEvent::RefreshAfterDailySync);
                    }
                    Err(e) => {
                        send_daily_log(&proxy, &format!("Sync warning: {e}"));
                    }
                }
            }

            let expected_daily_name = format!("Daily_Attendance_{}.jpg", target_date.format("%Y-%m-%d"));
            let mut jpg_path = existing_jpg.filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n == expected_daily_name)
                    .unwrap_or(false)
            });
            if do_gen || (do_send && jpg_path.as_ref().is_none_or(|p| !p.exists())) {
                send_js(
                    &proxy,
                    "notify",
                    json!({ "msg": "Generating Daily A4 JPG...", "is_error": false }),
                );
                send_daily_log(&proxy, "Generating Daily A4 JPG...");
                match generate_daily_single_a4(&cfg, target_date) {
                    Ok(path) => {
                        let fname = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        send_daily_log(&proxy, &format!("Generated {fname}"));
                        match fs::read(&path) {
                            Ok(bytes) => {
                                let b64 = BASE64_STANDARD.encode(&bytes);
                                let data_uri = format!("data:image/jpeg;base64,{b64}");
                                let _ = proxy.send_event(UserEvent::DailyPreviewReady {
                                    path: path.clone(),
                                    data_uri,
                                });
                            }
                            Err(e) => {
                                send_daily_log(
                                    &proxy,
                                    &format!("Failed to read preview JPG: {e}"),
                                );
                            }
                        }
                        jpg_path = Some(path);
                    }
                    Err(e) => {
                        send_daily_log(&proxy, &format!("Generate JPG error: {e}"));
                        send_js(
                            &proxy,
                            "notify",
                            json!({ "msg": format!("Error: {e}"), "is_error": true }),
                        );
                        let _ = proxy.send_event(UserEvent::DailyTaskDone);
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
                        send_js(
                            &proxy,
                            "notify",
                            json!({ "msg": format!("Sending to WhatsApp {phone}..."), "is_error": false }),
                        );
                        send_daily_log(&proxy, &format!("Sending JPG to WhatsApp {phone}..."));
                        match send_via_whatsapp_app(phone, &caption, &[jpg.as_path()]) {
                            Ok(()) => {
                                send_daily_log(
                                    &proxy,
                                    &format!("Sent JPG to WhatsApp {phone}"),
                                );
                            }
                            Err(e) => {
                                send_daily_log(
                                    &proxy,
                                    &format!("Failed sending to {phone}: {e}"),
                                );
                                failures.push(format!("{phone}: {e}"));
                            }
                        }
                        if idx + 1 < phones.len() {
                            std::thread::sleep(Duration::from_millis(2500));
                        }
                    }
                    if !failures.is_empty() {
                        send_js(
                            &proxy,
                            "notify",
                            json!({
                                "msg": format!("WhatsApp send failed: {}", failures.join("; ")),
                                "is_error": true
                            }),
                        );
                        let _ = proxy.send_event(UserEvent::DailyTaskDone);
                        return;
                    }
                }
            }

            send_js(
                &proxy,
                "notify",
                json!({ "msg": "Daily task completed successfully.", "is_error": false }),
            );
            let _ = proxy.send_event(UserEvent::DailyTaskDone);
        });
    }

    fn cmd_test_whatsapp(&self, proxy: &EventLoopProxy<UserEvent>) {
        let p = proxy.clone();
        std::thread::spawn(move || match whatsapp::check_wa_bridge_status() {
            Ok(msg) => {
                send_js(&p, "notify", json!({ "msg": msg, "is_error": false }));
            }
            Err(e) => {
                send_js(
                    &p,
                    "notify",
                    json!({ "msg": format!("WA Bridge test failed: {e}"), "is_error": true }),
                );
            }
        });
    }

    fn cmd_open_daily_jpg(&self, proxy: &EventLoopProxy<UserEvent>) {
        match &self.last_daily_jpg {
            Some(path) if path.exists() => {
                if let Err(e) = open_path_in_explorer(path) {
                    self.notify(proxy, format!("Failed to open JPG: {e}"), true);
                }
            }
            _ => self.notify(proxy, "No daily JPG generated yet.", true),
        }
    }

    fn cmd_browse_export_dir(&self, proxy: &EventLoopProxy<UserEvent>) {
        let initial = self.cfg.export_path().to_string_lossy().into_owned();
        let proxy = proxy.clone();
        std::thread::spawn(move || {
            let script = "Add-Type -AssemblyName System.Windows.Forms; \
                 $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                 $d.Description = 'Select Export Directory'; \
                 if ($env:AR_INITIAL_DIR) { $d.SelectedPath = $env:AR_INITIAL_DIR }; \
                 if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }";
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-STA", "-Command", script])
                .env("AR_INITIAL_DIR", &initial);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            match cmd.output() {
                Ok(out) if out.status.success() => {
                    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !chosen.is_empty() {
                        send_js(&proxy, "export_dir_chosen", json!({ "path": chosen }));
                    }
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    if !err.is_empty() {
                        send_js(
                            &proxy,
                            "notify",
                            json!({ "msg": format!("Folder picker error: {err}"), "is_error": true }),
                        );
                    }
                }
                Err(e) => send_js(
                    &proxy,
                    "notify",
                    json!({ "msg": format!("Folder picker failed: {e}"), "is_error": true }),
                ),
            }
        });
    }

    fn cmd_seed_pg_ini(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let ini_path = msg
            .get("attsite_ini_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(r"C:\easytime\attsite.ini");

        if !Path::new(ini_path).exists() {
            self.notify(
                proxy,
                format!("attsite.ini not found at: {ini_path}"),
                true,
            );
            return;
        }

        let mut tmp = AppConfig {
            attsite_ini_path: ini_path.to_string(),
            ..AppConfig::default()
        };
        tmp.seed_pg_from_ini();
        send_js(
            proxy,
            "pg_seeded",
            json!({
                "pg_host": tmp.pg_host,
                "pg_port": tmp.pg_port,
                "pg_dbname": tmp.pg_dbname,
                "pg_user": tmp.pg_user,
                "pg_password": tmp.pg_password,
            }),
        );
        self.notify(proxy, "Loaded PostgreSQL fields from attsite.ini.", false);
    }

    fn cmd_test_pg(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let port = msg.get("pg_port").and_then(Value::as_u64).unwrap_or(0);
        if port == 0 || port > 65535 {
            self.notify(proxy, "PostgreSQL port must be between 1 and 65535.", true);
            return;
        }
        let host = msg
            .get("pg_host")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if host.is_empty() {
            self.notify(proxy, "PostgreSQL host cannot be empty.", true);
            return;
        }

        let tmp = AppConfig {
            pg_host: host,
            pg_port: port as u16,
            pg_dbname: msg
                .get("pg_dbname")
                .and_then(Value::as_str)
                .unwrap_or("biotime")
                .trim()
                .to_string(),
            pg_user: msg
                .get("pg_user")
                .and_then(Value::as_str)
                .unwrap_or("postgres")
                .trim()
                .to_string(),
            pg_password: msg
                .get("pg_password")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            ..AppConfig::default()
        };

        let proxy = proxy.clone();
        std::thread::spawn(move || match test_pg_connection(&tmp) {
            Ok(info) => send_js(&proxy, "notify", json!({ "msg": info, "is_error": false })),
            Err(e) => send_js(
                &proxy,
                "notify",
                json!({ "msg": format!("PostgreSQL test failed: {e}"), "is_error": true }),
            ),
        });
    }

    fn cmd_install_scheduler(&self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let sched_time = msg
            .get("time")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("23:55");

        if !is_valid_hhmm(sched_time) {
            self.notify(
                proxy,
                "Schedule time must be valid 24-hour HH:MM (00:00–23:59).",
                true,
            );
            return;
        }

        let ps_script = "
$ErrorActionPreference = 'Stop'
$act = New-ScheduledTaskAction -Execute $env:AR_TASK_EXE -Argument '--daily-report' -WorkingDirectory $env:AR_TASK_DIR
$trig = New-ScheduledTaskTrigger -Daily -At $env:AR_TASK_TIME
$set = New-ScheduledTaskSettingsSet -StartWhenAvailable -WakeToRun -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName 'AttendanceDailyWhatsApp1155PM' -Action $act -Trigger $trig -Settings $set -Force | Out-Null
";
        let exe_path = match std::env::current_exe() {
            Ok(e) => e,
            Err(_) => {
                self.notify(proxy, "Unable to resolve executable path for scheduled task.", true);
                return;
            }
        };
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", ps_script])
            .env("AR_TASK_EXE", &exe_path)
            .env("AR_TASK_DIR", base_dir())
            .env("AR_TASK_TIME", sched_time);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        match cmd.output() {
            Ok(out) if out.status.success() => self.notify(
                proxy,
                format!("Scheduled daily task at {sched_time} (StartWhenAvailable + WakeToRun)."),
                false,
            ),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let out_s = String::from_utf8_lossy(&out.stdout);
                let detail = if err.trim().is_empty() {
                    out_s.trim().to_string()
                } else {
                    err.trim().to_string()
                };
                self.notify(proxy, format!("Task Scheduler error: {detail}"), true);
            }
            Err(e) => self.notify(proxy, format!("Task Scheduler error: {e}"), true),
        }
    }

    fn cmd_install_monthly_scheduler(&mut self, msg: &Value, proxy: &EventLoopProxy<UserEvent>) {
        let sched_time = msg
            .get("time")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("06:00");
        if !is_valid_hhmm(sched_time) {
            self.notify(
                proxy,
                "Monthly schedule time must be valid 24-hour HH:MM (00:00–23:59).",
                true,
            );
            return;
        }
        let exe_path = match std::env::current_exe() {
            Ok(e) => e,
            Err(_) => {
                self.notify(proxy, "Unable to resolve executable path for monthly task.", true);
                return;
            }
        };
        let (hh_s, mm_s) = sched_time.split_once(':').unwrap_or(("06", "00"));
        let hh: u32 = hh_s.parse().unwrap_or(6);
        let mm: u32 = mm_s.parse().unwrap_or(0);
        let ps_script = format!(
            "$ErrorActionPreference = 'Stop'\n\
             $act = New-ScheduledTaskAction -Execute $env:AR_TASK_EXE -Argument '--monthly-report' -WorkingDirectory $env:AR_TASK_DIR\n\
             $trig = New-ScheduledTaskTrigger -Weekly -DaysOfWeek Sunday -At $env:AR_TASK_TIME\n\
             $xml = @\"\n\
<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <Triggers>\n\
    <CalendarTrigger>\n\
      <StartBoundary>2027-01-01T{hh:02}:{mm:02}:00</StartBoundary>\n\
      <Enabled>true</Enabled>\n\
      <ScheduleByMonth>\n\
        <DaysOfMonth><Day>1</Day></DaysOfMonth>\n\
        <Months><January/><February/><March/><April/><May/><June/><July/><August/><September/><October/><November/><December/></Months>\n\
      </ScheduleByMonth>\n\
    </CalendarTrigger>\n\
  </Triggers>\n\
  <Settings>\n\
    <StartWhenAvailable>true</StartWhenAvailable>\n\
    <WakeToRun>true</WakeToRun>\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
    <Enabled>true</Enabled>\n\
  </Settings>\n\
  <Actions Context=\"Author\">\n\
    <Exec>\n\
      <Command>$([System.Security.SecurityElement]::Escape($env:AR_TASK_EXE))</Command>\n\
      <Arguments>--monthly-report</Arguments>\n\
      <WorkingDirectory>$([System.Security.SecurityElement]::Escape($env:AR_TASK_DIR))</WorkingDirectory>\n\
    </Exec>\n\
  </Actions>\n\
</Task>\n\
\"@\n\
Register-ScheduledTask -TaskName 'AttendanceMonthlyWhatsApp1st6AM' -Xml $xml -Force | Out-Null"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
            .env("AR_TASK_EXE", &exe_path)
            .env("AR_TASK_DIR", base_dir())
            .env("AR_TASK_TIME", sched_time);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        match cmd.output() {
            Ok(out) if out.status.success() => {
                self.cfg.monthly_schedule_time = sched_time.to_string();
                let _ = save_config(&self.cfg);
                self.notify(
                    proxy,
                    format!("Scheduled monthly all-staff PDF task (1st at {sched_time}, StartWhenAvailable + WakeToRun)."),
                    false,
                );
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                let out_s = String::from_utf8_lossy(&out.stdout);
                let detail = if err.trim().is_empty() { out_s.trim() } else { err.trim() };
                self.notify(proxy, format!("Monthly Task Scheduler error: {detail}"), true);
            }
            Err(e) => self.notify(proxy, format!("Failed running PowerShell: {e}"), true),
        }
    }

    fn cmd_run_monthly_now(&mut self, proxy: &EventLoopProxy<UserEvent>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static MONTHLY_BUSY: AtomicBool = AtomicBool::new(false);
        if MONTHLY_BUSY.swap(true, Ordering::SeqCst) {
            self.notify(proxy, "Monthly PDF report is already running.", true);
            return;
        }
        struct MonthlyReset;
        impl Drop for MonthlyReset {
            fn drop(&mut self) {
                MONTHLY_BUSY.store(false, Ordering::SeqCst);
            }
        }
        let has_phones = self.cfg.whatsapp_phones.iter().any(|s| !s.trim().is_empty());
        let Ok(exe) = std::env::current_exe() else {
            MONTHLY_BUSY.store(false, Ordering::SeqCst);
            self.notify(proxy, "Unable to resolve executable path.", true);
            return;
        };
        let p = proxy.clone();
        std::thread::spawn(move || {
            let _reset = MonthlyReset;
            let mut cmd = Command::new(&exe);
            cmd.arg("--monthly-report").current_dir(base_dir());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            match cmd.output() {
                Ok(out) if out.status.success() => {
                    let msg = if has_phones {
                        "Last month's all-staff PDF generated and sent via wa-bridge!"
                    } else {
                        "Last month's all-staff PDF generated (no WhatsApp phone numbers configured)."
                    };
                    send_js(&p, "notify", json!({ "msg": msg, "is_error": false }));
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr);
                    send_js(
                        &p,
                        "notify",
                        json!({ "msg": format!("Monthly PDF send failed: {}", err.trim()), "is_error": true }),
                    );
                }
                Err(e) => {
                    send_js(
                        &p,
                        "notify",
                        json!({ "msg": format!("Monthly PDF launch error: {e}"), "is_error": true }),
                    );
                }
            }
        });
    }

    fn cmd_save_settings(
        &mut self,
        msg: &Value,
        proxy: &EventLoopProxy<UserEvent>,
        window: &Window,
    ) {
        let Some(cfg_val) = msg.get("config") else {
            self.notify(proxy, "Missing settings payload.", true);
            return;
        };
        let mut next_cfg: AppConfig = match serde_json::from_value(cfg_val.clone()) {
            Ok(c) => c,
            Err(e) => {
                self.notify(proxy, format!("Invalid settings values: {e}"), true);
                return;
            }
        };

        if let Err(err) = validate_and_normalize_config(&mut next_cfg) {
            self.notify(proxy, err, true);
            return;
        }

        if let Err(e) = save_config(&next_cfg) {
            self.notify(proxy, format!("Failed to save config: {e}"), true);
            return;
        }

        self.cfg = next_cfg;
        window.set_title(&window_title(&self.cfg));
        self.refresh_devices();
        let refresh_err = self.refresh_months_and_report().err();

        send_js(proxy, "settings_updated", json!({ "config": self.cfg }));
        self.emit_devices(proxy);
        self.emit_report(proxy);

        if let Some(e) = refresh_err {
            self.notify(
                proxy,
                format!("Settings saved, but failed to refresh report: {e}"),
                true,
            );
        } else {
            self.notify(proxy, "Settings saved and applied.", false);
        }
    }

    fn cmd_reset_settings(&mut self, proxy: &EventLoopProxy<UserEvent>, window: &Window) {
        let mut cfg = AppConfig::default();
        cfg.seed_pg_from_ini();
        if let Err(e) = save_config(&cfg) {
            self.notify(proxy, format!("Failed to save default config: {e}"), true);
            return;
        }
        self.cfg = cfg;
        window.set_title(&window_title(&self.cfg));
        self.refresh_devices();
        let _ = self.refresh_months_and_report();
        send_js(proxy, "settings_updated", json!({ "config": self.cfg }));
        self.emit_devices(proxy);
        self.emit_report(proxy);
        self.notify(proxy, "Settings reset to defaults.", false);
    }
}

fn validate_and_normalize_config(c: &mut AppConfig) -> std::result::Result<(), String> {
    c.app_title = c.app_title.trim().to_string();
    c.register_title = c.register_title.trim().to_string();
    c.daily_title = c.daily_title.trim().to_string();
    if c.app_title.is_empty() {
        return Err("App Title cannot be empty.".to_string());
    }
    if c.register_title.is_empty() {
        return Err("Register Title cannot be empty.".to_string());
    }
    if c.daily_title.is_empty() {
        return Err("Daily Title cannot be empty.".to_string());
    }
    if c.export_dir.trim().is_empty() {
        c.export_dir = base_dir().join("export").to_string_lossy().into_owned();
    } else {
        c.export_dir = c.export_dir.trim().to_string();
    }
    c.source_mode = c.source_mode.trim().to_lowercase();
    if !matches!(c.source_mode.as_str(), "auto" | "biotime" | "portable") {
        return Err("Source mode must be auto, biotime, or portable.".to_string());
    }
    c.attsite_ini_path = non_empty_or(&c.attsite_ini_path, r"C:\easytime\attsite.ini");
    c.pg_host = non_empty_or(&c.pg_host, "127.0.0.1");
    if c.pg_port == 0 {
        return Err("PostgreSQL port must be between 1 and 65535.".to_string());
    }
    c.pg_dbname = non_empty_or(&c.pg_dbname, "biotime");
    c.pg_user = non_empty_or(&c.pg_user, "postgres");
    c.manual_device_ip = c.manual_device_ip.trim().to_string();
    if c.zk_port == 0 {
        return Err("ZKTeco port must be between 1 and 65535.".to_string());
    }
    if !(10..=3600).contains(&c.auto_sync_interval_sec) {
        return Err("Auto-sync interval must be between 10 and 3600 seconds.".to_string());
    }
    c.whatsapp_phones = c
        .whatsapp_phones
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if c.whatsapp_caption_template.trim().is_empty() {
        c.whatsapp_caption_template = "Daily Attendance\n{date}".to_string();
    }
    if !(100..=300).contains(&c.daily_jpg_dpi) {
        return Err("Daily JPG DPI must be between 100 and 300.".to_string());
    }
    if !(50..=100).contains(&c.daily_jpg_quality) {
        return Err("Daily JPG Quality must be between 50 and 100.".to_string());
    }
    c.daily_schedule_time = non_empty_or(&c.daily_schedule_time, "23:55");
    if !is_valid_hhmm(&c.daily_schedule_time) {
        return Err("Schedule time must be valid 24-hour HH:MM (00:00–23:59).".to_string());
    }
    c.monthly_schedule_time = non_empty_or(&c.monthly_schedule_time, "06:00");
    if !is_valid_hhmm(&c.monthly_schedule_time) {
        return Err("Monthly schedule time must be valid 24-hour HH:MM (00:00–23:59).".to_string());
    }
    if c.monthly_whatsapp_caption_template.trim().is_empty() {
        c.monthly_whatsapp_caption_template =
            "Monthly Attendance Register (All Staff) - {month}".to_string();
    }
    Ok(())
}

fn is_valid_hhmm(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 5 || b[2] != b':' {
        return false;
    }
    if !b[0].is_ascii_digit() || !b[1].is_ascii_digit() || !b[3].is_ascii_digit() || !b[4].is_ascii_digit() {
        return false;
    }
    let (Ok(h), Ok(m)) = (s[..2].parse::<u32>(), s[3..].parse::<u32>()) else {
        return false;
    };
    h < 24 && m < 60
}

fn non_empty_or(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

fn window_title(cfg: &AppConfig) -> String {
    format!(
        "{} — Unified Register, Daily Sender & Settings",
        cfg.app_title
    )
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

fn send_js(proxy: &EventLoopProxy<UserEvent>, ev_type: &'static str, payload: Value) {
    let _ = proxy.send_event(UserEvent::Js { ev_type, payload });
}

fn send_daily_log(proxy: &EventLoopProxy<UserEvent>, msg: &str) {
    let now = Local::now().format("%H:%M:%S");
    send_js(
        proxy,
        "daily_log",
        json!({ "line": format!("[{now}] {msg}") }),
    );
}

fn emit_js_to_webview(webview: &wry::WebView, ev_type: &str, payload: &Value) {
    let envelope = json!({ "type": ev_type, "payload": payload });
    match serde_json::to_string(&envelope) {
        Ok(raw) => {
            let safe = raw
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            let script = format!("window.__onRustEvent && window.__onRustEvent({safe});");
            if let Err(e) = webview.evaluate_script(&script) {
                log::warn!("evaluate_script failed for event '{ev_type}': {e}");
            }
        }
        Err(e) => log::warn!("Failed to serialize JS event '{ev_type}': {e}"),
    }
}

fn serialize_report(rep: &MonthlyReportData) -> Value {
    let employees: Vec<Value> = rep
        .employees
        .iter()
        .map(|emp| {
            let days: Vec<Value> = emp
                .days
                .iter()
                .map(|d| {
                    json!({
                        "date_str": d.date_str,
                        "weekday": d.weekday,
                        "time_in": d.time_in,
                        "time_out": d.time_out,
                        "punch_count": d.punch_count,
                        "work_hours_str": d.work_hours_str(),
                    })
                })
                .collect();
            json!({
                "emp_code": emp.emp_code,
                "name": emp.name,
                "present_days": emp.present_days,
                "complete_days": emp.complete_days,
                "single_punch_days": emp.single_punch_days,
                "absent_days": emp.absent_days,
                "total_work_str": emp.total_work_str(),
                "days": days,
            })
        })
        .collect();

    json!({
        "year": rep.year,
        "month": rep.month,
        "period_start": rep.period_start.format("%d-%m-%Y").to_string(),
        "period_end": rep.period_end.format("%d-%m-%Y").to_string(),
        "source_label": rep.source_label,
        "employees": employees,
    })
}

fn serialize_devices(devices: &[SavedDevice]) -> Value {
    let items: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "sn": d.sn,
                "ip": d.ip,
                "name": d.name,
                "user_count": d.user_count,
                "log_count": d.log_count,
                "last_sync": d.last_sync,
            })
        })
        .collect();
    Value::Array(items)
}

fn serialize_raw_punches(punches: &[RawPunch]) -> Value {
    let items: Vec<Value> = punches
        .iter()
        .map(|p| {
            json!({
                "emp_code": p.emp_code,
                "name": p.name,
                "date_str": p.date_str,
                "weekday": p.weekday,
                "time_str": p.time_str,
                "terminal_sn": p.terminal_sn,
                "synced_at": p.synced_at,
            })
        })
        .collect();
    Value::Array(items)
}

fn load_window_icon() -> Option<Icon> {
    let img = image::load_from_memory_with_format(APP_ICON_BYTES, image::ImageFormat::Ico)
        .or_else(|_| image::load_from_memory(APP_ICON_BYTES))
        .ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    match Icon::from_rgba(rgba.into_raw(), width, height) {
        Ok(icon) => Some(icon),
        Err(e) => {
            log::warn!("Failed to build window icon from app.ico: {e}");
            None
        }
    }
}

fn webview_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("AttendanceRegisterPro").join("WebView2");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn open_path_in_explorer(path: &Path) -> std::io::Result<()> {
    let path_str = path.to_string_lossy().into_owned();
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(&path_str);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

// =============================================================================
// Entry Point
// =============================================================================

pub fn run_gui(cfg: AppConfig) -> Result<()> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut wb = WindowBuilder::new()
        .with_title(window_title(&cfg))
        .with_inner_size(LogicalSize::new(1400.0, 860.0))
        .with_min_inner_size(LogicalSize::new(920.0, 620.0))
        .with_maximized(true);

    if let Some(icon) = load_window_icon() {
        wb = wb.with_window_icon(Some(icon));
    }

    let window = wb
        .build(&event_loop)
        .map_err(|e| anyhow::anyhow!("Failed to create window: {e}"))?;

    let mut web_context = WebContext::new(Some(webview_data_dir()));
    let ipc_proxy = proxy.clone();

    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_html(INDEX_HTML)
        .with_ipc_handler(move |req| {
            let body = req.body().clone();
            let _ = ipc_proxy.send_event(UserEvent::IpcCommand(body));
        })
        .build(&window)
        .map_err(|e| anyhow::anyhow!("Failed to build WebView2: {e}"))?;

    // Background timer for periodic auto-sync checks
    let timer_proxy = proxy.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        if timer_proxy.send_event(UserEvent::AutoSyncTick).is_err() {
            break;
        }
    });

    let mut state = AppState::new(cfg);

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(user_event) => match user_event {
                UserEvent::IpcCommand(raw) => {
                    state.handle_ipc(&raw, &proxy, &window);
                }
                UserEvent::Js { ev_type, payload } => {
                    emit_js_to_webview(&webview, ev_type, &payload);
                }
                UserEvent::ScanFinished {
                    devices,
                    found,
                    error,
                    auto_sync,
                } => {
                    state.scan_busy = false;
                    state.devices = devices;
                    send_js(&proxy, "scan_state", json!({ "busy": false }));
                    state.emit_devices(&proxy);
                    if let Some(err) = error {
                        state.notify(&proxy, err, true);
                    } else if found.is_empty() {
                        state.notify(
                            &proxy,
                            format!("No ZKTeco devices found on local LAN (port {}).", state.cfg.zk_port),
                            true,
                        );
                    } else {
                        let names: Vec<String> = found
                            .iter()
                            .map(|d| format!("{} ({})", d.name, d.ip))
                            .collect();
                        state.notify(
                            &proxy,
                            format!("Found {} device(s): {}", found.len(), names.join(", ")),
                            false,
                        );
                        if auto_sync {
                            state.cmd_sync_all(&proxy);
                        }
                    }
                }
                UserEvent::RefreshAfterDailySync => {
                    state.refresh_devices();
                    if let Err(e) = state.refresh_months_and_report() {
                        log::warn!("Failed to refresh report after daily sync: {e}");
                    }
                    state.emit_devices(&proxy);
                    state.emit_report(&proxy);
                }
                UserEvent::SyncFinished { summary_msg, error } => {
                    state.sync_busy = false;
                    send_js(&proxy, "sync_state", json!({ "busy": false }));
                    state.refresh_devices();
                    if let Err(e) = state.refresh_months_and_report() {
                        log::warn!("Failed to refresh report after sync: {e}");
                    }
                    state.emit_devices(&proxy);
                    state.emit_report(&proxy);
                    if let Some(err) = error {
                        state.notify(&proxy, err, true);
                    } else if let Some(msg) = summary_msg {
                        state.notify(&proxy, msg, false);
                    }
                }
                UserEvent::PdfExported { path, msg } => {
                    let path_str = path.to_string_lossy().into_owned();
                    state.last_exported_pdf = Some(path);
                    send_js(&proxy, "last_pdf", json!({ "path": path_str }));
                    state.notify(&proxy, msg, false);
                }
                UserEvent::DailyPreviewReady { path, data_uri } => {
                    let path_str = path.to_string_lossy().into_owned();
                    state.last_daily_jpg = Some(path);
                    send_js(
                        &proxy,
                        "daily_preview",
                        json!({ "data_uri": data_uri, "path": path_str }),
                    );
                }
                UserEvent::DailyTaskDone => {
                    state.daily_busy = false;
                    send_js(&proxy, "daily_state", json!({ "busy": false }));
                }
                UserEvent::BulkDone { path, msg } => {
                    state.bulk_busy = false;
                    let path_str = path.to_string_lossy().into_owned();
                    state.last_exported_pdf = Some(path);
                    send_js(&proxy, "last_pdf", json!({ "path": path_str }));
                    send_js(
                        &proxy,
                        "bulk_done",
                        json!({ "msg": msg, "path": path_str }),
                    );
                }
                UserEvent::BulkError { msg } => {
                    state.bulk_busy = false;
                    send_js(&proxy, "bulk_error", json!({ "msg": msg }));
                }
                UserEvent::AutoSyncTick => {
                    if state.cfg.auto_sync_enabled && !state.sync_busy && !state.scan_busy && !state.daily_busy {
                        let interval =
                            Duration::from_secs(state.cfg.auto_sync_interval_sec.max(10) as u64);
                        if state.last_auto_sync.elapsed() >= interval {
                            state.last_auto_sync = Instant::now();
                            state.cmd_sync_all(&proxy);
                        }
                    }
                }
            },
            _ => {}
        }
    });
}
