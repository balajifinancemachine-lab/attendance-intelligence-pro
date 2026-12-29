use crate::config::AppConfig;
use crate::db::{build_monthly_report, days_in_month, open_db};
use crate::models::{MonthlyReportData, RawPunch};
use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, Utc};
use postgres::{Client, Config, NoTls, Row};
use rusqlite::params;
use std::collections::HashMap;
use std::time::Duration as StdDuration;

fn pg_connect(cfg: &AppConfig, timeout_secs: u64) -> Result<Client> {
    let pw = cfg.resolve_pg_password();
    let mut pg_cfg = Config::new();
    pg_cfg
        .host(&cfg.pg_host)
        .port(cfg.pg_port)
        .dbname(&cfg.pg_dbname)
        .user(&cfg.pg_user)
        .password(pw.as_str())
        .options("-c statement_timeout=10000")
        .connect_timeout(StdDuration::from_secs(timeout_secs));
    if cfg.pg_ssl {
        let connector = native_tls::TlsConnector::builder()
            .build()
            .context("init native-tls connector")?;
        let tls = postgres_native_tls::MakeTlsConnector::new(connector);
        pg_cfg.connect(tls).with_context(|| {
            format!(
                "PostgreSQL TLS connect {}@{}:{}",
                cfg.pg_dbname, cfg.pg_host, cfg.pg_port
            )
        })
    } else {
        pg_cfg.connect(NoTls).with_context(|| {
            format!(
                "PostgreSQL connect {}@{}:{}",
                cfg.pg_dbname, cfg.pg_host, cfg.pg_port
            )
        })
    }
}

fn get_local_naive_dt(row: &Row, idx: usize) -> Option<NaiveDateTime> {
    if let Ok(opt_utc) = row.try_get::<_, Option<DateTime<Utc>>>(idx) {
        return opt_utc.map(|dt| dt.with_timezone(&Local).naive_local());
    }
    if let Ok(opt_naive) = row.try_get::<_, Option<NaiveDateTime>>(idx) {
        return opt_naive;
    }
    None
}

pub fn test_pg_connection(cfg: &AppConfig) -> Result<String> {
    let mut client = pg_connect(cfg, 4)?;
    let emp_cnt: i64 = client
        .query_one("SELECT COUNT(*) FROM personnel_employee", &[])?
        .get(0);
    let tx_cnt: i64 = client
        .query_one("SELECT COUNT(*) FROM iclock_transaction", &[])?
        .get(0);
    Ok(format!(
        "Connected to {}@{}:{} ({} employees, {} punches)",
        cfg.pg_dbname, cfg.pg_host, cfg.pg_port, emp_cnt, tx_cnt
    ))
}

