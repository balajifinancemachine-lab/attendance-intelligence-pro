package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
)

type AppConfig struct {
	AppTitle                        string   `json:"app_title"`
	RegisterTitle                   string   `json:"register_title"`
	DailyTitle                      string   `json:"daily_title"`
	SourceMode                      string   `json:"source_mode"`
	AttsiteIniPath                  string   `json:"attsite_ini_path"`
	PgHost                          string   `json:"pg_host"`
	PgPort                          int      `json:"pg_port"`
	PgDbname                        string   `json:"pg_dbname"`
	PgUser                          string   `json:"pg_user"`
	PgPassword                      string   `json:"pg_password"`
	ZkPort                          int      `json:"zk_port"`
	ZkCommkey                       int      `json:"zk_commkey"`
	ManualDeviceIP                  string   `json:"manual_device_ip"`
	AutoSyncEnabled                 bool     `json:"auto_sync_enabled"`
	AutoSyncIntervalSec             int      `json:"auto_sync_interval_sec"`
	ExportDir                       string   `json:"export_dir"`
	WhatsappPhones                  []string `json:"whatsapp_phones"`
	WhatsappCaptionTemplate         string   `json:"whatsapp_caption_template"`
	DailyJpgDPI                     int      `json:"daily_jpg_dpi"`
	DailyJpgQuality                 int      `json:"daily_jpg_quality"`
	DailyScheduleTime               string   `json:"daily_schedule_time"`
	MonthlyScheduleTime             string   `json:"monthly_schedule_time"`
	MonthlyWhatsappCaptionTemplate  string   `json:"monthly_whatsapp_caption_template"`
}

func defaultAppConfig(root string) AppConfig {
	return AppConfig{
		AppTitle:                       "Attendance Register Pro",
		RegisterTitle:                  "MONTHLY ATTENDANCE REGISTER",
		DailyTitle:                     "DAILY ATTENDANCE",
		SourceMode:                     "auto",
		AttsiteIniPath:                 `C:\easytime\attsite.ini`,
		PgHost:                         "127.0.0.1",
		PgPort:                         7496,
		PgDbname:                       "biotime",
		PgUser:                         "postgres",
		PgPassword:                     "123456",
		ZkPort:                         4370,
		ZkCommkey:                      0,
		AutoSyncIntervalSec:            60,
		ExportDir:                      filepath.Join(root, "export"),
		WhatsappPhones:                 []string{"919167298798", "918080089009", "919769602020"},
		WhatsappCaptionTemplate:        "Daily Attendance\n{date}",
		DailyJpgDPI:                    200,
		DailyJpgQuality:                92,
		DailyScheduleTime:              "23:55",
		MonthlyScheduleTime:            "06:00",
		MonthlyWhatsappCaptionTemplate: "Monthly Attendance Register (All Staff) - {month}",
	}
}

func discoverBaseDir() string {
	var candidates []string
	if exe, err := os.Executable(); err == nil {
		cur := filepath.Dir(exe)
		for i := 0; i < 4; i++ {
			candidates = append(candidates, cur)
			next := filepath.Dir(cur)
			if next == cur {
				break
			}
			cur = next
		}
	}
	if wd, err := os.Getwd(); err == nil {
		candidates = append(candidates, wd, filepath.Dir(wd))
	}
	for _, c := range candidates {
		if _, err := os.Stat(filepath.Join(c, "attendance_config.json")); err == nil {
			return c
		}
	}
	for _, c := range candidates {
		if _, err := os.Stat(filepath.Join(c, "attendance.db")); err == nil {
			return c
		}
	}
	wd, _ := os.Getwd()
	return wd
}

func configPath(root string) string {
	return filepath.Join(root, "attendance_config.json")
}

func dbPath(root string) string {
	return filepath.Join(root, "attendance.db")
}

func logPath(root string) string {
	return filepath.Join(root, "attendance.log")
}

func loadConfig(root string) AppConfig {
	cfg := defaultAppConfig(root)
	b, err := os.ReadFile(configPath(root))
	if err != nil {
		return cfg
	}
	_ = json.Unmarshal(b, &cfg)
	if len(cfg.WhatsappPhones) == 0 {
		cfg.WhatsappPhones = []string{"919167298798", "918080089009", "919769602020"}
	}
	if cfg.DailyScheduleTime == "" {
		cfg.DailyScheduleTime = "23:55"
	}
	if cfg.MonthlyScheduleTime == "" {
		cfg.MonthlyScheduleTime = "06:00"
	}
	if cfg.WhatsappCaptionTemplate == "" {
		cfg.WhatsappCaptionTemplate = "Daily Attendance\n{date}"
	}
	if cfg.MonthlyWhatsappCaptionTemplate == "" {
		cfg.MonthlyWhatsappCaptionTemplate = "Monthly Attendance Register (All Staff) - {month}"
	}
	if cfg.DailyJpgQuality <= 0 || cfg.DailyJpgQuality > 100 {
		cfg.DailyJpgQuality = 92
	}
	if strings.TrimSpace(cfg.ExportDir) == "" {
		cfg.ExportDir = filepath.Join(root, "export")
	}
	seedPGFromINI(&cfg)
	return cfg
}

func saveConfig(root string, cfg AppConfig) error {
	b, err := json.MarshalIndent(cfg, "", "  ")
	if err != nil {
		return err
	}
	tmp := configPath(root) + ".tmp"
	if err := os.WriteFile(tmp, b, 0o644); err != nil {
		return err
	}
	if err := os.Rename(tmp, configPath(root)); err != nil {
		_ = os.Remove(configPath(root))
		return os.Rename(tmp, configPath(root))
	}
	return nil
}

func (c AppConfig) ExportPath(root string) string {
	dir := strings.TrimSpace(c.ExportDir)
	if dir == "" {
		dir = filepath.Join(root, "export")
	}
	if !filepath.IsAbs(dir) {
		dir = filepath.Join(root, dir)
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		fallback := filepath.Join(root, "export")
		_ = os.MkdirAll(fallback, 0o755)
		return fallback
	}
	return dir
}
