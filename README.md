# Attendance Register Pro

Standalone **Flet** desktop application that connects directly to the local **easyTimePro / BioTime** PostgreSQL database and **ZKTeco** attendance terminal (`TCP:4370`), auto-calculates monthly **TIME IN / TIME OUT** registers, provides a full-width live A4 preview, and exports 1-page-per-employee A4 PDFs and CSVs.

## Quickstart

Double-click the launcher:

```text
scripts\Run_Attendance_Flet.bat
```

Or run directly:

```bash
python AttendanceFlet.pyw
```

## Project Structure

```text
Attendance/
├── AttendancePortable.pyw          # Portable zero-setup app (auto-installs deps, scans LAN, SQLite, PDF/CSV)
├── AttendanceFlet.pyw              # BioTime PostgreSQL all-inclusive Flet app
├── requirements.txt                # Python dependencies (flet, psycopg, reportlab)
├── README.md                       # Project documentation
├── export/                         # Generated A4 PDF & CSV reports
└── scripts/
    ├── Run_Attendance_Portable.bat # Portable launcher (use on any PC)
    └── Run_Attendance_Flet.bat     # BioTime DB launcher
```

## Features

- **Direct BioTime DB Auto-Calculation**: Reads `personnel_employee` and `iclock_transaction` directly using settings from `C:\easytime\attsite.ini` (no manual `.xls` exports needed).
- **Direct ZKTeco Device Sync**: Pulls any missing punches straight from the terminal over `TCP:4370` with duplicate prevention.
- **Full-Width Responsive Preview**:
  - **A4 Register Preview** (`DATE`, `WEEKDAY`, `TIME IN`, `TIME OUT`) with day filters (`All Days`, `Present`, `Missing Punch`, `Absent`) and Prev/Next employee navigation.
  - **Monthly Summary (All)** across all staff with click-to-preview.
  - **Raw Device Punches** audit table per employee.
- **PDF & CSV Export**: Export all employees (1 A4 portrait page per employee), a single employee PDF, or Employee-Sections CSV.
