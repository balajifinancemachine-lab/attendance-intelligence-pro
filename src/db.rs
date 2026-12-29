use crate::config::{db_path, legacy_db_path, AppConfig};
use crate::models::{DayRecord, EmployeeReport, MonthlyReportData, RawPunch, SavedDevice};
use anyhow::{Context, Result};
use chrono::{Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use rusqlite::{params, Connection};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::time::Duration as StdDuration;

fn migrate_legacy_db_if_needed() {
    let dst = db_path();
    let src = legacy_db_path();
    if !dst.exists() && src.exists() {
        match fs::copy(&src, &dst) {
            Ok(_) => log::info!(
                "Migrated {} -> {}",
                src.file_name().unwrap_or_default().to_string_lossy(),
                dst.file_name().unwrap_or_default().to_string_lossy()
            ),
            Err(exc) => log::warn!("Could not migrate legacy DB: {}", exc),
        }
    }
}

pub(crate) fn open_db() -> Result<Connection> {
    migrate_legacy_db_if_needed();
    let path = db_path();
    let conn = Connection::open(&path)
        .with_context(|| format!("Failed to open SQLite DB at {}", path.display()))?;
    conn.busy_timeout(StdDuration::from_secs(10))?;
    conn.execute_batch(
        "
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS devices (
            sn TEXT PRIMARY KEY,
            ip TEXT NOT NULL,
            name TEXT NOT NULL DEFAULT 'ZKTeco Device',
            user_count INTEGER NOT NULL DEFAULT 0,
            log_count INTEGER NOT NULL DEFAULT 0,
            last_sync TEXT
        );
        CREATE TABLE IF NOT EXISTS employees (
            emp_code TEXT PRIMARY KEY,
            name TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS transactions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            emp_code TEXT NOT NULL,
            punch_time TEXT NOT NULL,
            terminal_sn TEXT NOT NULL DEFAULT '',
            synced_at TEXT NOT NULL,
            UNIQUE(emp_code, punch_time)
        );
        CREATE INDEX IF NOT EXISTS idx_tx_punch_time ON transactions(punch_time);
        CREATE INDEX IF NOT EXISTS idx_tx_emp_time ON transactions(emp_code, punch_time);
        CREATE TABLE IF NOT EXISTS source_health (
            source_key TEXT PRIMARY KEY,
            ok_count INTEGER NOT NULL DEFAULT 0,
            fail_count INTEGER NOT NULL DEFAULT 0,
            consec_fail INTEGER NOT NULL DEFAULT 0,
            avg_ms REAL NOT NULL DEFAULT 0.0,
            backoff_until REAL NOT NULL DEFAULT 0.0,
            last_ok_at TEXT NOT NULL DEFAULT '',
            last_err TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS wa_send_stats (
            acc_id TEXT PRIMARY KEY,
            ok_count INTEGER NOT NULL DEFAULT 0,
            fail_count INTEGER NOT NULL DEFAULT 0,
            consec_fail INTEGER NOT NULL DEFAULT 0,
            avg_ms REAL NOT NULL DEFAULT 0.0,
            last_ok_at TEXT NOT NULL DEFAULT '',
            last_err TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS report_runs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL,
            target_key TEXT NOT NULL,
            ok INTEGER NOT NULL,
            sent_ok INTEGER NOT NULL,
            sent_fail INTEGER NOT NULL,
            source_used TEXT NOT NULL DEFAULT '',
            wa_account TEXT NOT NULL DEFAULT '',
            duration_ms INTEGER NOT NULL DEFAULT 0,
            detail TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL
        );
        ",
    )
    .context("Failed to initialize SQLite schema")?;
    Ok(conn)
}

pub(crate) fn days_in_month(year: i32, month: u32) -> u32 {
    if !(1..=12).contains(&month) || !(2000..=2100).contains(&year) {
        return 30;
    }
    let start = match NaiveDate::from_ymd_opt(year, month, 1) {
        Some(d) => d,
        None => return 30,
    };
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    match next {
        Some(n) => (n - start).num_days() as u32,
        None => 30,
    }
}

pub fn get_saved_devices() -> Result<Vec<SavedDevice>> {
    let conn = open_db()?;
    let mut stmt = conn.prepare(
        "SELECT sn, ip, name, user_count, log_count, last_sync FROM devices ORDER BY sn",
    )?;
    let rows = stmt.query_map([], |row| {
        let last_sync: Option<String> = row.get(5)?;
        Ok(SavedDevice {
            sn: row.get(0)?,
            ip: row.get(1)?,
            name: row.get(2)?,
            user_count: row.get(3)?,
            log_count: row.get(4)?,
            last_sync: last_sync.unwrap_or_else(|| "-".to_string()),
        })
    })?;
    let mut devices = Vec::new();
    for r in rows {
        devices.push(r?);
    }
    Ok(devices)
}

fn cmp_emp_code(a: &str, b: &str) -> Ordering {
    let a_num = a.chars().all(|c| c.is_ascii_digit()).then(|| a.parse::<i64>().ok()).flatten();
    let b_num = b.chars().all(|c| c.is_ascii_digit()).then(|| b.parse::<i64>().ok()).flatten();
    match (a_num, b_num) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.cmp(b)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

pub fn build_monthly_report(
    year: i32,
    month: u32,
    emp_names: &HashMap<String, String>,
    punches_by_emp_day: &HashMap<(String, NaiveDate), Vec<NaiveDateTime>>,
    source_label: &str,
) -> MonthlyReportData {
    build_monthly_report_with_today(
        year,
        month,
        emp_names,
        punches_by_emp_day,
        source_label,
        Local::now().date_naive(),
    )
}

pub(crate) fn build_monthly_report_with_today(
    year: i32,
    month: u32,
    emp_names: &HashMap<String, String>,
    punches_by_emp_day: &HashMap<(String, NaiveDate), Vec<NaiveDateTime>>,
    source_label: &str,
    today: NaiveDate,
) -> MonthlyReportData {
    let num_days = days_in_month(year, month);
    let start_date = NaiveDate::from_ymd_opt(year, month, 1).expect("valid start date");
    let end_date = NaiveDate::from_ymd_opt(year, month, num_days).expect("valid end date");

    let mut sorted_codes: Vec<String> = emp_names.keys().cloned().collect();
    sorted_codes.sort_by(|a, b| cmp_emp_code(a, b));

    let mut employee_reports = Vec::with_capacity(sorted_codes.len());

    for code in sorted_codes {
        let raw_name = emp_names.get(&code).map(|s| s.as_str()).unwrap_or("");
        let full_name = if raw_name.is_empty() {
            format!("Employee {code}")
        } else {
            raw_name.to_string()
        };

        let mut day_records = Vec::with_capacity(num_days as usize);
        let mut present_days = 0u32;
        let mut complete_days = 0u32;
        let mut single_punch_days = 0u32;
        let mut absent_days = 0u32;
        let mut total_work_minutes = 0u32;

        for day_num in 1..=num_days {
            let cur_date = NaiveDate::from_ymd_opt(year, month, day_num).expect("valid day");
            let mut day_punches = punches_by_emp_day
                .get(&(code.clone(), cur_date))
                .cloned()
                .unwrap_or_default();
            day_punches.sort();

            let raw_times: Vec<String> = day_punches
                .iter()
                .map(|dt| dt.format("%H:%M:%S").to_string())
                .collect();
            let mut work_minutes = 0u32;
            let time_in: String;
            let time_out: String;

            if day_punches.is_empty() {
                time_in = "-".to_string();
                time_out = "-".to_string();
                if cur_date <= today {
                    absent_days += 1;
                }
            } else {
                present_days += 1;
                let first_raw = day_punches[0];
                let last_raw = day_punches[day_punches.len() - 1];
                let first_dt = NaiveDateTime::new(
                    first_raw.date(),
                    NaiveTime::from_hms_opt(first_raw.hour(), first_raw.minute(), 0).unwrap(),
                );
                let last_dt = NaiveDateTime::new(
                    last_raw.date(),
                    NaiveTime::from_hms_opt(last_raw.hour(), last_raw.minute(), 0).unwrap(),
                );
                time_in = first_dt.format("%H:%M").to_string();
                let out_str = last_dt.format("%H:%M").to_string();
                if out_str == time_in {
                    time_out = "-".to_string();
                    single_punch_days += 1;
                } else {
                    time_out = out_str;
                    complete_days += 1;
                    work_minutes = (last_dt - first_dt).num_minutes().max(0) as u32;
                    total_work_minutes += work_minutes;
                }
            }

            day_records.push(DayRecord {
                day_date: cur_date,
                date_str: cur_date.format("%d-%m-%y").to_string(),
                weekday: cur_date.format("%a").to_string(),
                time_in,
                time_out,
                punch_count: day_punches.len(),
                raw_times,
                work_minutes,
            });
        }

        employee_reports.push(EmployeeReport {
            emp_code: code,
            name: full_name,
            days: day_records,
            present_days,
            complete_days,
            single_punch_days,
            absent_days,
            total_work_minutes,
        });
    }

    MonthlyReportData {
        year,
        month,
        period_start: start_date,
        period_end: end_date,
        employees: employee_reports,
        source_label: source_label.to_string(),
        generated_at: Local::now().naive_local(),
    }
}

pub fn get_available_months(cfg: &AppConfig) -> Result<Vec<(i32, u32)>> {
    if cfg.source_mode == "biotime" {
        return crate::pg::get_available_months_pg(cfg);
    }

    let conn = open_db()?;
    let mut stmt = conn.prepare(
        "SELECT DISTINCT
            CAST(strftime('%Y', punch_time) AS INTEGER) AS yr,
            CAST(strftime('%m', punch_time) AS INTEGER) AS mo
         FROM transactions
         ORDER BY yr DESC, mo DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        let yr: Option<i32> = row.get(0)?;
        let mo: Option<i32> = row.get(1)?;
        Ok((yr, mo))
    })?;

    let mut months = Vec::new();
    for r in rows {
        if let (Some(yr), Some(mo)) = r? {
            if yr > 0 && (1..=12).contains(&mo) {
                months.push((yr, mo as u32));
            }
        }
    }

    let now = Local::now().date_naive();
    let cur = (now.year(), now.month());
    if !months.contains(&cur) {
        months.insert(0, cur);
    }
    Ok(months)
}

pub fn fetch_monthly_report(cfg: &AppConfig, year: i32, month: u32) -> Result<MonthlyReportData> {
    if !(1..=12).contains(&month) {
        anyhow::bail!("Invalid month {month}: expected 1..=12");
    }
    if cfg.source_mode == "biotime" {
        return crate::pg::fetch_monthly_report_pg(cfg, year, month);
    }

    let num_days = days_in_month(year, month);
    let start_date = NaiveDate::from_ymd_opt(year, month, 1).context("invalid year/month")?;
    let next_month_start =
        NaiveDate::from_ymd_opt(year, month, num_days).context("invalid month end")? + Duration::days(1);

    let conn = open_db()?;

    let mut emp_names: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT emp_code, name FROM employees")?;
        let rows = stmt.query_map([], |row| {
            let code: String = row.get(0)?;
            let name: String = row.get(1)?;
            Ok((code, name))
        })?;
        for r in rows {
            let (code, name) = r?;
            emp_names.insert(code.trim().to_string(), name);
        }
    }

    let start_str = format!("{} 00:00:00", start_date.format("%Y-%m-%d"));
    let end_str = format!("{} 00:00:00", next_month_start.format("%Y-%m-%d"));
    let mut punches: HashMap<(String, NaiveDate), Vec<NaiveDateTime>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT emp_code, punch_time
             FROM transactions
             WHERE punch_time >= ?1 AND punch_time < ?2
             ORDER BY punch_time ASC",
        )?;
        let rows = stmt.query_map(params![start_str, end_str], |row| {
            let code: String = row.get(0)?;
            let punch_str: String = row.get(1)?;
            Ok((code, punch_str))
        })?;
        for r in rows {
            let (raw_code, punch_str) = r?;
            let code = raw_code.trim().to_string();
            emp_names
                .entry(code.clone())
                .or_insert_with(|| format!("Employee {code}"));
            let slice = punch_str.get(..19).unwrap_or(&punch_str);
            if let Ok(dt) = NaiveDateTime::parse_from_str(slice, "%Y-%m-%d %H:%M:%S") {
                punches.entry((code, dt.date())).or_default().push(dt);
            }
        }
    }

    let label = if cfg.source_mode == "auto" {
        "Unified (BioTime DB + ZKTeco LAN)"
    } else {
        "Direct ZKTeco LAN Sync (Portable)"
    };
    Ok(build_monthly_report(year, month, &emp_names, &punches, label))
}

