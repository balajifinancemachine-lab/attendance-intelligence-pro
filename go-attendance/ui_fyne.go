package main

import (
	"database/sql"
	"fmt"
	"image/color"
	"os"
	"strings"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/app"
	"fyne.io/fyne/v2/container"
	"fyne.io/fyne/v2/theme"
	"fyne.io/fyne/v2/widget"
)

type attTheme struct{ dark bool }

func (t attTheme) Color(n fyne.ThemeColorName, v fyne.ThemeVariant) color.Color {
	if t.dark {
		switch n {
		case theme.ColorNameBackground:
			return color.RGBA{11, 16, 32, 255}
		case theme.ColorNameInputBackground:
			return color.RGBA{21, 30, 52, 255}
		case theme.ColorNamePrimary:
			return color.RGBA{16, 185, 129, 255}
		case theme.ColorNameForeground:
			return color.RGBA{241, 245, 249, 255}
		}
		return theme.DefaultTheme().Color(n, theme.VariantDark)
	}
	return theme.DefaultTheme().Color(n, theme.VariantLight)
}
func (t attTheme) Font(s fyne.TextStyle) fyne.Resource    { return theme.DefaultTheme().Font(s) }
func (t attTheme) Icon(n fyne.ThemeIconName) fyne.Resource { return theme.DefaultTheme().Icon(n) }
func (t attTheme) Size(n fyne.ThemeSizeName) float32       { return theme.DefaultTheme().Size(n) }

