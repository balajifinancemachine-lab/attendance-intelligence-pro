# Attendance Intelligence Pro

A modern, offline desktop application for processing EasyTimePro monthly attendance reports (CSV, HTML-compatible .xls, and .xlsx/.xlsm workbooks).

## Quickstart

Double-click the all-inclusive windowed script:
\\	ext
AttendanceIntelligencePro.pyw
\*(No console window opens. On Windows, \.pyw\ launches seamlessly with \pythonw.exe\.)*

Or launch from terminal:
\\ash
python AttendanceIntelligencePro.pyw
\
## Directory Structure

\Attendance/
├── AttendanceIntelligencePro.pyw   # Single all-inclusive desktop application
├── requirements.txt                # Optional dependencies (reportlab)
├── README.md                       # Project overview & documentation
│
├── import/                         # Source attendance reports (.xls, .csv, .xlsx)
│   ├── MonthlyAttendanceSummary_2026_10.xls
│   ├── MonthlyAttendanceSummary_2026_11_Run1.xls
│   └── MonthlyAttendanceSummary_2026_11_Run2.xls
│
├── export/                         # Generated outputs (.csv, .pdf)
│   ├── MonthlyAttendanceSummary_2026_10_Attendance_A4_Pages.pdf
│   ├── MonthlyAttendanceSummary_2026_10_Attendance_Employee_Sections.csv
│   ├── MonthlyAttendanceSummary_2026_11_Attendance_A4_Pages.pdf
│   └── MonthlyAttendanceSummary_2026_11_Attendance_Employee_Sections.csv
│
├── docs/                           # Technical notes & version specifications
│   └── Attendance_Intelligence_v4_4_Notes.txt
│
└── scripts/                        # Automation & command-line launchers
    └── Run_Attendance_Intelligence_v4_4.bat
\
## Features

- **Automated Punch Extraction**: Extracts employee identities (Emp Code, Employee Name), calendar dates, source weekdays, Clock In, and Clock Out timestamps.
- **Multiple Export Layouts**:
  - **Employee Sections** (Default): Separated by blank rows with repeated headers per employee.
  - **Chronological Register**: Ordered day-first across all employees.
  - **Compact Monthly Matrix**: One column per day with IN -> OUT punch times.
- **A4 PDF Generation**: Generates 1 A4 portrait page per employee with highlighted missing punches.
- **Self-Healing Dependencies**: If ReportLab is not installed, the application offers automatic 1-click installation directly from the GUI.
- **100% Offline & Private**: Zero cloud telemetry; runs completely local.
