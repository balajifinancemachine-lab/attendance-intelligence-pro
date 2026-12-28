package main

import (
	"database/sql"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func appendAttendanceLog(root, msg string) {
	f, err := os.OpenFile(logPath(root), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	_, _ = fmt.Fprintf(f, "%s [INFO] %s\n", time.Now().Format("2006-01-02 15:04:05,000"), msg)
}

func buildMux(root string, db *sql.DB) *http.ServeMux {
	mux := http.NewServeMux()

	// Serve real Attendance HTML dashboard
	mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/" && r.URL.Path != "/index.html" {
			http.NotFound(w, r)
			return
		}
		htmlPath := filepath.Join(root, "assets", "index.html")
		if b, err := os.ReadFile(htmlPath); err == nil {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			_, _ = w.Write(b)
			return
		}
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = w.Write([]byte(`<html><body style="font-family:sans-serif;background:#0f172a;color:#f8fafc;padding:24px"><h1>Attendance Register Pro (Pure Go)</h1><p>API running. Endpoints: /api/health, /api/overview, /api/employees, /api/summary, /api/daily, /api/config, /api/scheduler/status</p></body></html>`))
	})

	mux.HandleFunc("/api/health", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true, "engine": "go", "app": "Attendance Register Pro"})
	})

	mux.HandleFunc("/api/overview", func(w http.ResponseWriter, r *http.Request) {
		var emps, txs, devs int64
		_ = db.QueryRow(`SELECT COUNT(*) FROM employees`).Scan(&emps)
		_ = db.QueryRow(`SELECT COUNT(*) FROM transactions`).Scan(&txs)
		_ = db.QueryRow(`SELECT COUNT(*) FROM devices`).Scan(&devs)
		var lastTx string
		_ = db.QueryRow(`SELECT COALESCE(MAX(punch_time), '-') FROM transactions`).Scan(&lastTx)
		writeJSON(w, 200, map[string]any{
			"ok":           true,
			"employees":    emps,
			"transactions": txs,
			"devices":      devs,
			"last_punch":   lastTx,
			"scheduler":    getSchedulerStatus(),
		})
	})

	mux.HandleFunc("/api/employees", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true, "employees": loadEmployees(db)})
	})

	mux.HandleFunc("/api/devices", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true, "devices": loadDevices(db)})
	})

	mux.HandleFunc("/api/summary", func(w http.ResponseWriter, r *http.Request) {
		now := time.Now()
		y, _ := strconv.Atoi(r.URL.Query().Get("year"))
		m, _ := strconv.Atoi(r.URL.Query().Get("month"))
		if y < 2000 || y > 2100 {
			y = now.Year()
		}
		if m < 1 || m > 12 {
			m = int(now.Month())
		}
		rep := buildMonthlyReport(db, y, m)
		var rows []map[string]any
		for _, e := range rep.Employees {
			rows = append(rows, map[string]any{
				"emp_code":          e.EmpCode,
				"name":              e.Name,
				"present_days":      e.PresentDays,
				"complete_days":     e.CompleteDays,
				"single_punch_days": e.SinglePunchDays,
				"absent_days":       e.AbsentDays,
				"total_work":        e.TotalWorkStr(),
			})
		}
		writeJSON(w, 200, map[string]any{"ok": true, "year": y, "month": m, "month_key": rep.MonthKey, "rows": rows})
	})

	mux.HandleFunc("/api/daily", func(w http.ResponseWriter, r *http.Request) {
		ds := strings.TrimSpace(r.URL.Query().Get("date"))
		d := time.Now()
		if ds != "" {
			if parsed, err := time.ParseInLocation("2006-01-02", ds, time.Local); err == nil {
				d = parsed
			}
		}
		writeJSON(w, 200, map[string]any{"ok": true, "date": d.Format("2006-01-02"), "rows": loadDailyRows(db, d)})
	})

	mux.HandleFunc("/api/config", func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			writeJSON(w, 200, loadConfig(root))
			return
		}
		var cfg AppConfig
		if err := json.NewDecoder(r.Body).Decode(&cfg); err != nil {
			writeJSON(w, 400, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		if err := saveConfig(root, cfg); err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		appendAttendanceLog(root, "Updated attendance_config.json via Go API")
		writeJSON(w, 200, map[string]any{"ok": true})
	})

	mux.HandleFunc("/api/scheduler/status", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true, "scheduler": getSchedulerStatus()})
	})

	mux.HandleFunc("/api/sync", func(w http.ResponseWriter, r *http.Request) {
		cfg := loadConfig(root)
		res := syncAllSources(cfg, db)
		appendAttendanceLog(root, fmt.Sprintf("Sync complete: pg_emps=%d pg_new=%d zk_online=%d/%d", res.PgEmps, res.PgNew, res.ZKOnline, res.ZKChecked))
		writeJSON(w, 200, res)
	})

	mux.HandleFunc("/api/pg-test", func(w http.ResponseWriter, r *http.Request) {
		cfg := loadConfig(root)
		msg, err := testPGConnection(cfg)
		if err != nil {
			writeJSON(w, 200, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		writeJSON(w, 200, map[string]any{"ok": true, "message": msg})
	})

	mux.HandleFunc("/api/export/monthly", func(w http.ResponseWriter, r *http.Request) {
		now := time.Now()
		y, _ := strconv.Atoi(r.URL.Query().Get("year"))
		m, _ := strconv.Atoi(r.URL.Query().Get("month"))
		if y < 2000 || m < 1 || m > 12 {
			prev := now.AddDate(0, -1, 0)
			y, m = prev.Year(), int(prev.Month())
		}
		cfg := loadConfig(root)
		rep := buildMonthlyReport(db, y, m)
		outPath := filepath.Join(cfg.ExportPath(root), fmt.Sprintf("AllStaff_Attendance_%s.pdf", rep.MonthKey))
		pages, err := exportMonthlyAllStaffPDF(cfg, root, rep, outPath)
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		writeJSON(w, 200, map[string]any{"ok": true, "file": outPath, "pages": pages})
	})

	mux.HandleFunc("/api/export/xlsx", func(w http.ResponseWriter, r *http.Request) {
		now := time.Now()
		y, _ := strconv.Atoi(r.URL.Query().Get("year"))
		m, _ := strconv.Atoi(r.URL.Query().Get("month"))
		if y < 2000 || m < 1 || m > 12 {
			prev := now.AddDate(0, -1, 0)
			y, m = prev.Year(), int(prev.Month())
		}
		cfg := loadConfig(root)
		rep := buildMonthlyReport(db, y, m)
		outPath, err := exportMonthlyAllStaffXLSX(cfg, root, rep, "")
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		writeJSON(w, 200, map[string]any{"ok": true, "file": outPath})
	})

	mux.HandleFunc("/api/export/daily", func(w http.ResponseWriter, r *http.Request) {
		ds := strings.TrimSpace(r.URL.Query().Get("date"))
		d := time.Now()
		if ds != "" {
			if parsed, err := time.ParseInLocation("2006-01-02", ds, time.Local); err == nil {
				d = parsed
			}
		}
		cfg := loadConfig(root)
		outPath, err := exportDailyA4PDF(cfg, root, d, loadDailyRows(db, d))
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		writeJSON(w, 200, map[string]any{"ok": true, "file": outPath})
	})

	mux.HandleFunc("/api/logs", func(w http.ResponseWriter, r *http.Request) {
		b, err := os.ReadFile(logPath(root))
		if err != nil {
			writeJSON(w, 200, map[string]any{"ok": true, "lines": []string{}})
			return
		}
		lines := strings.Split(strings.ReplaceAll(string(b), "\r\n", "\n"), "\n")
		if len(lines) > 150 {
			lines = lines[len(lines)-150:]
		}
		writeJSON(w, 200, map[string]any{"ok": true, "lines": lines})
	})

	mux.HandleFunc("/api/shutdown", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true})
		go func() { time.Sleep(150 * time.Millisecond); os.Exit(0) }()
	})

	return mux
}
