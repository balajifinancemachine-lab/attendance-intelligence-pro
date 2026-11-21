# Attendance Intelligence Pro

A high-performance offline desktop application built with Python Tkinter and ReportLab to process monthly attendance reports from EasyTimePro (CSV, HTML-compatible .xls, and .xlsx/.xlsm workbooks).

## Features

- **Automated Extraction**: Extracts employee identities (Emp Code, Employee Name), calendar dates, source weekdays, Clock In, and Clock Out timestamps.
- **Multiple Export Layouts**:
  - **Employee Sections** (Default): Separated by blank rows with repeated headers per employee.
  - **Chronological Register**: Ordered day-first across all employees.
  - **Compact Monthly Matrix**: One column per day with IN -> OUT punch times.
- **A4 PDF Generation**: Generates 1 A4 portrait page per employee with highlighted missing punches.
- **100% Offline & Private**: Zero cloud dependencies or telemetry; runs completely local.

## Requirements

- Windows 10/11
- Python 3.9+ with Tkinter
- ReportLab (\pip install -r requirements.txt\)

## Quickstart

Run via the Windows batch launcher:
\\at
Run_Attendance_Intelligence_v4_4.bat
\Or run directly with Python:
\\ash
python attendance_intelligence_pro_v4_4.py
\