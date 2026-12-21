# Attendance Register Pro

Native **Rust** (`eframe` / `egui`) desktop & CLI application that unifies **ZKTeco** LAN terminal sync (`TCP:4370`), **easyTimePro / BioTime** PostgreSQL integration, local **SQLite (WAL)** storage, live A4 register previews, PDF/CSV/JPG exports, **Daily WhatsApp Desktop** reporting, and a full **Settings & Config** tab.

## Quickstart

Build the release binary:

```bash
cargo build --release
```

Double-click the launcher (auto-builds if `target\release\attendance_register.exe` is missing):

```text
scripts\Run_Attendance_Register.bat
```

Or run directly:

```bash
target\release\attendance_register.exe
```

Run daily WhatsApp report in CLI mode (used by the 11:55 PM Windows Scheduled Task):

```bash
target\release\attendance_register.exe --daily-report
target\release\attendance_register.exe --daily-report --date 2026-12-18 --no-send
```

## Project Structure

```text
Attendance/
├── Cargo.toml                              # Rust package manifest & dependencies
├── Cargo.lock                              # Locked dependency versions
├── src/
│   ├── main.rs                             # Entrypoint, CLI parser & rotating file logger
│   ├── models.rs                           # Core data models (DayRecord, EmployeeReport, etc.)
│   ├── config.rs                           # JSON config & attsite.ini PostgreSQL seeding
│   ├── db.rs                               # Local SQLite (WAL) storage & report builder
│   ├── pg.rs                               # BioTime / easyTimePro PostgreSQL client
│   ├── zk.rs                               # ZKTeco TCP:4370 protocol & LAN scanner
│   ├── export.rs                           # A4 PDF, UTF-8 BOM CSV & Daily A4 JPG renderer
│   ├── whatsapp.rs                         # Win32 WhatsApp Desktop automation
│   └── ui.rs                               # eframe / egui desktop workspace (5 tabs)
├── attendance_config.json                  # User settings (auto-created on first save)
├── attendance.db                           # Local SQLite (WAL) attendance cache
├── README.md                               # Project documentation
├── export/                                 # Generated A4 PDF, JPG & CSV reports
└── scripts/
    ├── Run_Attendance_Register.bat         # Main desktop app launcher
    ├── Run_Daily_WhatsApp_Report.bat       # CLI daily WhatsApp report launcher
    └── Setup_Daily_1155PM_Task.bat         # Registers Windows Task Scheduler job (11:55 PM)
```

## Features

- **Unified Multi-Tab Rust (`egui`) Workspace**:
  - **A4 Register Preview**: Live per-employee `DATE`, `WEEKDAY`, `TIME IN`, `TIME OUT` register with day filters (`All Days`, `Present`, `Missing Punch`, `Absent`) and work-hour totals.
  - **Monthly Summary (All)**: All staff overview with click-to-preview.
  - **Raw Device Punches**: Audit table of raw timestamps per employee.
  - **Daily WhatsApp Sender**: Date picker, recipient phones, `Sync Sources`, `Generate A4 JPG`, `Send via WhatsApp`, live JPG preview, and activity log.
  - **Settings & Config**: Customize app/register titles, data source mode (`Auto`, `BioTime PostgreSQL`, `Portable SQLite`), PostgreSQL credentials + connection test, ZKTeco port/commkey/manual IP, auto-sync interval, WhatsApp recipients/caption/JPG DPI, and Windows Task Scheduler setup.
- **PDF, JPG & CSV Export**: 1-page-per-employee A4 PDF, single employee PDF, bulk multi-month combined PDF, Daily A4 JPG, and Employee-Sections UTF-8 BOM CSV.
