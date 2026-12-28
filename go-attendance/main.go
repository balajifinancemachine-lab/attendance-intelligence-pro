package main

import (
	"flag"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
)

func openAppWindow(url string) {
	for _, c := range []string{
		`C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe`,
		`C:\Program Files\Microsoft\Edge\Application\msedge.exe`,
		`C:\Program Files\Google\Chrome\Application\chrome.exe`,
		`C:\Program Files (x86)\Google\Chrome\Application\chrome.exe`,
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

func parseYearMonth(raw string) (int, int, bool) {
	parts := strings.Split(strings.TrimSpace(raw), "-")
	if len(parts) != 2 {
		return 0, 0, false
	}
	y, e1 := strconv.Atoi(parts[0])
	m, e2 := strconv.Atoi(parts[1])
	if e1 != nil || e2 != nil || y < 2000 || y > 2100 || m < 1 || m > 12 {
		return 0, 0, false
	}
	return y, m, true
}

func main() {
	root := discoverBaseDir()
	dailyReport := flag.Bool("daily-report", false, "Generate daily attendance report PDF & send via wa-bridge")
	monthlyReport := flag.Bool("monthly-report", false, "Generate monthly all-staff PDF & send via wa-bridge")
	dateStr := flag.String("date", "", "Target date YYYY-MM-DD for --daily-report")
	monthStr := flag.String("month", "", "Target month YYYY-MM for --monthly-report")
	phonesFlag := flag.String("phones", "", "Comma-separated WhatsApp phone numbers")
	noSend := flag.Bool("no-send", false, "Generate report file without sending via WhatsApp")
	portFlag := flag.Int("port", 18190, "Localhost HTTP port")
	noBrowser := flag.Bool("no-browser", false, "Start server without opening container window")
	flag.Parse()

	db, err := openDB(root)
	if err != nil {
		fmt.Fprintf(os.Stderr, "DB error: %v\n", err)
		os.Exit(1)
	}
	defer db.Close()

	cfg := loadConfig(root)

	if *dailyReport {
		_ = syncAllSources(cfg, db)
		target := time.Now()
		if strings.TrimSpace(*dateStr) != "" {
			t, err := time.ParseInLocation("2006-01-02", strings.TrimSpace(*dateStr), time.Local)
			if err != nil {
				fmt.Fprintf(os.Stderr, "Invalid --date: %v\n", err)
				os.Exit(1)
			}
			target = t
		}
		rows := loadDailyRows(db, target)
		pdfPath, err := exportDailyA4PDF(cfg, root, target, rows)
		if err != nil {
			fmt.Fprintf(os.Stderr, "Daily PDF error: %v\n", err)
			os.Exit(1)
		}
		fmt.Println("PDF:", pdfPath)
		appendAttendanceLog(root, "Generated daily PDF "+filepath.Base(pdfPath))
		if !*noSend {
			phones := cfg.WhatsappPhones
			if strings.TrimSpace(*phonesFlag) != "" {
				phones = nil
				for _, p := range strings.Split(*phonesFlag, ",") {
					if t := strings.TrimSpace(p); t != "" {
						phones = append(phones, t)
					}
				}
			}
			caption := strings.ReplaceAll(cfg.WhatsappCaptionTemplate, "{date}", target.Format("02-01-2006"))
			failed := 0
			for i, ph := range phones {
				if err := sendViaWaBridge(ph, caption, []string{pdfPath}); err != nil {
					failed++
					appendAttendanceLog(root, fmt.Sprintf("Failed sending daily PDF to %s: %v", ph, err))
				} else {
					appendAttendanceLog(root, fmt.Sprintf("Sent daily PDF to %s", ph))
				}
				if i+1 < len(phones) {
					time.Sleep(2500 * time.Millisecond)
				}
			}
			if failed > 0 {
				os.Exit(1)
			}
		}
		return
	}

	if *monthlyReport {
		_ = syncAllSources(cfg, db)
		now := time.Now()
		prev := time.Date(now.Year(), now.Month(), 1, 0, 0, 0, 0, time.Local).AddDate(0, -1, 0)
		y, m := prev.Year(), int(prev.Month())
		if strings.TrimSpace(*monthStr) != "" {
			var ok bool
			y, m, ok = parseYearMonth(*monthStr)
			if !ok {
				fmt.Fprintf(os.Stderr, "Invalid --month (expected YYYY-MM)\n")
				os.Exit(1)
			}
		}
		rep := buildMonthlyReport(db, y, m)
		outPath := filepath.Join(cfg.ExportPath(root), fmt.Sprintf("AllStaff_Attendance_%s.pdf", rep.MonthKey))
		pages, err := exportMonthlyAllStaffPDF(cfg, root, rep, outPath)
		if err != nil {
			fmt.Fprintf(os.Stderr, "Monthly PDF error: %v\n", err)
			os.Exit(1)
		}
		fmt.Printf("PDF: %s (%d pages)\n", outPath, pages)
		appendAttendanceLog(root, fmt.Sprintf("Generated monthly all-staff PDF %s (%d pages)", filepath.Base(outPath), pages))
		if !*noSend {
			phones := cfg.WhatsappPhones
			if strings.TrimSpace(*phonesFlag) != "" {
				phones = nil
				for _, p := range strings.Split(*phonesFlag, ",") {
					if t := strings.TrimSpace(p); t != "" {
						phones = append(phones, t)
					}
				}
			}
			caption := strings.ReplaceAll(cfg.MonthlyWhatsappCaptionTemplate, "{month}", rep.MonthKey)
			failed := 0
			for i, ph := range phones {
				if err := sendViaWaBridge(ph, caption, []string{outPath}); err != nil {
					failed++
					appendAttendanceLog(root, fmt.Sprintf("Failed sending monthly PDF to %s: %v", ph, err))
				} else {
					appendAttendanceLog(root, fmt.Sprintf("Sent monthly PDF to %s", ph))
				}
				if i+1 < len(phones) {
					time.Sleep(2500 * time.Millisecond)
				}
			}
			if failed > 0 {
				os.Exit(1)
			}
		}
		return
	}

	ln, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", *portFlag))
	if err != nil {
		ln, err = net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			os.Exit(1)
		}
	}
	port := ln.Addr().(*net.TCPAddr).Port
	url := fmt.Sprintf("http://127.0.0.1:%d", port)
	if !*noBrowser {
		go func() { time.Sleep(250 * time.Millisecond); openAppWindow(url) }()
	}
	_ = http.Serve(ln, buildMux(root, db))
}
