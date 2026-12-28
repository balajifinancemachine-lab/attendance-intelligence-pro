package main

import (
	"database/sql"
	"fmt"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"

	_ "modernc.org/sqlite"
)

type SavedDevice struct {
	SN        string `json:"sn"`
	IP        string `json:"ip"`
	Name      string `json:"name"`
	UserCount int64  `json:"user_count"`
	LogCount  int64  `json:"log_count"`
	LastSync  string `json:"last_sync"`
}

type Employee struct {
	EmpCode string `json:"emp_code"`
	Name    string `json:"name"`
}

type DayRecord struct {
	DateStr     string   `json:"date_str"`
	Weekday     string   `json:"weekday"`
	TimeIn      string   `json:"time_in"`
	TimeOut     string   `json:"time_out"`
	PunchCount  int      `json:"punch_count"`
	RawTimes    []string `json:"raw_times"`
	WorkMinutes int      `json:"work_minutes"`
}

func (d DayRecord) WorkHoursStr() string {
	if d.WorkMinutes <= 0 {
		return "-"
	}
	return fmt.Sprintf("%dh %02dm", d.WorkMinutes/60, d.WorkMinutes%60)
}

type EmployeeReport struct {
	EmpCode          string      `json:"emp_code"`
	Name             string      `json:"name"`
	Days             []DayRecord `json:"days"`
	PresentDays      int         `json:"present_days"`
	CompleteDays     int         `json:"complete_days"`
	SinglePunchDays  int         `json:"single_punch_days"`
	AbsentDays       int         `json:"absent_days"`
	TotalWorkMinutes int         `json:"total_work_minutes"`
}

func (e EmployeeReport) TotalWorkStr() string {
	return fmt.Sprintf("%dh %02dm", e.TotalWorkMinutes/60, e.TotalWorkMinutes%60)
}

type MonthlyReport struct {
	Year      int              `json:"year"`
	Month     int              `json:"month"`
	MonthKey  string           `json:"month_key"`
	Employees []EmployeeReport `json:"employees"`
}

type DailyRow struct {
	EmpCode     string `json:"emp_code"`
	Name        string `json:"name"`
	TimeIn      string `json:"time_in"`
	TimeOut     string `json:"time_out"`
	PunchCount  int    `json:"punch_count"`
	WorkMinutes int    `json:"work_minutes"`
	Status      string `json:"status"`
}

func openDB(root string) (*sql.DB, error) {
	dsn := fmt.Sprintf("file:%s?_pragma=busy_timeout(5000)&_pragma=journal_mode(WAL)", filepath.ToSlash(dbPath(root)))
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	schema := `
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
	`
	_, _ = db.Exec(schema)
	return db, nil
}

func cmpEmpCode(a, b string) bool {
	ai, aErr := strconv.ParseInt(a, 10, 64)
	bi, bErr := strconv.ParseInt(b, 10, 64)
	if aErr == nil && bErr == nil {
		if ai != bi {
			return ai < bi
		}
		return a < b
	}
	if aErr == nil {
		return true
	}
	if bErr == nil {
		return false
	}
	return a < b
}

func parsePunchTime(s string) (time.Time, bool) {
	for _, layout := range []string{"2006-01-02 15:04:05", "2006-01-02T15:04:05", "2006-01-02 15:04"} {
		if t, err := time.ParseInLocation(layout, strings.TrimSpace(s), time.Local); err == nil {
			return t, true
		}
	}
	return time.Time{}, false
}

func loadEmployees(db *sql.DB) []Employee {
	rows, err := db.Query(`SELECT emp_code, name FROM employees`)
	if err != nil {
		return []Employee{}
	}
	defer rows.Close()
	var out []Employee
	for rows.Next() {
		var e Employee
		if rows.Scan(&e.EmpCode, &e.Name) == nil {
			out = append(out, e)
		}
	}
	sort.Slice(out, func(i, j int) bool { return cmpEmpCode(out[i].EmpCode, out[j].EmpCode) })
	return out
}

func loadDevices(db *sql.DB) []SavedDevice {
	rows, err := db.Query(`SELECT sn, ip, name, user_count, log_count, COALESCE(last_sync, '-') FROM devices ORDER BY sn`)
	if err != nil {
		return []SavedDevice{}
	}
	defer rows.Close()
	var out []SavedDevice
	for rows.Next() {
		var d SavedDevice
		if rows.Scan(&d.SN, &d.IP, &d.Name, &d.UserCount, &d.LogCount, &d.LastSync) == nil {
			out = append(out, d)
		}
	}
	return out
}

