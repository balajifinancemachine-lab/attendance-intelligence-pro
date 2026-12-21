use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayRecord {
    pub day_date: NaiveDate,
    pub date_str: String,
    pub weekday: String,
    pub time_in: String,
    pub time_out: String,
    pub punch_count: usize,
    pub raw_times: Vec<String>,
    pub work_minutes: u32,
}

impl DayRecord {
    pub fn is_present(&self) -> bool {
        self.punch_count > 0
    }

    pub fn is_missing(&self) -> bool {
        self.time_in == "-" || self.time_out == "-"
    }

    pub fn work_hours_str(&self) -> String {
        if self.work_minutes == 0 {
            "-".to_string()
        } else {
            let hrs = self.work_minutes / 60;
            let mins = self.work_minutes % 60;
            format!("{hrs}h {mins:02}m")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmployeeReport {
    pub emp_code: String,
    pub name: String,
    pub days: Vec<DayRecord>,
    pub present_days: u32,
    pub complete_days: u32,
    pub single_punch_days: u32,
    pub absent_days: u32,
    pub total_work_minutes: u32,
}

impl EmployeeReport {
    pub fn total_work_str(&self) -> String {
        let hrs = self.total_work_minutes / 60;
        let mins = self.total_work_minutes % 60;
        format!("{hrs}h {mins:02}m")
    }
}

#[derive(Debug, Clone)]
pub struct MonthlyReportData {
    pub year: i32,
    pub month: u32,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub employees: Vec<EmployeeReport>,
    pub source_label: String,
    pub generated_at: NaiveDateTime,
}

#[derive(Debug, Clone)]
pub struct SavedDevice {
    pub sn: String,
    pub ip: String,
    pub name: String,
    pub user_count: i64,
    pub log_count: i64,
    pub last_sync: String,
}

#[derive(Debug, Clone)]
pub struct RawPunch {
    pub emp_code: String,
    pub name: String,
    pub punch_time: NaiveDateTime,
    pub date_str: String,
    pub weekday: String,
    pub time_str: String,
    pub terminal_sn: String,
    pub synced_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct SyncSummary {
    pub synced_ok: usize,
    pub total_logs: usize,
    pub total_new: usize,
    pub errors: Vec<String>,
}
