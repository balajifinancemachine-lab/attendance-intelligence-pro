package main

import (
	"testing"
)

func TestParseYearMonth(t *testing.T) {
	y, m, ok := parseYearMonth("2026-11")
	if !ok || y != 2026 || m != 11 {
		t.Fatalf("expected 2026-11 ok, got %d-%d %v", y, m, ok)
	}
	if _, _, ok := parseYearMonth("2026-13"); ok {
		t.Fatalf("expected invalid month")
	}
	if !cmpEmpCode("2", "10") {
		t.Fatalf("expected numeric sort 2 < 10")
	}
}

func TestDefaultConfig(t *testing.T) {
	cfg := defaultAppConfig(`C:\Attendance`)
	if len(cfg.WhatsappPhones) != 3 {
		t.Fatalf("expected 3 default phones, got %d", len(cfg.WhatsappPhones))
	}
	if cfg.DailyScheduleTime != "23:55" || cfg.MonthlyScheduleTime != "06:00" {
		t.Fatalf("unexpected schedules: daily=%s monthly=%s", cfg.DailyScheduleTime, cfg.MonthlyScheduleTime)
	}
}
