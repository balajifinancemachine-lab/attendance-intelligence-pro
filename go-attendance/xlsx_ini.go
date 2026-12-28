package main

import (
	"fmt"
	"path/filepath"
	"strconv"

	"github.com/xuri/excelize/v2"
	"gopkg.in/ini.v1"
)

func seedPGFromINI(cfg *AppConfig) {
	if cfg == nil || cfg.AttsiteIniPath == "" {
		return
	}
	iniFile, err := ini.Load(cfg.AttsiteIniPath)
	if err != nil {
		return
	}
	sec := iniFile.Section("DATABASE")
	if v := sec.Key("HOST").String(); v != "" {
		cfg.PgHost = v
	}
	if v := sec.Key("PORT").String(); v != "" {
		if p, err := strconv.Atoi(v); err == nil && p > 0 {
			cfg.PgPort = p
		}
	}
	if v := sec.Key("NAME").String(); v != "" {
		cfg.PgDbname = v
	}
	if v := sec.Key("USER").String(); v != "" {
		cfg.PgUser = v
	}
	if v := sec.Key("PASSWORD").String(); v != "" {
		cfg.PgPassword = v
	}
}

func exportMonthlyAllStaffXLSX(cfg AppConfig, root string, rep MonthlyReport, outPath string) (string, error) {
	if outPath == "" {
		outPath = filepath.Join(cfg.ExportPath(root), fmt.Sprintf("AllStaff_Attendance_%s.xlsx", rep.MonthKey))
	}
	f := excelize.NewFile()
	defer func() { _ = f.Close() }()

	sheet := "Summary"
	f.SetSheetName("Sheet1", sheet)
	headers := []string{"Emp Code", "Employee Name", "Present", "Complete", "Single Punch", "Absent", "Total Hours"}
	for i, h := range headers {
		cell, _ := excelize.CoordinatesToCellName(i+1, 1)
		_ = f.SetCellValue(sheet, cell, h)
	}
	for rIdx, emp := range rep.Employees {
		row := rIdx + 2
		vals := []any{emp.EmpCode, emp.Name, emp.PresentDays, emp.CompleteDays, emp.SinglePunchDays, emp.AbsentDays, emp.TotalWorkStr()}
		for cIdx, v := range vals {
			cell, _ := excelize.CoordinatesToCellName(cIdx+1, row)
			_ = f.SetCellValue(sheet, cell, v)
		}
	}
	if err := f.SaveAs(outPath); err != nil {
		return "", err
	}
	return outPath, nil
}
