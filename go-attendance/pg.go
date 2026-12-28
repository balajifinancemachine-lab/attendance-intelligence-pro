package main

import (
	"database/sql"
	"fmt"
	"strings"
	"time"

	_ "github.com/lib/pq"
)

func pgDSN(cfg AppConfig) string {
	return fmt.Sprintf("host=%s port=%d user=%s password=%s dbname=%s sslmode=disable connect_timeout=4",
		cfg.PgHost, cfg.PgPort, cfg.PgUser, cfg.PgPassword, cfg.PgDbname)
}

func testPGConnection(cfg AppConfig) (string, error) {
	db, err := sql.Open("postgres", pgDSN(cfg))
	if err != nil {
		return "", err
	}
	defer db.Close()
	var empCnt, txCnt int64
	if err := db.QueryRow(`SELECT COUNT(*) FROM personnel_employee`).Scan(&empCnt); err != nil {
		return "", err
	}
	if err := db.QueryRow(`SELECT COUNT(*) FROM iclock_transaction`).Scan(&txCnt); err != nil {
		return "", err
	}
	return fmt.Sprintf("Connected to %s@%s:%d (%d employees, %d punches)", cfg.PgDbname, cfg.PgHost, cfg.PgPort, empCnt, txCnt), nil
}

func syncFromEasyTimeDB(cfg AppConfig, sqliteDB *sql.DB) (int, int, error) {
	pgDB, err := sql.Open("postgres", pgDSN(cfg))
	if err != nil {
		return 0, 0, err
	}
	defer pgDB.Close()

	// Sync employees
	empRows, err := pgDB.Query(`SELECT emp_code, COALESCE(first_name,''), COALESCE(last_name,'') FROM personnel_employee WHERE emp_code IS NOT NULL`)
	if err != nil {
		return 0, 0, err
	}
	defer empRows.Close()
	empSynced := 0
	for empRows.Next() {
		var code, fn, ln string
		if empRows.Scan(&code, &fn, &ln) == nil {
			code = strings.TrimSpace(code)
			if code == "" {
				continue
			}
			full := strings.TrimSpace(fn + " " + ln)
			if full == "" {
				full = "Employee " + code
			}
			_, _ = sqliteDB.Exec(`INSERT INTO employees (emp_code, name) VALUES (?, ?) ON CONFLICT(emp_code) DO UPDATE SET name = excluded.name`, code, full)
			empSynced++
		}
	}

	// Sync recent transactions (last 120 days)
	since := time.Now().AddDate(0, 0, -120).Format("2006-01-02")
	txRows, err := pgDB.Query(`SELECT emp_code, punch_time, COALESCE(terminal_sn,'') FROM iclock_transaction WHERE punch_time >= $1 ORDER BY punch_time ASC`, since)
	if err != nil {
		return empSynced, 0, err
	}
	defer txRows.Close()
	syncedAt := time.Now().Format("2006-01-02 15:04:05")
	newTx := 0
	tx, err := sqliteDB.Begin()
	if err != nil {
		return empSynced, 0, err
	}
	stmt, err := tx.Prepare(`INSERT OR IGNORE INTO transactions (emp_code, punch_time, terminal_sn, synced_at) VALUES (?, ?, ?, ?)`)
	if err != nil {
		_ = tx.Rollback()
		return empSynced, 0, err
	}
	defer stmt.Close()
	for txRows.Next() {
		var code, sn string
		var pt time.Time
		if txRows.Scan(&code, &pt, &sn) == nil {
			code = strings.TrimSpace(code)
			if code == "" {
				continue
			}
			res, err := stmt.Exec(code, pt.Local().Format("2006-01-02 15:04:05"), sn, syncedAt)
			if err == nil {
				if n, _ := res.RowsAffected(); n > 0 {
					newTx++
				}
			}
		}
	}
	_ = tx.Commit()
	return empSynced, newTx, nil
}