pub fn get_available_months_pg(cfg: &AppConfig) -> Result<Vec<(i32, u32)>> {
    let mut client = pg_connect(cfg, 5)?;
    let rows = client.query(
        "SELECT DISTINCT
            EXTRACT(YEAR FROM punch_time)::int AS yr,
            EXTRACT(MONTH FROM punch_time)::int AS mo
         FROM iclock_transaction
         WHERE punch_time IS NOT NULL
         ORDER BY yr DESC, mo DESC",
        &[],
    )?;

    let mut months = Vec::new();
    for row in rows {
        let yr: Option<i32> = row.get(0);
        let mo: Option<i32> = row.get(1);
        if let (Some(y), Some(m)) = (yr, mo) {
            if y > 0 && (1..=12).contains(&m) {
                months.push((y, m as u32));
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

pub fn fetch_monthly_report_pg(cfg: &AppConfig, year: i32, month: u32) -> Result<MonthlyReportData> {
    let num_days = days_in_month(year, month);
    let start_date = NaiveDate::from_ymd_opt(year, month, 1).context("invalid year/month")?;
    let next_month_start =
        NaiveDate::from_ymd_opt(year, month, num_days).context("invalid month end")? + Duration::days(1);

    let mut client = pg_connect(cfg, 5)?;
    let emp_rows = client.query(
        "SELECT emp_code, COALESCE(first_name, ''), COALESCE(last_name, '')
         FROM personnel_employee WHERE emp_code IS NOT NULL",
        &[],
    )?;
    let tx_rows = client.query(
        "SELECT emp_code, punch_time
         FROM iclock_transaction
         WHERE punch_time IS NOT NULL AND punch_time >= $1 AND punch_time < $2
         ORDER BY punch_time ASC",
        &[&start_date, &next_month_start],
    )?;

    let mut emp_names: HashMap<String, String> = HashMap::new();
    for row in emp_rows {
        let code_opt: Option<String> = row.get(0);
        if let Some(raw_code) = code_opt {
            let code = raw_code.trim().to_string();
            if !code.is_empty() {
                let fn_str: String = row.get(1);
                let ln_str: String = row.get(2);
                let full = format!("{} {}", fn_str, ln_str).trim().to_string();
                emp_names.insert(
                    code.clone(),
                    if full.is_empty() {
                        format!("Employee {code}")
                    } else {
                        full
                    },
                );
            }
        }
    }

    let mut punches: HashMap<(String, NaiveDate), Vec<NaiveDateTime>> = HashMap::new();
    for row in tx_rows {
        let code_opt: Option<String> = row.get(0);
        let dt_opt = get_local_naive_dt(&row, 1);
        if let (Some(raw_code), Some(local_dt)) = (code_opt, dt_opt) {
            let code = raw_code.trim().to_string();
            if !code.is_empty() {
                emp_names
                    .entry(code.clone())
                    .or_insert_with(|| format!("Employee {code}"));
                punches.entry((code, local_dt.date())).or_default().push(local_dt);
            }
        }
    }

    Ok(build_monthly_report(
        year,
        month,
        &emp_names,
        &punches,
        "BioTime PostgreSQL (Direct)",
    ))
}

pub fn fetch_raw_punches_pg(
    cfg: &AppConfig,
    year: i32,
    month: u32,
    emp_code: &str,
) -> Result<Vec<RawPunch>> {
    let num_days = days_in_month(year, month);
    let start_date = NaiveDate::from_ymd_opt(year, month, 1).context("invalid year/month")?;
    let next_month_start =
        NaiveDate::from_ymd_opt(year, month, num_days).context("invalid month end")? + Duration::days(1);

    let mut client = pg_connect(cfg, 5)?;
    let emp_name = client
        .query_opt(
            "SELECT COALESCE(first_name, ''), COALESCE(last_name, '')
             FROM personnel_employee WHERE emp_code = $1",
            &[&emp_code],
        )?
        .map(|r| {
            let fn_s: String = r.get(0);
            let ln_s: String = r.get(1);
            let full = format!("{fn_s} {ln_s}").trim().to_string();
            if full.is_empty() {
                format!("Employee {emp_code}")
            } else {
                full
            }
        })
        .unwrap_or_else(|| format!("Employee {emp_code}"));

    let rows = client.query(
        "SELECT punch_time, COALESCE(terminal_sn, ''), upload_time
         FROM iclock_transaction
         WHERE emp_code = $1 AND punch_time IS NOT NULL AND punch_time >= $2 AND punch_time < $3
         ORDER BY punch_time DESC",
        &[&emp_code, &start_date, &next_month_start],
    )?;

    let mut result = Vec::new();
    for row in rows {
        if let Some(dt) = get_local_naive_dt(&row, 0) {
            let terminal_sn: String = row.get(1);
            let upload_str = get_local_naive_dt(&row, 2)
                .map(|u| u.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_else(|| "-".to_string());
            result.push(RawPunch {
                emp_code: emp_code.to_string(),
                name: emp_name.clone(),
                punch_time: dt,
                date_str: dt.format("%d-%m-%y").to_string(),
                weekday: dt.format("%a").to_string(),
                time_str: dt.format("%H:%M:%S").to_string(),
                terminal_sn,
                synced_at: upload_str,
            });
        }
    }
    Ok(result)
}

pub fn sync_from_easytime_db(cfg: &AppConfig) -> Result<(usize, usize)> {
    if cfg.source_mode == "portable" {
        return Ok((0, 0));
    }

    let mut client = pg_connect(cfg, 4)?;
    let term_rows = client.query(
        "SELECT sn, ip_address, COALESCE(NULLIF(terminal_name, ''), NULLIF(alias, ''), 'ZKTeco Terminal')
         FROM iclock_terminal WHERE sn IS NOT NULL AND ip_address IS NOT NULL",
        &[],
    )?;
    let emp_rows = client.query(
        "SELECT emp_code, COALESCE(first_name, ''), COALESCE(last_name, '')
         FROM personnel_employee WHERE emp_code IS NOT NULL",
        &[],
    )?;
    let tx_rows = client.query(
        "SELECT emp_code, punch_time, COALESCE(terminal_sn, '')
         FROM iclock_transaction WHERE emp_code IS NOT NULL AND punch_time IS NOT NULL",
        &[],
    )?;

    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let mut terms = Vec::new();
    for row in term_rows {
        let sn_opt: Option<String> = row.get(0);
        let ip_opt: Option<String> = row.get(1);
        let name: String = row.get(2);
        if let (Some(sn_raw), Some(ip_raw)) = (sn_opt, ip_opt) {
            let sn = sn_raw.trim().to_string();
            let ip = ip_raw.split('/').next().unwrap_or("").trim().to_string();
            let tname = name.trim().to_string();
            if !sn.is_empty() && !ip.is_empty() {
                terms.push((
                    sn,
                    ip,
                    if tname.is_empty() {
                        "ZKTeco Terminal".to_string()
                    } else {
                        tname
                    },
                ));
            }
        }
    }

    let mut emps = Vec::new();
    for row in emp_rows {
        let code_opt: Option<String> = row.get(0);
        if let Some(code_raw) = code_opt {
            let code = code_raw.trim().to_string();
            if !code.is_empty() {
                let fn_s: String = row.get(1);
                let ln_s: String = row.get(2);
                let full = format!("{fn_s} {ln_s}").trim().to_string();
                emps.push((
                    code.clone(),
                    if full.is_empty() {
                        format!("Employee {code}")
                    } else {
                        full
                    },
                ));
            }
        }
    }

    let mut txs = Vec::new();
    for row in tx_rows {
        let code_opt: Option<String> = row.get(0);
        let dt_opt = get_local_naive_dt(&row, 1);
        let t_sn: String = row.get(2);
        if let (Some(code_raw), Some(dt)) = (code_opt, dt_opt) {
            let code = code_raw.trim().to_string();
            if !code.is_empty() {
                txs.push((
                    code,
                    dt.format("%Y-%m-%d %H:%M:%S").to_string(),
                    t_sn.trim().to_string(),
                ));
            }
        }
    }

    let mut conn = open_db()?;
    let tx = conn.transaction()?;
    for (sn, ip, tname) in &terms {
        tx.execute(
            "INSERT INTO devices (sn, ip, name) VALUES (?1, ?2, ?3)
             ON CONFLICT(sn) DO UPDATE SET ip = excluded.ip, name = excluded.name",
            params![sn, ip, tname],
        )?;
    }
    if !emps.is_empty() {
        let mut stmt = tx.prepare(
            "INSERT INTO employees (emp_code, name) VALUES (?1, ?2)
             ON CONFLICT(emp_code) DO UPDATE SET name = excluded.name",
        )?;
        for (code, name) in &emps {
            stmt.execute(params![code, name])?;
        }
    }
    let mut new_logs = 0usize;
    if !txs.is_empty() {
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO transactions (emp_code, punch_time, terminal_sn, synced_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (code, punch_str, t_sn) in &txs {
            new_logs += stmt.execute(params![code, punch_str, t_sn, now_str])?;
        }
    }
    tx.commit()?;

    log::info!(
        "Synced easyTimePro DB: {} terminals, {} employees, {} new punches",
        terms.len(),
        emps.len(),
        new_logs
    );
    Ok((txs.len(), new_logs))
}
