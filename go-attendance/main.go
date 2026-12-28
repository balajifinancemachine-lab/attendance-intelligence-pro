package main

import (
	"database/sql"
	"embed"
	"encoding/json"
	"flag"
	"fmt"
	"io/fs"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	_ "modernc.org/sqlite"
)

//go:embed web/*
var webFS embed.FS

var appDir string

func detectAppDir() string {
	if exe, err := os.Executable(); err == nil {
		return filepath.Dir(exe)
	}
	wd, _ := os.Getwd()
	return wd
}

func openDB() (*sql.DB, error) {
	p := filepath.Join(appDir, "attendance.db")
	dsn := fmt.Sprintf("file:%s?_pragma=busy_timeout(5000)&mode=ro", filepath.ToSlash(p))
	return sql.Open("sqlite", dsn)
}

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func openAppContainer(url string) {
	for _, c := range []string{
		`C:\Program Files\Google\Chrome\Application\chrome.exe`,
		`C:\Program Files (x86)\Google\Chrome\Application\chrome.exe`,
		`C:\Program Files\Chromium\Application\chrome.exe`,
		`C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe`,
	} {
		if _, err := os.Stat(c); err == nil {
			cmd := exec.Command(c, "--app="+url, "--window-size=1320,840")
			cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: 0x08000000}
			_ = cmd.Start()
			return
		}
	}
	_ = exec.Command("rundll32", "url.dll,FileProtocolHandler", url).Start()
}

func isValidMonth(ym string) bool {
	if len(ym) != 7 || ym[4] != '-' {
		return false
	}
	_, err := time.Parse("2006-01", ym)
	return err == nil
}

func main() {
	appDir = detectAppDir()
	portFlag := flag.Int("port", 18122, "Localhost HTTP port")
	noBrowser := flag.Bool("no-browser", false, "Start server without opening container window")
	flag.Parse()

	ln, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", *portFlag))
	if err != nil {
		ln, err = net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			os.Exit(1)
		}
	}
	port := ln.Addr().(*net.TCPAddr).Port
	url := fmt.Sprintf("http://127.0.0.1:%d", port)

	mux := http.NewServeMux()
	sub, _ := fs.Sub(webFS, "web")
	mux.Handle("/", http.FileServer(http.FS(sub)))

	mux.HandleFunc("/api/health", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true, "app": "Attendance Register Pro (Pure Go)"})
	})

	mux.HandleFunc("/api/stats", func(w http.ResponseWriter, r *http.Request) {
		db, err := openDB()
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		defer db.Close()
		var empCnt, txCnt, devCnt int
		_ = db.QueryRow("SELECT COUNT(*) FROM employees").Scan(&empCnt)
		_ = db.QueryRow("SELECT COUNT(*) FROM transactions").Scan(&txCnt)
		_ = db.QueryRow("SELECT COUNT(*) FROM devices").Scan(&devCnt)
		rows, err := db.Query("SELECT sn, ip, name, user_count, log_count, COALESCE(last_sync,'') FROM devices")
		var devs []map[string]any
		if err == nil {
			defer rows.Close()
			for rows.Next() {
				var sn, ip, name, ls string
				var uc, lc int
				if rows.Scan(&sn, &ip, &name, &uc, &lc, &ls) == nil {
					devs = append(devs, map[string]any{"sn": sn, "ip": ip, "name": name, "users": uc, "logs": lc, "last_sync": ls})
				}
			}
		}
		writeJSON(w, 200, map[string]any{
			"ok":           true,
			"employees":    empCnt,
			"transactions": txCnt,
			"devices":      devCnt,
			"device_list":  devs,
		})
	})

	mux.HandleFunc("/api/summary", func(w http.ResponseWriter, r *http.Request) {
		ym := strings.TrimSpace(r.URL.Query().Get("month"))
		if !isValidMonth(ym) {
			ym = time.Now().Format("2006-01")
		}
		db, err := openDB()
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		defer db.Close()
		rows, err := db.Query(`
			SELECT e.emp_code, e.name,
			       COUNT(DISTINCT substr(t.punch_time,1,10)) AS days_present,
			       COUNT(t.id) AS punches
			FROM employees e
			LEFT JOIN transactions t ON t.emp_code = e.emp_code AND substr(t.punch_time,1,7) = ?
			GROUP BY e.emp_code, e.name
			ORDER BY e.name ASC`, ym)
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		defer rows.Close()
		var list []map[string]any
		for rows.Next() {
			var code, name string
			var days, punches int
			if rows.Scan(&code, &name, &days, &punches) == nil {
				list = append(list, map[string]any{"emp_code": code, "name": name, "days_present": days, "punches": punches})
			}
		}
		writeJSON(w, 200, map[string]any{"ok": true, "month": ym, "rows": list})
	})

	mux.HandleFunc("/api/punches", func(w http.ResponseWriter, r *http.Request) {
		db, err := openDB()
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		defer db.Close()
		rows, err := db.Query(`
			SELECT t.emp_code, COALESCE(e.name, t.emp_code), t.punch_time, t.terminal_sn
			FROM transactions t
			LEFT JOIN employees e ON e.emp_code = t.emp_code
			ORDER BY t.punch_time DESC LIMIT 150`)
		if err != nil {
			writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
			return
		}
		defer rows.Close()
		var list []map[string]any
		for rows.Next() {
			var code, name, pt, sn string
			if rows.Scan(&code, &name, &pt, &sn) == nil {
				list = append(list, map[string]any{"emp_code": code, "name": name, "punch_time": pt, "sn": sn})
			}
		}
		writeJSON(w, 200, map[string]any{"ok": true, "rows": list})
	})

	mux.HandleFunc("/api/config", func(w http.ResponseWriter, r *http.Request) {
		p := filepath.Join(appDir, "attendance_config.json")
		if r.Method == http.MethodPost {
			var m map[string]any
			if err := json.NewDecoder(r.Body).Decode(&m); err != nil {
				writeJSON(w, 400, map[string]any{"ok": false, "error": err.Error()})
				return
			}
			b, _ := json.MarshalIndent(m, "", "  ")
			if err := os.WriteFile(p, b, 0o644); err != nil {
				writeJSON(w, 500, map[string]any{"ok": false, "error": err.Error()})
				return
			}
			writeJSON(w, 200, map[string]any{"ok": true})
			return
		}
		data, err := os.ReadFile(p)
		if err != nil {
			writeJSON(w, 200, map[string]any{})
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write(data)
	})

	mux.HandleFunc("/api/shutdown", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, 200, map[string]any{"ok": true})
		go func() { time.Sleep(150 * time.Millisecond); os.Exit(0) }()
	})

	if !*noBrowser {
		go func() { time.Sleep(250 * time.Millisecond); openAppContainer(url) }()
	}
	_ = http.Serve(ln, mux)
}
