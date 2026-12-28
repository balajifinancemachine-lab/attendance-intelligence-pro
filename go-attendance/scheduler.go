package main

import (
	"os/exec"
	"strings"
	"syscall"
)

func queryTaskExists(taskName string) (bool, string) {
	cmd := exec.Command("schtasks", "/Query", "/TN", taskName, "/FO", "LIST")
	cmd.SysProcAttr = &syscall.SysProcAttr{CreationFlags: 0x08000000}
	out, err := cmd.Output()
	if err != nil {
		return false, "NOT_FOUND"
	}
	status := "READY"
	for _, line := range strings.Split(strings.ReplaceAll(string(out), "\r\n", "\n"), "\n") {
		t := strings.TrimSpace(line)
		if strings.HasPrefix(t, "Status:") {
			status = strings.TrimSpace(strings.TrimPrefix(t, "Status:"))
		}
	}
	return true, status
}

func getSchedulerStatus() map[string]any {
	dailyOK, dailySt := queryTaskExists("AttendanceDailyWhatsApp1155PM")
	monthlyOK, monthlySt := queryTaskExists("AttendanceMonthlyWhatsApp1st6AM")
	return map[string]any{
		"daily_task": map[string]any{
			"name":   "AttendanceDailyWhatsApp1155PM",
			"exists": dailyOK,
			"status": dailySt,
		},
		"monthly_task": map[string]any{
			"name":   "AttendanceMonthlyWhatsApp1st6AM",
			"exists": monthlyOK,
			"status": monthlySt,
		},
	}
}