func runAttendanceFyneGUI(root string, db *sql.DB) {
	a := app.NewWithID("com.jmd.attendance")
	isDark := true
	a.Settings().SetTheme(htmlLikeTheme{dark: isDark})

	w := a.NewWindow("Attendance Register Pro — Native Go (Fyne)")
	w.Resize(fyne.NewSize(1240, 780))

	statusLbl := widget.NewLabel("Ready")
	statusLbl.TextStyle = fyne.TextStyle{Bold: true}
	themeBtn := widget.NewButton("Light Theme", nil)
	themeBtn.OnTapped = func() {
		isDark = !isDark
		a.Settings().SetTheme(htmlLikeTheme{dark: isDark})
		if isDark {
			themeBtn.SetText("Light Theme")
		} else {
			themeBtn.SetText("Dark Theme")
		}
	}

	header := container.NewBorder(nil, nil,
		widget.NewLabelWithStyle("Attendance Register Pro", fyne.TextAlignLeading, fyne.TextStyle{Bold: true}),
		container.NewHBox(statusLbl, themeBtn),
	)

	// Dashboard tab
	kpiEmps := widget.NewLabel("...")
	kpiTx := widget.NewLabel("...")
	kpiDevs := widget.NewLabel("...")
	kpiLast := widget.NewLabel("...")
	refreshDash := func() {
		var emps, txs, devs int64
		var lastTx string
		_ = db.QueryRow(`SELECT COUNT(*) FROM employees`).Scan(&emps)
		_ = db.QueryRow(`SELECT COUNT(*) FROM transactions`).Scan(&txs)
		_ = db.QueryRow(`SELECT COUNT(*) FROM devices`).Scan(&devs)
		_ = db.QueryRow(`SELECT COALESCE(MAX(punch_time), '-') FROM transactions`).Scan(&lastTx)
		kpiEmps.SetText(fmt.Sprintf("%d", emps))
		kpiTx.SetText(fmt.Sprintf("%d", txs))
		kpiDevs.SetText(fmt.Sprintf("%d", devs))
		kpiLast.SetText(lastTx)
	}
	refreshDash()

	dashLog := widget.NewMultiLineEntry()
	dashLog.Disable()
	loadLogs := func() {
		if b, err := os.ReadFile(logPath(root)); err == nil {
			lines := strings.Split(strings.ReplaceAll(string(b), "\r\n", "\n"), "\n")
			if len(lines) > 80 {
				lines = lines[len(lines)-80:]
			}
			dashLog.SetText(strings.Join(lines, "\n"))
		}
	}
	loadLogs()

	syncBtn := widget.NewButton("Sync All Sources (PG + ZKTeco)", func() {
		statusLbl.SetText("Syncing...")
		go func() {
			cfg := loadConfig(root)
			res := syncAllSources(cfg, db)
			appendAttendanceLog(root, fmt.Sprintf("Fyne Sync: pg_emps=%d pg_new=%d zk=%d/%d", res.PgEmps, res.PgNew, res.ZKOnline, res.ZKChecked))
			fyne.Do(func() {
				refreshDash()
				loadLogs()
				statusLbl.SetText(fmt.Sprintf("Synced (PG +%d, ZK %d/%d)", res.PgNew, res.ZKOnline, res.ZKChecked))
			})
		}()
	})
	syncBtn.Importance = widget.HighImportance

	dashTab := container.NewBorder(
		container.NewVBox(
			container.NewGridWithColumns(4,
				widget.NewCard("Employees", "", kpiEmps),
				widget.NewCard("Transactions", "", kpiTx),
				widget.NewCard("Devices", "", kpiDevs),
				widget.NewCard("Last Punch", "", kpiLast),
			),
			container.NewHBox(syncBtn, widget.NewButton("Refresh", func() { refreshDash(); loadLogs() })),
			widget.NewSeparator(),
			widget.NewLabelWithStyle("Recent Log", fyne.TextAlignLeading, fyne.TextStyle{Bold: true}),
		),
		nil, nil, nil, dashLog,
	)

	// Monthly tab
	monthEntry := widget.NewEntry()
	prev := time.Now().AddDate(0, -1, 0)
	monthEntry.SetText(prev.Format("2006-01"))
	monthView := widget.NewMultiLineEntry()
	monthView.Disable()
	loadMonth := func() {
		y, m, ok := parseYearMonth(monthEntry.Text)
		if !ok {
			statusLbl.SetText("Invalid YYYY-MM")
			return
		}
		rep := buildMonthlyReport(db, y, m)
		var sb strings.Builder
		sb.WriteString(fmt.Sprintf("%-8s %-28s %8s %8s %8s %8s %10s\n", "CODE", "EMPLOYEE", "PRESENT", "COMPLETE", "SINGLE", "ABSENT", "HOURS"))
		sb.WriteString(strings.Repeat("-", 86) + "\n")
		for _, e := range rep.Employees {
			sb.WriteString(fmt.Sprintf("%-8s %-28s %8d %8d %8d %8d %10s\n", e.EmpCode, e.Name, e.PresentDays, e.CompleteDays, e.SinglePunchDays, e.AbsentDays, e.TotalWorkStr()))
		}
		monthView.SetText(sb.String())
	}
	loadMonth()
	expMonthBtn := widget.NewButton("Export All-Staff PDF", func() {
		y, m, ok := parseYearMonth(monthEntry.Text)
		if !ok {
			statusLbl.SetText("Invalid YYYY-MM")
			return
		}
		cfg := loadConfig(root)
		rep := buildMonthlyReport(db, y, m)
		out, err := exportMonthlyAllStaffPDF(cfg, root, rep, "")
		if err != nil {
			statusLbl.SetText("PDF Error: " + err.Error())
		} else {
			statusLbl.SetText(fmt.Sprintf("Exported %d pages", out))
		}
	})
	expMonthBtn.Importance = widget.HighImportance
	expXlsxBtn := widget.NewButton("Export Excel (.xlsx)", func() {
		y, m, ok := parseYearMonth(monthEntry.Text)
		if !ok {
			statusLbl.SetText("Invalid YYYY-MM")
			return
		}
		cfg := loadConfig(root)
		rep := buildMonthlyReport(db, y, m)
		p, err := exportMonthlyAllStaffXLSX(cfg, root, rep, "")
		if err != nil {
			statusLbl.SetText("XLSX Error: " + err.Error())
		} else {
			statusLbl.SetText("Saved " + p)
		}
	})
	monthTab := container.NewBorder(
		container.NewHBox(widget.NewLabel("Month (YYYY-MM):"), monthEntry, widget.NewButton("Load", loadMonth), expMonthBtn, expXlsxBtn),
		nil, nil, nil, monthView,
	)

	// Daily tab
	dateEntry := widget.NewEntry()
	dateEntry.SetText(time.Now().Format("2006-01-02"))
	dailyView := widget.NewMultiLineEntry()
	dailyView.Disable()
	loadDaily := func() {
		d, err := time.ParseInLocation("2006-01-02", strings.TrimSpace(dateEntry.Text), time.Local)
		if err != nil {
			statusLbl.SetText("Invalid YYYY-MM-DD")
			return
		}
		rows := loadDailyRows(db, d)
		var sb strings.Builder
		sb.WriteString(fmt.Sprintf("%-8s %-30s %-8s %-8s %-8s %-10s\n", "CODE", "EMPLOYEE", "IN", "OUT", "PUNCHES", "STATUS"))
		sb.WriteString(strings.Repeat("-", 80) + "\n")
		for _, r := range rows {
			sb.WriteString(fmt.Sprintf("%-8s %-30s %-8s %-8s %-8d %-10s\n", r.EmpCode, r.Name, r.TimeIn, r.TimeOut, r.PunchCount, r.Status))
		}
		dailyView.SetText(sb.String())
	}
	loadDaily()
	expDailyBtn := widget.NewButton("Export Daily PDF", func() {
		d, err := time.ParseInLocation("2006-01-02", strings.TrimSpace(dateEntry.Text), time.Local)
		if err != nil {
			statusLbl.SetText("Invalid YYYY-MM-DD")
			return
		}
		cfg := loadConfig(root)
		p, err := exportDailyA4PDF(cfg, root, d, loadDailyRows(db, d))
		if err != nil {
			statusLbl.SetText("PDF Error: " + err.Error())
		} else {
			statusLbl.SetText("Saved " + p)
		}
	})
	expDailyBtn.Importance = widget.HighImportance
	dailyTab := container.NewBorder(
		container.NewHBox(widget.NewLabel("Date (YYYY-MM-DD):"), dateEntry, widget.NewButton("Load", loadDaily), expDailyBtn),
		nil, nil, nil, dailyView,
	)

	// Settings / WhatsApp tab
	cfg := loadConfig(root)
	phonesEntry := widget.NewEntry()
	phonesEntry.SetText(strings.Join(cfg.WhatsappPhones, ", "))
	dailyTimeEntry := widget.NewEntry()
	dailyTimeEntry.SetText(cfg.DailyScheduleTime)
	monthlyTimeEntry := widget.NewEntry()
	monthlyTimeEntry.SetText(cfg.MonthlyScheduleTime)
	pgHostEntry := widget.NewEntry()
	pgHostEntry.SetText(cfg.PgHost)
	saveCfgBtn := widget.NewButton("Save Settings", func() {
		c := loadConfig(root)
		var ph []string
		for _, p := range strings.Split(phonesEntry.Text, ",") {
			if t := strings.TrimSpace(p); t != "" {
				ph = append(ph, t)
			}
		}
		c.WhatsappPhones = ph
		c.DailyScheduleTime = strings.TrimSpace(dailyTimeEntry.Text)
		c.MonthlyScheduleTime = strings.TrimSpace(monthlyTimeEntry.Text)
		c.PgHost = strings.TrimSpace(pgHostEntry.Text)
		if err := saveConfig(root, c); err != nil {
			statusLbl.SetText("Save error: " + err.Error())
		} else {
			statusLbl.SetText("Settings saved")
		}
	})
	saveCfgBtn.Importance = widget.HighImportance
	schedInfo := widget.NewLabel("")
	st := getSchedulerStatus()
	schedInfo.SetText(fmt.Sprintf("Daily Task: %v | Monthly Task: %v", st["daily_task"], st["monthly_task"]))
	settingsTab := container.NewVBox(
		widget.NewForm(
			widget.NewFormItem("WhatsApp Numbers", phonesEntry),
			widget.NewFormItem("Daily Schedule", dailyTimeEntry),
			widget.NewFormItem("Monthly Schedule (1st)", monthlyTimeEntry),
			widget.NewFormItem("PostgreSQL Host", pgHostEntry),
		),
		saveCfgBtn,
		widget.NewSeparator(),
		schedInfo,
	)

	tabs := container.NewAppTabs(
		container.NewTabItem("Dashboard", dashTab),
		container.NewTabItem("Monthly Report", monthTab),
		container.NewTabItem("Daily Report", dailyTab),
		container.NewTabItem("WhatsApp & Settings", settingsTab),
	)
	tabs.SetTabLocation(container.TabLocationTop)

	w.SetContent(container.NewBorder(header, nil, nil, nil, tabs))
	w.ShowAndRun()
}