func loadDailyRows(db *sql.DB, date time.Time) []DailyRow {
	emps := loadEmployees(db)
	dateStr := date.Format("2006-01-02")
	punches := map[string][]time.Time{}
	rows, err := db.Query(`SELECT emp_code, punch_time FROM transactions WHERE punch_time LIKE ? ORDER BY punch_time`, dateStr+"%")
	if err == nil {
		defer rows.Close()
		for rows.Next() {
			var code, pt string
			if rows.Scan(&code, &pt) == nil {
				if t, ok := parsePunchTime(pt); ok {
					punches[code] = append(punches[code], t)
				}
			}
		}
	}
	out := make([]DailyRow, 0, len(emps))
	for _, e := range emps {
		ps := punches[e.EmpCode]
		sort.Slice(ps, func(i, j int) bool { return ps[i].Before(ps[j]) })
		r := DailyRow{EmpCode: e.EmpCode, Name: e.Name, TimeIn: "-", TimeOut: "-", PunchCount: len(ps)}
		if len(ps) == 0 {
			r.Status = "ABSENT"
		} else if len(ps) == 1 {
			r.TimeIn = ps[0].Format("15:04")
			r.Status = "SINGLE"
		} else {
			r.TimeIn = ps[0].Format("15:04")
			r.TimeOut = ps[len(ps)-1].Format("15:04")
			r.WorkMinutes = int(ps[len(ps)-1].Sub(ps[0]).Minutes())
			r.Status = "PRESENT"
		}
		out = append(out, r)
	}
	return out
}

func buildMonthlyReport(db *sql.DB, year, month int) MonthlyReport {
	emps := loadEmployees(db)
	start := time.Date(year, time.Month(month), 1, 0, 0, 0, 0, time.Local)
	end := start.AddDate(0, 1, -1)
	numDays := end.Day()
	prefix := fmt.Sprintf("%04d-%02d", year, month)
	today := time.Now()
	todayDate := time.Date(today.Year(), today.Month(), today.Day(), 0, 0, 0, 0, time.Local)

	punches := map[string][]time.Time{}
	rows, err := db.Query(`SELECT emp_code, punch_time FROM transactions WHERE punch_time LIKE ? ORDER BY punch_time`, prefix+"%")
	if err == nil {
		defer rows.Close()
		for rows.Next() {
			var code, pt string
			if rows.Scan(&code, &pt) == nil {
				if t, ok := parsePunchTime(pt); ok {
					k := code + "|" + t.Format("2006-01-02")
					punches[k] = append(punches[k], t)
				}
			}
		}
	}

	rep := MonthlyReport{Year: year, Month: month, MonthKey: prefix, Employees: make([]EmployeeReport, 0, len(emps))}
	for _, e := range emps {
		name := e.Name
		if name == "" {
			name = "Employee " + e.EmpCode
		}
		er := EmployeeReport{EmpCode: e.EmpCode, Name: name, Days: make([]DayRecord, 0, numDays)}
		for d := 1; d <= numDays; d++ {
			cur := time.Date(year, time.Month(month), d, 0, 0, 0, 0, time.Local)
			ds := cur.Format("2006-01-02")
			ps := punches[e.EmpCode+"|"+ds]
			sort.Slice(ps, func(i, j int) bool { return ps[i].Before(ps[j]) })
			dr := DayRecord{DateStr: ds, Weekday: cur.Format("Mon"), TimeIn: "-", TimeOut: "-", PunchCount: len(ps)}
			for _, p := range ps {
				dr.RawTimes = append(dr.RawTimes, p.Format("15:04:05"))
			}
			if len(ps) == 0 {
				if !cur.After(todayDate) {
					er.AbsentDays++
				}
			} else {
				er.PresentDays++
				dr.TimeIn = ps[0].Format("15:04")
				if len(ps) >= 2 {
					dr.TimeOut = ps[len(ps)-1].Format("15:04")
					dr.WorkMinutes = int(ps[len(ps)-1].Sub(ps[0]).Minutes())
					er.CompleteDays++
					er.TotalWorkMinutes += dr.WorkMinutes
				} else {
					er.SinglePunchDays++
				}
			}
			er.Days = append(er.Days, dr)
		}
		rep.Employees = append(rep.Employees, er)
	}
	return rep
}
