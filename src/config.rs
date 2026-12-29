use anyhow::{Context, Result};
use configparser::ini::Ini;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub fn base_dir() -> PathBuf {
    // 1. Prefer the directory containing attendance_config.json near the executable
    //    (walk up from exe dir so target\release\attendance_register.exe finds project root).
    if let Ok(exe) = std::env::current_exe() {
        let mut dir_opt = exe.parent();
        for _ in 0..4 {
            let Some(dir) = dir_opt else { break };
            if dir.join("attendance_config.json").exists() {
                return dir.to_path_buf();
            }
            dir_opt = dir.parent();
        }
    }
    // 2. Check current working directory for config or existing DB.
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("attendance_config.json").exists() || cwd.join("attendance.db").exists() {
            return cwd;
        }
    }
    // 3. Fallback: walk up from exe looking for attendance.db (skipping target/{debug,release} empty DBs).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let is_cargo_target = parent
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("release") || n.eq_ignore_ascii_case("debug"))
                && parent
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("target"));
            if !is_cargo_target && parent.join("attendance.db").exists() {
                return parent.to_path_buf();
            }
            if is_cargo_target {
                if let Some(root) = parent.parent().and_then(|p| p.parent()) {
                    return root.to_path_buf();
                }
            }
            return parent.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    base_dir().join("attendance_config.json")
}

pub fn db_path() -> PathBuf {
    base_dir().join("attendance.db")
}

pub fn legacy_db_path() -> PathBuf {
    base_dir().join("attendance_portable.db")
}

pub fn log_path() -> PathBuf {
    base_dir().join("attendance.log")
}

fn default_app_title() -> String {
    "Attendance Register Pro".to_string()
}
fn default_register_title() -> String {
    "MONTHLY ATTENDANCE REGISTER".to_string()
}
fn default_daily_title() -> String {
    "DAILY ATTENDANCE".to_string()
}
fn default_source_mode() -> String {
    "auto".to_string()
}
fn default_attsite_ini_path() -> String {
    r"C:\easytime\attsite.ini".to_string()
}
fn default_pg_host() -> String {
    "127.0.0.1".to_string()
}
fn default_pg_port() -> u16 {
    7496
}
fn default_pg_dbname() -> String {
    "biotime".to_string()
}
fn default_pg_user() -> String {
    "postgres".to_string()
}
fn default_pg_password() -> String {
    "123456".to_string()
}
fn default_zk_port() -> u16 {
    4370
}
fn default_zk_commkey() -> u32 {
    0
}
fn default_auto_sync_interval_sec() -> u32 {
    60
}
fn default_export_dir() -> String {
    base_dir().join("export").to_string_lossy().into_owned()
}
fn default_whatsapp_phones() -> Vec<String> {
    vec![
        "919167298798".to_string(),
        "918080089009".to_string(),
        "919769602020".to_string(),
    ]
}
fn default_whatsapp_caption_template() -> String {
    "Daily Attendance\n{date}".to_string()
}
fn default_daily_jpg_dpi() -> u32 {
    200
}
fn default_daily_jpg_quality() -> u8 {
    92
}
fn default_daily_schedule_time() -> String {
    "23:55".to_string()
}
fn default_monthly_schedule_time() -> String {
    "06:00".to_string()
}
fn default_monthly_whatsapp_caption_template() -> String {
    "Monthly Attendance Register (All Staff) - {month}".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(default = "default_app_title")]
    pub app_title: String,
    #[serde(default = "default_register_title")]
    pub register_title: String,
    #[serde(default = "default_daily_title")]
    pub daily_title: String,
    #[serde(default = "default_source_mode")]
    pub source_mode: String,
    #[serde(default = "default_attsite_ini_path")]
    pub attsite_ini_path: String,
    #[serde(default = "default_pg_host")]
    pub pg_host: String,
    #[serde(default = "default_pg_port")]
    pub pg_port: u16,
    #[serde(default = "default_pg_dbname")]
    pub pg_dbname: String,
    #[serde(default = "default_pg_user")]
    pub pg_user: String,
    #[serde(default = "default_pg_password")]
    pub pg_password: String,
    #[serde(default)]
    pub pg_ssl: bool,
    #[serde(default = "default_zk_port")]
    pub zk_port: u16,
    #[serde(default = "default_zk_commkey")]
    pub zk_commkey: u32,
    #[serde(default)]
    pub manual_device_ip: String,
    #[serde(default)]
    pub auto_sync_enabled: bool,
    #[serde(default = "default_auto_sync_interval_sec")]
    pub auto_sync_interval_sec: u32,
    #[serde(default = "default_export_dir")]
    pub export_dir: String,
    #[serde(default = "default_whatsapp_phones")]
    pub whatsapp_phones: Vec<String>,
    #[serde(default = "default_whatsapp_caption_template")]
    pub whatsapp_caption_template: String,
    #[serde(default = "default_daily_jpg_dpi")]
    pub daily_jpg_dpi: u32,
    #[serde(default = "default_daily_jpg_quality")]
    pub daily_jpg_quality: u8,
    #[serde(default = "default_daily_schedule_time")]
    pub daily_schedule_time: String,
    #[serde(default = "default_monthly_schedule_time")]
    pub monthly_schedule_time: String,
    #[serde(default = "default_monthly_whatsapp_caption_template")]
    pub monthly_whatsapp_caption_template: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            app_title: default_app_title(),
            register_title: default_register_title(),
            daily_title: default_daily_title(),
            source_mode: default_source_mode(),
            attsite_ini_path: default_attsite_ini_path(),
            pg_host: default_pg_host(),
            pg_port: default_pg_port(),
            pg_dbname: default_pg_dbname(),
            pg_user: default_pg_user(),
            pg_password: default_pg_password(),
            pg_ssl: false,
            zk_port: default_zk_port(),
            zk_commkey: default_zk_commkey(),
            manual_device_ip: String::new(),
            auto_sync_enabled: false,
            auto_sync_interval_sec: default_auto_sync_interval_sec(),
            export_dir: default_export_dir(),
            whatsapp_phones: default_whatsapp_phones(),
            whatsapp_caption_template: default_whatsapp_caption_template(),
            daily_jpg_dpi: default_daily_jpg_dpi(),
            daily_jpg_quality: default_daily_jpg_quality(),
            daily_schedule_time: default_daily_schedule_time(),
            monthly_schedule_time: default_monthly_schedule_time(),
            monthly_whatsapp_caption_template: default_monthly_whatsapp_caption_template(),
        }
    }
}