pub fn fetch_raw_punches(
    cfg: &AppConfig,
    year: i32,
    month: u32,
    emp_code: &str,
) -> Result<Vec<RawPunch>> {
    if !(1..=12).contains(&month) {
        anyhow::bail!("Invalid month {month}: expected 1..=12");
    }
    if cfg.source_mode == "biotime" {
        return crate::pg::fetch_raw_punches_pg(cfg, year, month, emp_code);
    }

    let num_days = days_in_month(year, month);
    let start_date = NaiveDate::from_ymd_opt(year, month, 1).context("invalid year/month")?;
    let next_month_start =
        NaiveDate::from_ymd_opt(year, month, num_days).context("invalid month end")? + Duration::days(1);

    let conn = open_db()?;
    let emp_name: String = conn
        .query_row(
            "SELECT name FROM employees WHERE emp_code = ?1",
            params![emp_code],
            |row| row.get(0),
        )
        .unwrap_or_else(|_| format!("Employee {emp_code}"));

    let start_str = format!("{} 00:00:00", start_date.format("%Y-%m-%d"));
    let end_str = format!("{} 00:00:00", next_month_start.format("%Y-%m-%d"));

    let mut stmt = conn.prepare(
        "SELECT punch_time, terminal_sn, synced_at
         FROM transactions
         WHERE emp_code = ?1 AND punch_time >= ?2 AND punch_time < ?3
         ORDER BY punch_time DESC",
    )?;
    let rows = stmt.query_map(params![emp_code, start_str, end_str], |row| {
        let punch_str: String = row.get(0)?;
        let terminal_sn: String = row.get(1)?;
        let synced_at: String = row.get(2)?;
        Ok((punch_str, terminal_sn, synced_at))
    })?;

    let mut result = Vec::new();
    for r in rows {
        let (punch_str, terminal_sn, synced_at) = r?;
        let slice = punch_str.get(..19).unwrap_or(&punch_str);
        if let Ok(dt) = NaiveDateTime::parse_from_str(slice, "%Y-%m-%d %H:%M:%S") {
            result.push(RawPunch {
                emp_code: emp_code.to_string(),
                name: emp_name.clone(),
                punch_time: dt,
                date_str: dt.format("%d-%m-%y").to_string(),
                weekday: dt.format("%a").to_string(),
                time_str: dt.format("%H:%M:%S").to_string(),
                terminal_sn,
                synced_at,
            });
        }
    }
    Ok(result)
}

