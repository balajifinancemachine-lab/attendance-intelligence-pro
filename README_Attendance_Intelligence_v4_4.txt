ATTENDANCE INTELLIGENCE PRO v4.4
================================

WHAT THIS VERSION DOES
----------------------
- Imports EasyTimePro CSV reports.
- Imports EasyTimePro HTML-compatible .xls reports.
- Imports standard .xlsx and .xlsm workbooks (first worksheet).
- Extracts employee code, employee name, source weekdays, Clock In and Clock Out.
- Does NOT export Working Hrs, Work Hrs, OT Hrs, Late Hrs, Early Leave Hrs,
  or any other duration/attendance-summary fields.
- Uses DD-MM-YY date formatting in both CSV and PDF.
- Produces one attendance CSV and one A4 portrait PDF per source report.
- The PDF is exactly one employee per page.
- CSV employee sections have a blank separator row and repeat the header
  before each employee section.
- Keeps the modern light desktop interface, file/folder import, analysis,
  live preview, employee search, progress status, output-folder selection,
  and separate Analyze / Export actions.

IMPORT FORMATS
--------------
.csv  : Standard EasyTimePro CSV.
.xls  : EasyTimePro's Excel-compatible HTML .xls export.
.xlsx : Standard Excel workbook (first worksheet).
.xlsm : Macro-enabled Excel workbook (first worksheet; macros are not executed).

A legacy binary Excel 97-2003 .xls file is not the same as EasyTimePro's
HTML-compatible .xls export. Open a binary .xls in Excel and Save As .xlsx.

DATE HANDLING
-------------
- Dates are always exported as DD-MM-YY (example: 01-11-26).
- If the source contains an explicit report date range, it is detected and used.
- If the CSV has no report month, enter YYYY-MM in REPORT MONTH (CSV FALLBACK),
  for example 2026-11.
- The month field also accepts MM-YYYY or a month name and year such as November 2026.
- The source weekday is checked against the selected month. A mismatch blocks export
  so that the app does not silently assign incorrect calendar dates.
- No date or year is guessed from the Windows file timestamp.

OUTPUTS
-------
For every successfully analyzed source report:
1. One *_Attendance_Employee_Sections.csv
2. One *_Attendance_A4_Employee_Pages.pdf

CSV columns:
Date, Weekday, Emp Code, Employee, Time In, Time Out

The CSV has one row per employee per day, one blank row between employees, and a
repeated header before each following employee.

The PDF uses A4 portrait paper, one page per employee, and the columns Date,
Weekday, Time In and Time Out. Missing punches are shown as a dash and highlighted.

There are no duration columns or monthly work-hour totals in the CSV, preview, or PDF.

INSTALL / RUN
-------------
1. Extract the ZIP to a normal folder.
2. Double-click Run_Attendance_Intelligence_v4_4.bat.
3. Add CSV / Excel reports, or scan a folder.
4. Click ANALYZE & PREVIEW.
5. For a CSV with no date range, enter its report month in YYYY-MM format.
6. Review the preview and click EXPORT CSV + A4 PDF.

REQUIREMENTS
------------
- Windows 10 / 11
- Python 3.9+ with Tkinter
- ReportLab for PDF generation (the launcher installs it if it is missing)
- No pandas, Excel COM automation, or openpyxl dependency is required by the app.

SAFETY
------
- Original source files are never modified.
- Export filenames are made unique; existing output files are not overwritten.
- Excel macros are never executed.