impl AppConfig {
    pub fn export_path(&self) -> PathBuf {
        let trimmed = self.export_dir.trim();
        if trimmed.is_empty() {
            return base_dir().join("export");
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            if p.exists() || fs::create_dir_all(p).is_ok() {
                p.to_path_buf()
            } else {
                let fallback = base_dir().join("export");
                log::warn!(
                    "Configured export_dir '{}' is unavailable on this PC; falling back to '{}'",
                    p.display(),
                    fallback.display()
                );
                fallback
            }
        } else {
            base_dir().join(p)
        }
    }

    pub fn resolve_pg_password(&self) -> zeroize::Zeroizing<String> {
        let user = if self.pg_user.trim().is_empty() {
            "postgres"
        } else {
            self.pg_user.trim()
        };
        if let Ok(entry) = keyring::Entry::new("AttendanceRegisterPro", user) {
            if let Ok(secret) = entry.get_password() {
                if !secret.is_empty() {
                    return zeroize::Zeroizing::new(secret);
                }
            }
        }
        zeroize::Zeroizing::new(self.pg_password.clone())
    }

    pub fn store_pg_password_keyring(&self) -> bool {
        let user = if self.pg_user.trim().is_empty() {
            "postgres"
        } else {
            self.pg_user.trim()
        };
        if !self.pg_password.is_empty() {
            if let Ok(entry) = keyring::Entry::new("AttendanceRegisterPro", user) {
                return entry.set_password(&self.pg_password).is_ok();
            }
        }
        false
    }

    pub fn seed_pg_from_ini(&mut self) {
        let ini_path = Path::new(&self.attsite_ini_path);
        if !ini_path.exists() {
            return;
        }
        let mut ini = Ini::new();
        match ini.load(ini_path) {
            Ok(_) => {
                if let Some(host) = ini.get("DATABASE", "HOST") {
                    let h = host.trim();
                    if !h.is_empty() {
                        self.pg_host = h.to_string();
                    }
                }
                if let Some(port) = ini.get("DATABASE", "PORT") {
                    if let Ok(p) = port.trim().parse::<u16>() {
                        self.pg_port = p;
                    }
                }
                if let Some(name) = ini.get("DATABASE", "NAME") {
                    let n = name.trim();
                    if !n.is_empty() {
                        self.pg_dbname = n.to_string();
                    }
                }
                if let Some(user) = ini.get("DATABASE", "USER") {
                    let u = user.trim();
                    if !u.is_empty() {
                        self.pg_user = u.to_string();
                    }
                }
                if let Some(pw) = ini.get("DATABASE", "PASSWORD") {
                    let p = pw.trim();
                    if !p.is_empty() {
                        self.pg_password = p.to_string();
                    }
                }
            }
            Err(e) => {
                log::warn!("Failed to read {}: {}", ini_path.display(), e);
            }
        }
    }
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    if path.exists() {
        match fs::read_to_string(&path) {
            Ok(content) => match serde_json::from_str::<AppConfig>(&content) {
                Ok(mut cfg) => {
                    if cfg.pg_password.is_empty() {
                        let resolved = cfg.resolve_pg_password();
                        if !resolved.is_empty() {
                            cfg.pg_password = resolved.to_string();
                        }
                    }
                    return cfg;
                }
                Err(e) => {
                    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
                    let bak = path.with_extension(format!("corrupt_{ts}.json"));
                    let _ = fs::rename(&path, &bak);
                    log::warn!("Corrupt config backed up to {}, using defaults: {}", bak.display(), e);
                }
            },
            Err(e) => log::warn!("Failed to read {}, using defaults: {}", path.display(), e),
        }
        AppConfig::default()
    } else {
        let mut cfg = AppConfig::default();
        cfg.seed_pg_from_ini();
        cfg
    }
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let stored_in_keyring = cfg.store_pg_password_keyring();
    let mut disk_cfg = cfg.clone();
    if stored_in_keyring {
        disk_cfg.pg_password.clear();
    }
    let path = config_path();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let json = serde_json::to_string_pretty(&disk_cfg).context("serialize AppConfig")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create temp config in {}", parent.display()))?;
    std::io::Write::write_all(&mut tmp, json.as_bytes())?;
    let _ = tmp.as_file().sync_all();
    tmp.persist(&path)
        .map_err(|pe| pe.error)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}