fn unix_now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn compute_source_backoff_secs(consec_fail: i64) -> u64 {
    match consec_fail {
        0 | 1 => 0,
        2 => 900,    // 15m
        3 => 1800,   // 30m
        4 => 3600,   // 60m
        _ => 21_600, // 6h
    }
}

pub fn source_backoff_remaining_secs(source_key: &str) -> u64 {
    let Ok(conn) = open_db() else {
        return 0;
    };
    let until: f64 = conn
        .query_row(
            "SELECT backoff_until FROM source_health WHERE source_key = ?1",
            params![source_key],
            |r| r.get(0),
        )
        .unwrap_or(0.0);
    let rem = until - unix_now_secs();
    if rem > 0.0 {
        rem.ceil() as u64
    } else {
        0
    }
}

pub fn record_source_result(source_key: &str, ok: bool, elapsed_ms: f64, err: &str) {
    let Ok(conn) = open_db() else {
        return;
    };
    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let cur: (i64, i64, i64, f64, String) = conn
        .query_row(
            "SELECT ok_count, fail_count, consec_fail, avg_ms, last_ok_at FROM source_health WHERE source_key = ?1",
            params![source_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap_or((0, 0, 0, 0.0, String::new()));
    let avg = if cur.3 <= 0.0 {
        elapsed_ms
    } else {
        cur.3 * 0.7 + elapsed_ms * 0.3
    };
    let (ok_c, fail_c, consec, backoff, last_ok, last_err) = if ok {
        (cur.0 + 1, cur.1, 0, 0.0, now_str, String::new())
    } else {
        let cf = cur.2 + 1;
        let bo = compute_source_backoff_secs(cf);
        let until = if bo > 0 { unix_now_secs() + bo as f64 } else { 0.0 };
        (
            cur.0,
            cur.1 + 1,
            cf,
            until,
            cur.4,
            err.chars().take(240).collect::<String>(),
        )
    };
    let _ = conn.execute(
        "INSERT INTO source_health(source_key, ok_count, fail_count, consec_fail, avg_ms, backoff_until, last_ok_at, last_err)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(source_key) DO UPDATE SET
           ok_count=excluded.ok_count, fail_count=excluded.fail_count, consec_fail=excluded.consec_fail,
           avg_ms=excluded.avg_ms, backoff_until=excluded.backoff_until,
           last_ok_at=excluded.last_ok_at, last_err=excluded.last_err",
        params![source_key, ok_c, fail_c, consec, avg, backoff, last_ok, last_err],
    );
}

pub fn clear_source_backoff(source_key: &str) {
    if let Ok(conn) = open_db() {
        let _ = conn.execute(
            "UPDATE source_health SET consec_fail = 0, backoff_until = 0.0 WHERE source_key = ?1",
            params![source_key],
        );
    }
}

pub fn record_wa_send_result(acc_id: &str, ok: bool, elapsed_ms: f64, err: &str) {
    let Ok(conn) = open_db() else {
        return;
    };
    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let cur: (i64, i64, i64, f64, String) = conn
        .query_row(
            "SELECT ok_count, fail_count, consec_fail, avg_ms, last_ok_at FROM wa_send_stats WHERE acc_id = ?1",
            params![acc_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap_or((0, 0, 0, 0.0, String::new()));
    let avg = if cur.3 <= 0.0 {
        elapsed_ms
    } else {
        cur.3 * 0.7 + elapsed_ms * 0.3
    };
    let (ok_c, fail_c, consec, last_ok, last_err) = if ok {
        (cur.0 + 1, cur.1, 0, now_str, String::new())
    } else {
        (
            cur.0,
            cur.1 + 1,
            cur.2 + 1,
            cur.4,
            err.chars().take(240).collect::<String>(),
        )
    };
    let _ = conn.execute(
        "INSERT INTO wa_send_stats(acc_id, ok_count, fail_count, consec_fail, avg_ms, last_ok_at, last_err)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(acc_id) DO UPDATE SET
           ok_count=excluded.ok_count, fail_count=excluded.fail_count, consec_fail=excluded.consec_fail,
           avg_ms=excluded.avg_ms, last_ok_at=excluded.last_ok_at, last_err=excluded.last_err",
        params![acc_id, ok_c, fail_c, consec, avg, last_ok, last_err],
    );
}

pub fn wa_send_scores() -> HashMap<String, (f64, i64)> {
    let mut map = HashMap::new();
    let Ok(conn) = open_db() else {
        return map;
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT acc_id, ok_count, fail_count, consec_fail, avg_ms FROM wa_send_stats",
    ) else {
        return map;
    };
    if let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, f64>(4)?,
        ))
    }) {
        for (id, ok_c, fail_c, consec, avg_ms) in rows.flatten() {
            let denom = ok_c + fail_c;
            let rate = if denom > 0 { ok_c as f64 / denom as f64 } else { 0.8 };
            let lat_pen = ((avg_ms / 30_000.0) * 0.2).min(0.2);
            let score = rate - lat_pen - (consec as f64) * 0.15;
            map.insert(id, (score, denom));
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
pub fn record_report_run(
    kind: &str,
    target_key: &str,
    ok: bool,
    sent_ok: usize,
    sent_fail: usize,
    source_used: &str,
    wa_account: &str,
    duration_ms: u64,
    detail: &str,
) {
    let Ok(conn) = open_db() else {
        return;
    };
    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let _ = conn.execute(
        "INSERT INTO report_runs(kind, target_key, ok, sent_ok, sent_fail, source_used, wa_account, duration_ms, detail, created_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            kind,
            target_key,
            i64::from(ok),
            sent_ok as i64,
            sent_fail as i64,
            source_used,
            wa_account,
            duration_ms as i64,
            detail.chars().take(240).collect::<String>(),
            now_str
        ],
    );
    let _ = conn.execute(
        "DELETE FROM report_runs WHERE id < (SELECT MAX(id) - 500 FROM report_runs)",
        [],
    );
}

pub fn learning_health_summary_text() -> String {
    let Ok(conn) = open_db() else {
        return "Self-Learning DB unavailable.".to_string();
    };
    let pg_bo = source_backoff_remaining_secs("biotime_pg");
    let runs_ok: i64 = conn
        .query_row("SELECT COUNT(*) FROM report_runs WHERE ok = 1", [], |r| r.get(0))
        .unwrap_or(0);
    let runs_all: i64 = conn
        .query_row("SELECT COUNT(*) FROM report_runs", [], |r| r.get(0))
        .unwrap_or(0);
    let best_acc: String = wa_send_scores()
        .into_iter()
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0))
        .map(|(id, (sc, n))| format!("{id} (score {:.2}, {n} sends)", sc))
        .unwrap_or_else(|| "acc1 (default)".to_string());
    let pg_state = if pg_bo > 0 {
        format!("auto-paused {}m (LAN fast-path)", pg_bo.div_ceil(60))
    } else {
        "active".to_string()
    };
    format!("PG: {pg_state} | Best WA Sender: {best_acc} | Report Runs: {runs_ok}/{runs_all} OK")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_monthly_report_future_day_absent_guard_and_punches() {
        let mut emp_names = HashMap::new();
        emp_names.insert("2".to_string(), "Bob".to_string());
        emp_names.insert("10".to_string(), "Alice".to_string());

        let mut punches: HashMap<(String, NaiveDate), Vec<NaiveDateTime>> = HashMap::new();
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();

        // Emp 2: two punches on Dec 1 (09:00:15 and 18:30:45 -> 9h 30m), single punch on Dec 2
        punches.insert(
            ("2".to_string(), d1),
            vec![
                d1.and_hms_opt(18, 30, 45).unwrap(),
                d1.and_hms_opt(9, 0, 15).unwrap(),
            ],
        );
        punches.insert(
            ("2".to_string(), d2),
            vec![d2.and_hms_opt(9, 15, 0).unwrap()],
        );

        let report = build_monthly_report_with_today(2026, 12, &emp_names, &punches, "Test", today);
        assert_eq!(report.employees.len(), 2);
        // Numeric sort: "2" before "10"
        assert_eq!(report.employees[0].emp_code, "2");
        assert_eq!(report.employees[1].emp_code, "10");

        let bob = &report.employees[0];
        assert_eq!(bob.present_days, 2);
        assert_eq!(bob.complete_days, 1);
        assert_eq!(bob.single_punch_days, 1);
        // Only Dec 3 is <= today and empty; Dec 4..31 are future days and must NOT count as absent
        assert_eq!(bob.absent_days, 1);
        assert_eq!(bob.total_work_minutes, 9 * 60 + 30);
        assert_eq!(bob.days[0].time_in, "09:00");
        assert_eq!(bob.days[0].time_out, "18:30");
        assert_eq!(bob.days[1].time_in, "09:15");
        assert_eq!(bob.days[1].time_out, "-");

        let alice = &report.employees[1];
        assert_eq!(alice.present_days, 0);
        assert_eq!(alice.absent_days, 3); // Dec 1, 2, 3 <= today
    }

    #[test]
    fn test_backoff_duration_scales_with_failures() {
        assert_eq!(compute_source_backoff_secs(1), 0);
        assert_eq!(compute_source_backoff_secs(2), 900);
        assert_eq!(compute_source_backoff_secs(3), 1800);
        assert_eq!(compute_source_backoff_secs(4), 3600);
        assert_eq!(compute_source_backoff_secs(9), 21_600);
    }
}
