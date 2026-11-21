"""\
ATTENDANCE INTELLIGENCE PRO
--------------------------
A modern, offline desktop application for extracting employee-wise
Attendance dates and Clock In / Clock Out from EasyTimePro CSV and Excel exports.

Exports one employee-section CSV and one A4 portrait PDF per source report.
The PDF contains exactly one employee table per page.

Python 3.9+ | Tkinter + ReportLab | Windows-friendly
"""

from __future__ import annotations

import csv
import os
import re
import sys
import queue
import threading
import calendar
import math
import zipfile
import posixpath
import xml.etree.ElementTree as ET
from html.parser import HTMLParser
from pathlib import Path
from datetime import date, datetime
from collections import defaultdict
import tkinter as tk
from tkinter import ttk, filedialog, messagebox

try:
    from reportlab.lib import colors
    from reportlab.lib.pagesizes import A4
    from reportlab.pdfgen import canvas as pdf_canvas
    REPORTLAB_AVAILABLE = True
    REPORTLAB_IMPORT_ERROR = ""
except ImportError as exc:
    REPORTLAB_AVAILABLE = False
    REPORTLAB_IMPORT_ERROR = str(exc)


def ensure_reportlab() -> bool:
    """Dynamically load or reload ReportLab if installed after app startup."""
    global REPORTLAB_AVAILABLE, REPORTLAB_IMPORT_ERROR, colors, A4, pdf_canvas
    if REPORTLAB_AVAILABLE:
        return True
    try:
        from reportlab.lib import colors as _colors
        from reportlab.lib.pagesizes import A4 as _A4
        from reportlab.pdfgen import canvas as _pdf_canvas
        colors, A4, pdf_canvas = _colors, _A4, _pdf_canvas
        REPORTLAB_AVAILABLE = True
        REPORTLAB_IMPORT_ERROR = ""
        return True
    except ImportError as exc:
        REPORTLAB_AVAILABLE = False
        REPORTLAB_IMPORT_ERROR = str(exc)
        return False


APP_NAME = "Attendance Intelligence Pro"
APP_VERSION = "4.4"

# Light, high-contrast palette
BG = "#F3F6FC"          # application canvas
SURFACE = "#F8FAFD"     # inset surfaces
CARD = "#FFFFFF"        # panels and cards
CARD_ALT = "#EDF2F8"    # table headers / input backgrounds
BORDER = "#DCE4EF"      # subtle outlines
TEXT = "#17243A"        # primary text
MUTED = "#64748B"       # secondary text
ACCENT = "#2563EB"      # primary blue
ACCENT_HOVER = "#1D4ED8"
GREEN = "#059669"       # export / success
AMBER = "#D97706"       # warnings
RED = "#DC2626"         # destructive actions
WHITE = "#FFFFFF"
PURPLE = "#7C3AED"
TEAL = "#0F766E"
PALE_BLUE = "#EAF2FF"
PALE_GREEN = "#E8F8F1"
PALE_RED = "#FEF0F0"

FORMAT_EMPLOYEE = "Employee sections (blank line + repeated header)"
FORMAT_CHRONOLOGICAL = "Chronological register (day first)"
FORMAT_MATRIX = "Compact monthly matrix (one column per day)"
EXPORT_FORMATS = (FORMAT_EMPLOYEE, FORMAT_CHRONOLOGICAL, FORMAT_MATRIX)
DEFAULT_EXPORT_FORMAT = FORMAT_EMPLOYEE

EMP_CODE_HEADERS = {
    "empcode", "employeecode", "employeeid", "empid", "staffcode", "staffid", "code"
}
EMP_NAME_HEADERS = {
    "name", "empname", "employeename", "staffname", "employee"
}

IN_LABELS = {
    "clockin", "timein", "intime", "checkin", "punchin", "firstin", "firstclockin", "in"
}
OUT_LABELS = {
    "clockout", "timeout", "outtime", "checkout", "punchout", "lastout", "lastclockout", "out"
}

WEEKDAY_MAP = {
    "su": "Sun", "sun": "Sun", "sunday": "Sun",
    "mo": "Mon", "mon": "Mon", "monday": "Mon",
    "tu": "Tue", "tue": "Tue", "tues": "Tue", "tuesday": "Tue",
    "we": "Wed", "wed": "Wed", "wednesday": "Wed",
    "th": "Thu", "thu": "Thu", "thur": "Thu", "thurs": "Thu", "thursday": "Thu",
    "fr": "Fri", "fri": "Fri", "friday": "Fri",
    "sa": "Sat", "sat": "Sat", "saturday": "Sat",
}

MONTHLY_SUMMARY_FIELDS = (
    ("Present", ("present",)),
    ("Absent", ("absent",)),
    ("Half Day", ("hd", "halfday")),
    ("Weekly Off", ("wo", "weeklyoff", "weekoff")),
    ("Holiday", ("hl", "holiday")),
    ("Paid Leave", ("paidlv", "paidleave")),
    ("Unpaid Leave", ("unpaidlv", "unpaidleave")),
    ("Paid Days", ("paiddays",)),
    ("Late Hours", ("latehrs", "latehours")),
    ("Early Leave Hours", ("earlhrs", "earlyleavehrs", "earlyhrs")),
    ("Work Hours", ("workhrs", "workinghrs", "workhours")),
    ("Overtime", ("ovtime", "ot", "overtime", "othrs")),
    ("Leave Balance", ("leavebal", "leavebalance")),
)


def _rounded_points(x0, y0, x1, y1, radius, steps=7):
    """Generate coordinate polygon points for a rectangle with rounded corners."""
    points = []
    corners = [
        (x1 - radius, y0 + radius, -90, 0),
        (x1 - radius, y1 - radius, 0, 90),
        (x0 + radius, y1 - radius, 90, 180),
        (x0 + radius, y0 + radius, 180, 270),
    ]
    for cx, cy, start, end in corners:
        for i in range(steps + 1):
            angle = math.radians(start + (end - start) * i / steps)
            points.extend((cx + radius * math.cos(angle), cy + radius * math.sin(angle)))
    return points


def norm(value: object) -> str:
    """Normalize labels without depending on spacing or punctuation."""
    return re.sub(r"[^a-z0-9]", "", str(value or "").strip().lower())


def clean(value: object) -> str:
    return str(value or "").strip().replace("\ufeff", "")


def is_day(value: object) -> bool:
    s = clean(value)
    if not re.fullmatch(r"\d{1,2}", s):
        return False
    n = int(s)
    return 1 <= n <= 31


def read_csv_smart(path: Path):
    """Read a normal CSV with encoding and delimiter detection."""
    encodings = ("utf-8-sig", "utf-8", "cp1252", "latin1")
    last_error = None
    for encoding in encodings:
        try:
            with path.open("r", encoding=encoding, newline="") as f:
                sample = f.read(32768)
                f.seek(0)
                try:
                    dialect = csv.Sniffer().sniff(sample, delimiters=",;\t|")
                except csv.Error:
                    dialect = csv.excel
                rows = [[clean(c) for c in row] for row in csv.reader(f, dialect)]
            while rows and not any(rows[-1]):
                rows.pop()
            return rows, {"format": "CSV", "encoding": encoding, "delimiter": dialect.delimiter}
        except (UnicodeError, csv.Error, OSError) as exc:
            last_error = exc
    raise ValueError(f"Could not read this CSV file: {last_error}")


class _EasyTimeHTMLParser(HTMLParser):
    """Read EasyTimePro's Excel-compatible HTML .xls export without dependencies."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.rows = []
        self.text_parts = []
        self._row = None
        self._cell_parts = None

    def handle_starttag(self, tag, attrs):
        tag = tag.lower()
        if tag == "tr":
            if self._row is None:
                self._row = []
        elif tag in ("td", "th") and self._row is not None:
            self._cell_parts = []

    def handle_data(self, data):
        if data:
            self.text_parts.append(data)
            if self._cell_parts is not None:
                self._cell_parts.append(data)

    def handle_endtag(self, tag):
        tag = tag.lower()
        if tag in ("td", "th") and self._row is not None and self._cell_parts is not None:
            value = re.sub(r"\s+", " ", "".join(self._cell_parts)).strip()
            self._row.append(value)
            self._cell_parts = None
        elif tag == "tr" and self._row is not None:
            if self._cell_parts is not None:
                value = re.sub(r"\s+", " ", "".join(self._cell_parts)).strip()
                self._row.append(value)
                self._cell_parts = None
            self.rows.append(self._row)
            self._row = None


def _parse_month_value(value: str):
    """Parse a user-entered month in common unambiguous formats."""
    value = re.sub(r"\s+", " ", clean(value))
    if not value:
        return None
    if value.casefold().startswith("sept "):
        value = "Sep " + value[5:]
    if value.casefold().startswith("sept-"):
        value = "Sep-" + value[5:]
    formats = (
        "%Y-%m", "%Y/%m", "%Y%m", "%m-%Y", "%m/%Y",
        "%b %Y", "%B %Y", "%b-%Y", "%B-%Y",
    )
    for fmt in formats:
        try:
            parsed = datetime.strptime(value, fmt)
            return parsed.year, parsed.month
        except ValueError:
            pass
    return None


def _parse_month_from_filename(filename: str):
    """Use only explicit month-year patterns in a filename; never guess from file dates."""
    stem = Path(filename).stem
    patterns = (
        r"(?<!\d)(20\d{2})[-_. ](0?[1-9]|1[0-2])(?!\d)",
        r"(?<!\d)(0?[1-9]|1[0-2])[-_. ](20\d{2})(?!\d)",
    )
    for pattern in patterns:
        match = re.search(pattern, stem)
        if match:
            a, b = map(int, match.groups())
            year, month = (a, b) if a >= 1900 else (b, a)
            if 1 <= month <= 12:
                return f"{year:04d}-{month:02d}"
    month_names = {
        name.casefold(): idx for idx in range(1, 13)
        for name in (calendar.month_name[idx], calendar.month_abbr[idx])
    }
    match = re.search(r"(?i)(January|February|March|April|May|June|July|August|September|October|November|December|Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[ _.-]+(20\d{2})", stem)
    if match:
        return f"{int(match.group(2)):04d}-{month_names[match.group(1).casefold()]:02d}"
    return ""


def _parse_month_from_text(text: str):
    """Find an explicit month/year in report-heading text, excluding generated timestamps."""
    text = re.sub(r"(?i)generated\s+on\s*:[^\n]*", " ", text or "")
    text = re.sub(r"\s+", " ", text)
    month_map = {
        name.casefold(): idx for idx in range(1, 13)
        for name in (calendar.month_name[idx], calendar.month_abbr[idx])
    }
    month_map["sept"] = 9
    match = re.search(
        r"(?i)\b(January|February|March|April|May|June|July|August|September|October|November|December|Jan|Feb|Mar|Apr|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec)[ ,._-]+(20\d{2})\b",
        text,
    )
    if match:
        return f"{int(match.group(2)):04d}-{month_map[match.group(1).casefold()]:02d}"
    match = re.search(r"(?<!\d)(20\d{2})[-/](0?[1-9]|1[0-2])(?!\d)", text)
    if match:
        return f"{int(match.group(1)):04d}-{int(match.group(2)):02d}"
    return ""


def _parse_date_token(value: str):
    value = clean(value).replace(",", "")
    formats = (
        "%B-%d-%Y", "%B %d %Y", "%B %d, %Y", "%b-%d-%Y", "%b %d %Y", "%b %d, %Y",
        "%d/%m/%Y", "%d-%m-%Y", "%d %m %Y", "%m/%d/%Y", "%m-%d-%Y", "%Y-%m-%d",
    )
    for fmt in formats:
        try:
            return datetime.strptime(value, fmt).date()
        except ValueError:
            pass
    return None


def _parse_report_period(text: str):
    """Return (YYYY-MM, dd-mm-yy range) from an explicit date range."""
    text = re.sub(r"\s+", " ", text or "")
    patterns = (
        r"([A-Za-z]+[- ]\d{1,2}(?:,)?[- ]\d{4})\s+(?:to|through|until)\s+([A-Za-z]+[- ]\d{1,2}(?:,)?[- ]\d{4})",
        r"(\d{1,2}[-/ ]\d{1,2}[-/ ]\d{4})\s+(?:to|through|until)\s+(\d{1,2}[-/ ]\d{1,2}[-/ ]\d{4})",
        r"(\d{4}-\d{1,2}-\d{1,2})\s+(?:to|through|until)\s+(\d{4}-\d{1,2}-\d{1,2})",
    )
    for pattern in patterns:
        match = re.search(pattern, text, flags=re.IGNORECASE)
        if not match:
            continue
        start_date = _parse_date_token(match.group(1))
        end_date = _parse_date_token(match.group(2))
        if start_date and end_date and end_date >= start_date:
            month = start_date.strftime("%Y-%m") if (start_date.year, start_date.month) == (end_date.year, end_date.month) else ""
            return month, f"{start_date:%d-%m-%y} to {end_date:%d-%m-%y}"
    return "", ""


def _period_text_for_month(year: int, month: int) -> str:
    last_day = calendar.monthrange(year, month)[1]
    return f"01-{month:02d}-{year % 100:02d} to {last_day:02d}-{month:02d}-{year % 100:02d}"


def _read_html_excel(path: Path):
    raw = path.read_bytes()
    decoded = None
    for encoding in ("utf-8-sig", "utf-8", "cp1252", "latin1"):
        try:
            decoded = raw.decode(encoding)
            used_encoding = encoding
            break
        except UnicodeDecodeError:
            continue
    if decoded is None:
        raise ValueError("The Excel-compatible .xls file could not be decoded.")

    parser = _EasyTimeHTMLParser()
    parser.feed(decoded)
    parser.close()
    rows = parser.rows
    while rows and not any(rows[-1]):
        rows.pop()
    if not rows:
        raise ValueError("No worksheet table was found in this .xls file.")

    period_month, period_text = _parse_report_period(" ".join(parser.text_parts))
    if not period_month:
        period_month = _parse_month_from_text(" ".join(parser.text_parts)) or _parse_month_from_filename(path.name)
        if period_month:
            y, m = map(int, period_month.split("-"))
            period_text = _period_text_for_month(y, m)
    return rows, {
        "format": "Excel HTML (.xls)",
        "encoding": used_encoding,
        "delimiter": "",
        "report_month": period_month,
        "report_period": period_text,
    }


def _xlsx_column_index(cell_ref: str) -> int:
    match = re.match(r"([A-Z]+)", cell_ref or "")
    if not match:
        return 0
    result = 0
    for char in match.group(1):
        result = result * 26 + ord(char) - 64
    return result - 1


def _excel_serial_to_time(value: str, format_code: str, elapsed_override: bool = False) -> str:
    """Convert Excel numeric time values to HH:MM text."""
    try:
        minutes = int(round(float(value) * 1440))
    except (TypeError, ValueError, OverflowError):
        return clean(value)
    elapsed = elapsed_override or "[h]" in (format_code or "").lower() or "[hh]" in (format_code or "").lower()
    if elapsed:
        hours, mins = divmod(max(0, minutes), 60)
    else:
        minutes %= 24 * 60
        hours, mins = divmod(minutes, 60)
    return f"{hours:02d}:{mins:02d}"


def _read_xlsx(path: Path):
    """Read the first worksheet of .xlsx/.xlsm with the Python standard library."""
    ns = {
        "m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
        "r": "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
        "rel": "http://schemas.openxmlformats.org/package/2006/relationships",
    }
    try:
        archive = zipfile.ZipFile(path, "r")
    except (zipfile.BadZipFile, OSError) as exc:
        raise ValueError("This file is not a valid .xlsx/.xlsm workbook. If it is a legacy .xls file, save it as .xlsx in Excel.") from exc

    with archive:
        names = set(archive.namelist())
        if "xl/workbook.xml" not in names:
            raise ValueError("The Excel workbook does not contain xl/workbook.xml.")
        workbook_root = ET.fromstring(archive.read("xl/workbook.xml"))
        sheet_node = workbook_root.find("m:sheets/m:sheet", ns)
        if sheet_node is None:
            raise ValueError("The Excel workbook has no worksheets.")
        rel_id = sheet_node.attrib.get("{" + ns["r"] + "}id")
        rels_root = ET.fromstring(archive.read("xl/_rels/workbook.xml.rels"))
        target = None
        for rel in rels_root.findall("rel:Relationship", ns):
            if rel.attrib.get("Id") == rel_id:
                target = rel.attrib.get("Target")
                break
        if not target:
            raise ValueError("Could not locate the first Excel worksheet.")
        sheet_path = target.lstrip("/") if target.startswith("/") else posixpath.normpath(posixpath.join("xl", target))
        if sheet_path not in names:
            raise ValueError(f"Worksheet file not found: {sheet_path}")

        shared_strings = []
        if "xl/sharedStrings.xml" in names:
            ss_root = ET.fromstring(archive.read("xl/sharedStrings.xml"))
            for si in ss_root.findall("m:si", ns):
                shared_strings.append("".join(t.text or "" for t in si.findall(".//m:t", ns)))

        style_formats = {}
        builtin_time_ids = {18, 19, 20, 21, 22, 45, 46, 47}
        if "xl/styles.xml" in names:
            styles_root = ET.fromstring(archive.read("xl/styles.xml"))
            custom_formats = {}
            numfmts = styles_root.find("m:numFmts", ns)
            if numfmts is not None:
                for fmt in numfmts.findall("m:numFmt", ns):
                    try:
                        custom_formats[int(fmt.attrib.get("numFmtId", "0"))] = fmt.attrib.get("formatCode", "")
                    except ValueError:
                        pass
            xfs = styles_root.find("m:cellXfs", ns)
            if xfs is not None:
                for style_id, xf in enumerate(xfs.findall("m:xf", ns)):
                    num_id = int(xf.attrib.get("numFmtId", "0"))
                    fmt_code = custom_formats.get(num_id, "")
                    fmt_lower = fmt_code.lower()
                    is_time = num_id in builtin_time_ids or bool(re.search(r"\[h+\]|h{1,2}[:.]m{1,2}", fmt_lower))
                    style_formats[style_id] = (fmt_code, is_time, num_id)

        sheet_root = ET.fromstring(archive.read(sheet_path))
        rows_by_number = {}
        max_row = 0
        max_col = 0
        for row_node in sheet_root.findall(".//m:sheetData/m:row", ns):
            try:
                row_number = int(row_node.attrib.get("r", str(max_row + 1)))
            except ValueError:
                row_number = max_row + 1
            row_values = {}
            for cell in row_node.findall("m:c", ns):
                ref = cell.attrib.get("r", "")
                col = _xlsx_column_index(ref)
                max_col = max(max_col, col + 1)
                cell_type = cell.attrib.get("t", "")
                value_node = cell.find("m:v", ns)
                value = value_node.text if value_node is not None and value_node.text is not None else ""
                if cell_type == "s" and value:
                    try:
                        value = shared_strings[int(value)]
                    except (ValueError, IndexError):
                        value = ""
                elif cell_type == "inlineStr":
                    value = "".join(t.text or "" for t in cell.findall(".//m:t", ns))
                elif cell_type == "b":
                    value = "TRUE" if value == "1" else "FALSE"
                elif cell_type in {"str", "e", "d"}:
                    value = clean(value)
                elif value:
                    try:
                        style_id = int(cell.attrib.get("s", "0"))
                    except ValueError:
                        style_id = 0
                    fmt_code, is_time, style_num_id = style_formats.get(style_id, ("", False, 0))
                    if is_time:
                        value = _excel_serial_to_time(
                            value,
                            fmt_code,
                            elapsed_override=(style_num_id == 46 or "[h]" in fmt_code.lower() or "[hh]" in fmt_code.lower()),
                        )
                    else:
                        number = float(value)
                        if number.is_integer():
                            value = str(int(number))
                row_values[col] = clean(value)
            rows_by_number[row_number] = row_values
            max_row = max(max_row, row_number)

        rows = []
        for row_num in range(1, max_row + 1):
            values = rows_by_number.get(row_num, {})
            rows.append([values.get(col, "") for col in range(max_col)])

    period_month, period_text = _parse_report_period(" ".join(cell for row in rows[:15] for cell in row))
    if not period_month:
        report_text = " ".join(cell for row in rows[:15] for cell in row)
        period_month = _parse_month_from_text(report_text) or _parse_month_from_filename(path.name)
        if period_month:
            y, m = map(int, period_month.split("-"))
            period_text = _period_text_for_month(y, m)
    return rows, {
        "format": "Excel workbook (.xlsx/.xlsm)",
        "encoding": "XML/UTF-8",
        "delimiter": "",
        "report_month": period_month,
        "report_period": period_text,
    }


def read_source_rows(path: Path):
    """Read CSV, EasyTimePro HTML .xls, or standard .xlsx/.xlsm exports."""
    suffix = path.suffix.lower()
    try:
        sample = path.read_bytes()[:512].lstrip().lower()
    except OSError as exc:
        raise ValueError(f"Cannot read source file: {exc}") from exc

    looks_like_html = sample.startswith((b"<html", b"<!doctype html", b"<?xml")) or b"<table" in sample
    if suffix in {".xlsx", ".xlsm"}:
        return _read_xlsx(path)
    if suffix == ".xls":
        if looks_like_html:
            return _read_html_excel(path)
        raise ValueError(
            "This .xls file is a binary Excel 97-2003 workbook. "
            "Open it in Excel and Save As .xlsx, or export the EasyTimePro HTML .xls format."
        )
    if suffix == ".csv":
        if looks_like_html:
            return _read_html_excel(path)
        rows, meta = read_csv_smart(path)
        period_month, period_text = _parse_report_period(" ".join(" ".join(row) for row in rows[:15]))
        if not period_month:
            report_text = " ".join(" ".join(row) for row in rows[:15])
            period_month = _parse_month_from_text(report_text) or _parse_month_from_filename(path.name)
            if period_month:
                y, m = map(int, period_month.split("-"))
                period_text = _period_text_for_month(y, m)
        meta.update({"report_month": period_month, "report_period": period_text})
        return rows, meta
    raise ValueError(f"Unsupported file type: {suffix or '(no extension)'}. Choose .csv, .xls, .xlsx or .xlsm.")


def employee_header_indexes(row):
    code_idx = name_idx = None
    for i, value in enumerate(row):
        key = norm(value)
        if key in EMP_CODE_HEADERS:
            code_idx = i
        if key in EMP_NAME_HEADERS:
            name_idx = i
    if code_idx is not None and name_idx is not None:
        return code_idx, name_idx
    return None


def discover_day_row(rows, start, end):
    """Find the row containing day numbers 1..31 near an employee section."""
    best = None
    best_score = -1
    best_index = None
    # EasyTimePro puts weekday/day rows immediately after employee summary.
    # Search a slightly wider band to tolerate added summary rows.
    for idx in range(start, min(end, start + 9)):
        row = rows[idx]
        found = {}
        for col, value in enumerate(row):
            if col > 0 and is_day(value):
                found[col] = int(clean(value))
        if len(found) < 2:
            continue
        values = list(found.values())
        if len(set(values)) != len(values):
            continue
        # Score heavily for longer consecutive day sequences beginning at 1.
        seq_score = 0
        for expected, actual in enumerate(values, start=1):
            if actual == expected:
                seq_score += 1
            else:
                break
        score = len(found) * 100 + seq_score
        if score > best_score:
            best, best_score, best_index = found, score, idx
    return best, best_index


def find_employee_data_row(rows, header_idx, end, code_idx, name_idx):
    """Find the employee data row below its Emp Code / Name header."""
    for idx in range(header_idx + 1, min(end, header_idx + 6)):
        row = rows[idx]
        if max(code_idx, name_idx) >= len(row):
            continue
        code = clean(row[code_idx])
        name = clean(row[name_idx])
        if not name:
            continue
        if norm(name) in WEEKDAY_MAP or norm(name) in EMP_NAME_HEADERS:
            continue
        if employee_header_indexes(row):
            continue
        # Name should be text-like. Code can be numeric or alphanumeric.
        if re.fullmatch(r"\d{1,2}", name):
            continue
        return idx, code, name
    return None


def identify_punch_row(row):
    if not row:
        return None
    label = norm(row[0])
    if label in IN_LABELS:
        return "in"
    if label in OUT_LABELS:
        return "out"
    return None


def canonical_weekday(value):
    return WEEKDAY_MAP.get(norm(value), "")


def clean_time(value: object) -> str:
    s = clean(value)
    m = re.fullmatch(r"(\d{1,2}:\d{2}):\d{2}", s)
    if m:
        return m.group(1)
    return s


def sort_employee_key(employee):
    code = clean(employee.get("code", ""))
    if code.isdigit():
        return (0, int(code), employee.get("name", "").casefold())
    return (1, code.casefold(), employee.get("name", "").casefold())


def _extract_monthly_summary(summary_header, summary_row):
    """Read employee-level totals from EasyTimePro's summary line."""
    header_indexes = {}
    for index, label in enumerate(summary_header):
        key = norm(label)
        if key:
            header_indexes[key] = index

    result = {}
    for display_name, aliases in MONTHLY_SUMMARY_FIELDS:
        value = ""
        for alias in aliases:
            idx = header_indexes.get(alias)
            if idx is not None and idx < len(summary_row):
                value = clean(summary_row[idx])
                break
        result[display_name] = value
    return result


def extract_report(path: Path):
    """Extract employee identity, source weekdays, Clock In and Clock Out only."""
    rows, source_meta = read_source_rows(path)
    headers = []
    for idx, row in enumerate(rows):
        found = employee_header_indexes(row)
        if found:
            headers.append((idx, found))
    if not headers:
        raise ValueError("No employee header found. Expected fields similar to 'Emp Code' and 'Name'.")

    employees = []
    warnings = []
    all_days = set()

    for section_no, (header_idx, (code_idx, name_idx)) in enumerate(headers):
        section_end = headers[section_no + 1][0] if section_no + 1 < len(headers) else len(rows)
        employee_row_info = find_employee_data_row(rows, header_idx, section_end, code_idx, name_idx)
        if not employee_row_info:
            warnings.append(f"Section near source row {header_idx + 1}: employee code/name row not found.")
            continue

        emp_row_idx, emp_code, emp_name = employee_row_info
        day_map, day_row_idx = discover_day_row(rows, emp_row_idx + 1, section_end)
        if not day_map:
            warnings.append(f"{emp_name}: could not identify the day-number row.")
            continue

        weekday_row = rows[day_row_idx - 1] if day_row_idx is not None and day_row_idx > 0 else []
        weekday_by_day = {}
        for col, day in day_map.items():
            if col < len(weekday_row):
                weekday_by_day[day] = canonical_weekday(weekday_row[col])

        source_rows = {"in": None, "out": None}
        source_scores = {"in": -1, "out": -1}
        for row_idx in range(emp_row_idx + 1, section_end):
            row = rows[row_idx]
            punch_type = identify_punch_row(row)
            if punch_type is None:
                continue
            score = sum(1 for col in day_map if col < len(row) and clean(row[col]))
            if score > source_scores[punch_type]:
                source_rows[punch_type] = row
                source_scores[punch_type] = score

        if source_rows["in"] is None and source_rows["out"] is None:
            warnings.append(f"{emp_name}: Clock In and Clock Out rows were not found.")
            continue

        attendance = {}
        for col, day in day_map.items():
            in_row = source_rows["in"]
            out_row = source_rows["out"]
            time_in = clean_time(in_row[col]) if in_row and col < len(in_row) else ""
            time_out = clean_time(out_row[col]) if out_row and col < len(out_row) else ""
            attendance[day] = {
                "day": day,
                "weekday": weekday_by_day.get(day, ""),
                "in": time_in,
                "out": time_out,
            }
            all_days.add(day)

        employees.append({
            "code": emp_code,
            "name": emp_name,
            "attendance": attendance,
        })

    if not employees:
        details = "\n".join(warnings[:8])
        raise ValueError("Employee sections were detected, but no usable attendance data was found.\n" + details)

    employees.sort(key=sort_employee_key)
    days = sorted(all_days)
    total_rows = sum(len(e["attendance"]) for e in employees)
    populated_in = sum(1 for e in employees for a in e["attendance"].values() if a.get("in"))
    populated_out = sum(1 for e in employees for a in e["attendance"].values() if a.get("out"))

    return {
        "source": str(path),
        "source_name": path.name,
        "employees": employees,
        "days": days,
        "encoding": source_meta.get("encoding", ""),
        "delimiter": source_meta.get("delimiter", ""),
        "source_format": source_meta.get("format", path.suffix.upper().lstrip(".")),
        "report_month": source_meta.get("report_month", ""),
        "report_period": source_meta.get("report_period", ""),
        "warnings": warnings,
        "employee_count": len(employees),
        "day_count": len(days),
        "record_count": total_rows,
        "in_count": populated_in,
        "out_count": populated_out,
    }


def _resolve_month_and_dates(data, month_text="", require_full_date=False):
    """Create true dates and display them in dd-mm-yy format.

    Report period embedded in the source takes priority. The manual YYYY-MM
    setting is a fallback for CSV exports that do not contain a report period.
    """
    detected_month = clean(data.get("report_month", ""))
    parsed_month = _parse_month_value(detected_month) if detected_month else None
    if parsed_month is None and month_text.strip():
        parsed_month = _parse_month_value(month_text.strip())
        if parsed_month is None:
            raise ValueError("Report month must be YYYY-MM, MM-YYYY, or a month name and year (for example 2026-11 or November 2026).")

    year_month = parsed_month
    if require_full_date and year_month is None:
        raise ValueError(
            "This source report does not include its month and year. Enter the report month in the MONTH FOR CSV REPORTS field (for example 2026-11). "
            "The app will then export every date as DD-MM-YY."
        )

    metadata = {}
    for day in data["days"]:
        source_weekday = ""
        for employee in data["employees"]:
            record = employee["attendance"].get(day, {})
            if record.get("weekday"):
                source_weekday = record["weekday"]
                break

        if year_month:
            year, month = year_month
            try:
                day_date = date(year, month, day)
            except ValueError:
                raise ValueError(f"Day {day:02d} does not exist in {year:04d}-{month:02d}. Check the selected report month.")
            weekday = day_date.strftime("%a")
            if source_weekday and norm(source_weekday) in WEEKDAY_MAP and norm(source_weekday) != norm(weekday):
                raise ValueError(
                    f"The month {year:04d}-{month:02d} does not match the source weekday for day {day:02d}: "
                    f"the source says {source_weekday}, but the calendar says {weekday}. Check the report month."
                )
            date_label = day_date.strftime("%d-%m-%y")
        else:
            weekday = source_weekday
            date_label = f"{day:02d}-??-??"
            day_date = None

        metadata[day] = {"date": date_label, "weekday": weekday, "date_obj": day_date}
    return metadata, year_month


def _combined_punch(record):
    """Compact IN/OUT representation for an optional matrix preview."""
    time_in = clean(record.get("in", ""))
    time_out = clean(record.get("out", ""))
    if not time_in and not time_out:
        return ""
    return f"{time_in or '—'} → {time_out or '—'}"


DAILY_HEADERS = ["Date", "Weekday", "Emp Code", "Employee", "Time In", "Time Out"]


def _attendance_output_row(day_label, weekday, employee, record):
    return [
        day_label,
        weekday,
        employee["code"],
        employee["name"],
        record.get("in", ""),
        record.get("out", ""),
    ]


def make_export_rows(data, month_text="", format_mode=DEFAULT_EXPORT_FORMAT):
    """Build the selected attendance-only CSV layout with DD-MM-YY dates."""
    metadata, _year_month = _resolve_month_and_dates(data, month_text, require_full_date=True)
    employees = data["employees"]
    days = sorted(data["days"])

    if format_mode == FORMAT_MATRIX:
        headers = ["Emp Code", "Employee"]
        for day in days:
            headers.append(metadata[day]["date"])
        output = []
        for employee in employees:
            row = [employee["code"], employee["name"]]
            for day in days:
                record = employee["attendance"].get(day, {})
                row.append(_combined_punch(record))
            output.append(row)
        return headers, output

    headers = list(DAILY_HEADERS)
    output = []

    if format_mode == FORMAT_CHRONOLOGICAL:
        records = []
        for employee in employees:
            for day in days:
                record = employee["attendance"].get(day, {})
                records.append((day, sort_employee_key(employee), employee, record))
        records.sort(key=lambda item: (item[0], item[1]))
        for day, _sort_key, employee, record in records:
            meta = metadata[day]
            output.append(_attendance_output_row(meta["date"], meta["weekday"], employee, record))
        return headers, output

    # Required format: employee sections, blank line, repeated header.
    for employee_index, employee in enumerate(employees):
        if employee_index > 0:
            output.append([])
            output.append(headers)
        for day in days:
            record = employee["attendance"].get(day, {})
            meta = metadata[day]
            output.append(_attendance_output_row(meta["date"], meta["weekday"], employee, record))
    return headers, output


def export_report(data, destination: Path, month_text="", format_mode=DEFAULT_EXPORT_FORMAT):
    headers, records = make_export_rows(data, month_text, format_mode)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("w", encoding="utf-8-sig", newline="") as f:
        writer = csv.writer(f)
        writer.writerow(headers)
        writer.writerows(records)
    if format_mode == FORMAT_MATRIX:
        return len(data["employees"])
    if format_mode == FORMAT_EMPLOYEE:
        return data["record_count"]
    return len(records)


def export_employee_pdf(data, destination: Path, month_text=""):
    """Create a printer-friendly A4 portrait PDF, exactly one page per employee."""
    if not REPORTLAB_AVAILABLE:
        raise RuntimeError("PDF support requires ReportLab. Run the supplied Windows launcher to install it.")

    metadata, year_month = _resolve_month_and_dates(data, month_text, require_full_date=True)
    destination.parent.mkdir(parents=True, exist_ok=True)
    page_width, page_height = A4
    pdf = pdf_canvas.Canvas(str(destination), pagesize=A4, pageCompression=1)
    pdf.setTitle(f"{APP_NAME} - Employee Attendance")
    pdf.setAuthor(APP_NAME)
    pdf.setSubject("A4 portrait attendance register; one employee per page")

    navy = colors.HexColor("#17365D")
    blue = colors.HexColor("#2563EB")
    stripe = colors.HexColor("#F7F9FC")
    border = colors.HexColor("#D8E1ED")
    text = colors.HexColor("#182538")
    muted = colors.HexColor("#64748B")
    amber_fill = colors.HexColor("#FFF8E8")

    employees = data["employees"]
    days = sorted(data["days"])
    left, right = 34, page_width - 34
    content_width = right - left
    valid_dates = [metadata[d]["date_obj"] for d in days if metadata[d].get("date_obj")]
    period_text = (
        f"Period: {min(valid_dates):%d-%m-%y} to {max(valid_dates):%d-%m-%y}"
        if valid_dates else "Period: not specified"
    )

    for page_index, employee in enumerate(employees, start=1):
        band_y = page_height - 78
        pdf.setFillColor(navy)
        pdf.roundRect(left, band_y, content_width, 44, 8, fill=1, stroke=0)
        pdf.setFillColor(colors.white)
        pdf.setFont("Helvetica-Bold", 14)
        pdf.drawString(left + 16, band_y + 25, "MONTHLY ATTENDANCE REGISTER")
        pdf.setFont("Helvetica", 8.5)
        pdf.drawString(left + 16, band_y + 11, period_text)

        name = clean(employee.get("name", "Employee")) or "Employee"
        pdf.setFillColor(text)
        pdf.setFont("Helvetica-Bold", 19)
        max_name_width = content_width - 180
        if pdf.stringWidth(name, "Helvetica-Bold", 19) > max_name_width:
            while name and pdf.stringWidth(name + "...", "Helvetica-Bold", 19) > max_name_width:
                name = name[:-1]
            name = (name.rstrip() + "...") if name else "..."
        pdf.drawString(left, page_height - 116, name)
        pdf.setFillColor(muted)
        pdf.setFont("Helvetica", 9)
        pdf.drawString(left, page_height - 135, f"Employee Code: {clean(employee.get('code', '')) or '-'}")
        pdf.drawRightString(right, page_height - 135, f"Employee {page_index} of {len(employees)}")

        table_top = page_height - 165
        header_h = 27
        footer_top = 66
        available_row_area = max(100, table_top - footer_top - header_h)
        row_h = min(18.0, available_row_area / max(len(days), 1))
        col_widths = [135, 100, 146, content_width - 381]
        x_positions = [left]
        for width in col_widths:
            x_positions.append(x_positions[-1] + width)
        headings = ["DATE", "WEEKDAY", "TIME IN", "TIME OUT"]

        pdf.setFillColor(blue)
        pdf.roundRect(left, table_top - header_h, content_width, header_h, 5, fill=1, stroke=0)
        pdf.setFillColor(colors.white)
        pdf.setFont("Helvetica-Bold", 8.5)
        for idx, title in enumerate(headings):
            x0, x1 = x_positions[idx], x_positions[idx + 1]
            pdf.drawCentredString((x0 + x1) / 2, table_top - 17, title)

        y = table_top - header_h
        for row_index, day in enumerate(days):
            record = employee["attendance"].get(day, {})
            meta = metadata[day]
            values = [
                clean(meta.get("date", "")),
                clean(meta.get("weekday", "")) or "-",
                clean(record.get("in", "")) or "-",
                clean(record.get("out", "")) or "-",
            ]
            y -= row_h
            missing = not clean(record.get("in", "")) or not clean(record.get("out", ""))
            if missing:
                pdf.setFillColor(amber_fill)
            else:
                pdf.setFillColor(colors.white if row_index % 2 == 0 else stripe)
            pdf.rect(left, y, content_width, row_h, fill=1, stroke=0)
            pdf.setStrokeColor(border)
            pdf.setLineWidth(0.35)
            pdf.line(left, y, right, y)
            pdf.setFillColor(text)
            pdf.setFont("Helvetica", 8.7)
            for idx, value in enumerate(values):
                x0, x1 = x_positions[idx], x_positions[idx + 1]
                pdf.drawCentredString((x0 + x1) / 2, y + max(4.2, (row_h - 8) / 2), value)

        table_bottom = y
        pdf.setStrokeColor(border)
        pdf.setLineWidth(0.55)
        pdf.rect(left, table_bottom, content_width, table_top - header_h - table_bottom, fill=0, stroke=1)
        for x in x_positions[1:-1]:
            pdf.line(x, table_bottom, x, table_top - header_h)

        pdf.setStrokeColor(border)
        pdf.line(left, 48, right, 48)
        pdf.setFillColor(muted)
        pdf.setFont("Helvetica", 7.2)
        pdf.drawString(left, 34, f"Source: {Path(data.get('source', '')).name[:78]}")
        pdf.drawRightString(right, 34, f"Page {page_index} of {len(employees)}")
        pdf.showPage()

    pdf.save()
    return len(employees)


def discover_report_files(folder: Path):
    results = []
    for root, dirs, files in os.walk(folder):
        dirs[:] = [d for d in dirs if d.lower() not in {".git", "__pycache__", "venv", ".venv", "node_modules"}]
        for filename in files:
            p = Path(root) / filename
            if p.suffix.lower() not in {".csv", ".xls", ".xlsx", ".xlsm"}:
                continue
            stem = p.stem.lower()
            generated_markers = (
                "_attendance_daily", "_employee_time_in_out",
                "_attendance_employee_sections", "_attendance_chronological",
                "_attendance_compact_matrix", "_attendance_matrix",
                "_employee_monthly_summary", "_duration_test",
                "_duration_summary_test", "_attendance_a4_employee_pages",
            )
            if any(marker in stem for marker in generated_markers):
                continue
            results.append(p)
    return sorted(results, key=lambda p: (p.parent.as_posix().casefold(), p.name.casefold()))


def unique_destination(folder: Path, filename: str, reserved: set):
    candidate = folder / filename
    counter = 2
    stem = Path(filename).stem
    suffix = Path(filename).suffix
    while str(candidate.resolve()).casefold() in reserved or candidate.exists():
        candidate = folder / f"{stem}_{counter}{suffix}"
        counter += 1
    reserved.add(str(candidate.resolve()).casefold())
    return candidate


class RoundedCard(tk.Frame):
    """Rounded white panel with an inset content frame (Tkinter only)."""

    def __init__(self, parent, radius=18, inset=9):
        parent_bg = parent.cget("bg")
        super().__init__(parent, bg=parent_bg, bd=0, highlightthickness=0)
        self.radius = radius
        self.inset = inset
        self.canvas = tk.Canvas(self, bg=parent_bg, highlightthickness=0, bd=0)
        self.canvas.place(x=0, y=0, relwidth=1, relheight=1)
        self.content = tk.Frame(self, bg=CARD, bd=0, highlightthickness=0)
        # Pack (rather than place) so the outer card automatically requests
        # enough height for its contents while retaining a rounded border.
        self.content.pack(fill="both", expand=True, padx=inset, pady=inset)
        self.bind("<Configure>", self._draw)

    def _draw(self, _event=None):
        self.canvas.delete("all")
        width = max(2, self.winfo_width())
        height = max(2, self.winfo_height())
        radius = min(self.radius, width // 3, height // 3)
        points = _rounded_points(1, 1, width - 1, height - 1, radius)
        self.canvas.create_polygon(points, fill=CARD, outline=BORDER, width=1, smooth=False)


class RoundedButton(tk.Canvas):
    """A dependency-free, rounded, colorful button built with Tk Canvas."""

    def __init__(self, parent, text, command, fill, hover, foreground=WHITE,
                 font=None, height=48, padx=20, state="normal"):
        self.label = text
        self.command = command
        self.fill = fill
        self.hover_fill = hover
        self.foreground = foreground
        self.button_font = font or ("Segoe UI", 10, "bold")
        self.button_height = height
        self.padx = padx
        self._state = state
        self._hover = False
        measure_font = tk.font.Font(font=self.button_font) if hasattr(tk, "font") else None
        if measure_font is None:
            import tkinter.font as tkfont
            measure_font = tkfont.Font(font=self.button_font)
        width = max(104, measure_font.measure(text) + padx * 2)
        super().__init__(
            parent, width=width, height=height, bg=parent.cget("bg"),
            highlightthickness=0, bd=0, relief="flat", cursor="hand2"
        )
        self.bind("<Configure>", lambda _event: self._draw())
        self.bind("<Enter>", self._on_enter)
        self.bind("<Leave>", self._on_leave)
        self.bind("<Button-1>", self._on_click)
        self._draw()

    _rounded_points = staticmethod(_rounded_points)

    def _draw(self):
        self.delete("all")
        width = max(self.winfo_width(), int(float(self.cget("width"))))
        height = max(self.winfo_height(), self.button_height)
        disabled = self._state == "disabled"
        fill = "#CBD5E1" if disabled else (self.hover_fill if self._hover else self.fill)
        fg = "#64748B" if disabled else self.foreground
        radius = min(15, (height - 4) // 2)
        points = _rounded_points(2, 2, width - 2, height - 2, radius)
        self.create_polygon(points, fill=fill, outline=fill, smooth=False)
        self.create_text(
            width / 2, height / 2, text=self.label,
            fill=fg, font=self.button_font
        )
        self.configure(cursor="arrow" if disabled else "hand2")

    def _on_enter(self, _event=None):
        if self._state != "disabled":
            self._hover = True
            self._draw()

    def _on_leave(self, _event=None):
        self._hover = False
        self._draw()

    def _on_click(self, _event=None):
        if self._state != "disabled" and callable(self.command):
            self.command()

    def configure(self, cnf=None, **kwargs):
        state = kwargs.pop("state", None)
        result = super().configure(cnf, **kwargs)
        if state is not None:
            self._state = state
            self._draw()
        return result

    config = configure


class AttendanceApp:
    def __init__(self, root: tk.Tk):
        self.root = root
        self.root.title(f"{APP_NAME}  ·  v{APP_VERSION}")
        self.root.geometry("1460x900")
        self.root.minsize(1180, 780)
        try:
            self.root.state("zoomed")
        except tk.TclError:
            pass
        self.root.configure(bg=BG)

        self.files = []
        app_dir = Path(__file__).resolve().parent
        default_export_dir = app_dir / "export"
        self.output_dir = default_export_dir if default_export_dir.exists() else None
        self.output_path_var = tk.StringVar(
            value=str(self.output_dir) if self.output_dir else "Each source file's folder"
        )
        self.month_var = tk.StringVar(value="")
        self.month_var.trace_add("write", lambda *_: self._render_preview())
        self.format_var = tk.StringVar(value=DEFAULT_EXPORT_FORMAT)
        self.search_var = tk.StringVar(value="")
        self.preview_file_var = tk.StringVar(value="")
        self.preview_data = {}
        self.errors = {}
        self.busy = False
        self.events = queue.Queue()

        self._setup_fonts()
        self._setup_styles()
        self._build_ui()
        self.root.after(100, self._poll_events)
        self._log("Ready. Add EasyTimePro CSV or Excel reports, confirm the report month, preview, then export one attendance-only CSV plus one A4 portrait PDF per source.", "info")

    def _setup_fonts(self):
        try:
            self.root.option_add("*Font", ("Segoe UI", 10))
            self.root.option_add("*TCombobox*Listbox.Font", ("Segoe UI", 10))
        except tk.TclError:
            pass

    def _setup_styles(self):
        style = ttk.Style(self.root)
        style.theme_use("clam")
        style.configure("TFrame", background=BG)
        style.configure("Card.TFrame", background=CARD)
        style.configure("Surface.TFrame", background=SURFACE)
        style.configure("TLabel", background=BG, foreground=TEXT, font=("Segoe UI", 10))
        style.configure("Muted.TLabel", background=BG, foreground=MUTED, font=("Segoe UI", 9))
        style.configure("CardTitle.TLabel", background=CARD, foreground=TEXT, font=("Segoe UI", 12, "bold"))
        style.configure("Small.TLabel", background=CARD, foreground=MUTED, font=("Segoe UI", 9))
        style.configure("Metric.TLabel", background=CARD, foreground=TEXT, font=("Segoe UI", 25, "bold"))
        style.configure("TEntry", fieldbackground="#FFFFFF", background="#FFFFFF", foreground=TEXT,
                        insertcolor=TEXT, bordercolor=BORDER, lightcolor=BORDER, darkcolor=BORDER,
                        padding=(11, 9), font=("Segoe UI", 10))
        style.map("TEntry", fieldbackground=[("focus", "#FFFFFF")])
        style.configure("TCombobox", fieldbackground="#FFFFFF", background="#FFFFFF", foreground=TEXT,
                        arrowcolor=ACCENT, bordercolor=BORDER, lightcolor=BORDER, darkcolor=BORDER,
                        padding=(10, 8), font=("Segoe UI", 10))
        style.map("TCombobox", fieldbackground=[("readonly", "#FFFFFF"), ("focus", "#FFFFFF")],
                  foreground=[("readonly", TEXT)])
        style.configure("Treeview", background="#FFFFFF", fieldbackground="#FFFFFF", foreground=TEXT,
                        rowheight=37, borderwidth=0, font=("Segoe UI", 10))
        style.configure("Treeview.Heading", background=CARD_ALT, foreground="#334155", relief="flat",
                        padding=(7, 12), font=("Segoe UI", 9, "bold"))
        style.map("Treeview", background=[("selected", "#DBEAFE")], foreground=[("selected", "#1D4ED8")])
        style.configure("Horizontal.TProgressbar", troughcolor="#E2E8F0", background=ACCENT,
                        bordercolor="#E2E8F0", lightcolor=ACCENT, darkcolor=ACCENT, thickness=12)
        style.configure("Vertical.TScrollbar", background="#D8E1ED", troughcolor="#F8FAFC",
                        bordercolor="#F8FAFC", arrowcolor="#64748B")
        style.configure("Horizontal.TScrollbar", background="#D8E1ED", troughcolor="#F8FAFC",
                        bordercolor="#F8FAFC", arrowcolor="#64748B")

    def _panel(self, parent, padding=16):
        panel = RoundedCard(parent, radius=18, inset=9)
        panel._content_padding = padding
        return panel

    def _button(self, parent, text, command, style="Secondary.TButton", **kwargs):
        state = kwargs.pop("state", "normal")
        if "Add CSV" in text or "ANALYZE" in text:
            fill, hover, fg = ACCENT, ACCENT_HOVER, WHITE
        elif "Scan Folder" in text:
            fill, hover, fg = PURPLE, "#6D28D9", WHITE
        elif "EXPORT" in text:
            fill, hover, fg = GREEN, "#047857", WHITE
        elif "Remove" in text:
            fill, hover, fg = RED, "#B91C1C", WHITE
        elif "Choose Folder" in text:
            fill, hover, fg = "#EA580C", "#C2410C", WHITE
        elif "Clear" in text:
            fill, hover, fg = "#E8EEF6", "#D8E2EF", "#334155"
        else:
            fill, hover, fg = "#E8EEF6", "#D8E2EF", "#334155"
        return RoundedButton(parent, text, command, fill, hover, fg, state=state)

    def _build_ui(self):
        self.root.grid_columnconfigure(0, weight=1)
        self.root.grid_rowconfigure(1, weight=1)

        # Header
        header = tk.Frame(self.root, bg=BG, padx=28, pady=20)
        header.grid(row=0, column=0, sticky="ew")
        header.grid_columnconfigure(1, weight=1)
        mark = tk.Frame(header, bg=ACCENT, width=52, height=52)
        mark.grid(row=0, column=0, rowspan=2, sticky="w")
        mark.grid_propagate(False)
        tk.Label(mark, text="AI", bg=ACCENT, fg=WHITE, font=("Segoe UI", 17, "bold")).place(relx=.5, rely=.5, anchor="center")
        tk.Label(header, text=APP_NAME, bg=BG, fg=TEXT, font=("Segoe UI", 22, "bold")).grid(row=0, column=1, sticky="sw", padx=(13, 0))
        tk.Label(header, text="EASYTIME PRO  /  MONTHLY PUNCH DATA  /  CSV + EXCEL IMPORT", bg=BG, fg=MUTED, font=("Segoe UI", 9)).grid(row=1, column=1, sticky="nw", padx=(14, 0), pady=(2, 0))
        tk.Label(header, text=f"VERSION {APP_VERSION}", bg=BG, fg=MUTED, font=("Segoe UI", 9, "bold")).grid(row=0, column=2, rowspan=2, sticky="e", padx=8)

        body = tk.Frame(self.root, bg=BG, padx=26, pady=0)
        body.grid(row=1, column=0, sticky="nsew")
        body.grid_columnconfigure(0, weight=1)
        body.grid_rowconfigure(1, weight=1)

        # Metric cards
        metrics = tk.Frame(body, bg=BG)
        metrics.grid(row=0, column=0, sticky="ew", pady=(0, 16))
        for c in range(4):
            metrics.grid_columnconfigure(c, weight=1, uniform="metric")
        self.metric_vars = {}
        for c, (key, title, value) in enumerate([
            ("files", "SOURCE FILES", "0"),
            ("employees", "EMPLOYEES FOUND", "—"),
            ("days", "DAYS IN REPORT", "—"),
            ("punches", "PUNCHES FOUND", "—"),
        ]):
            card_panel = self._panel(metrics)
            card_panel.grid(row=0, column=c, sticky="nsew", padx=(0 if c == 0 else 8, 0))
            card = card_panel.content
            tk.Label(card, text=title, bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).pack(anchor="w", padx=17, pady=(14, 3))
            var = tk.StringVar(value=value)
            self.metric_vars[key] = var
            metric_colors = {"files": ACCENT, "employees": GREEN, "days": PURPLE, "punches": "#EA580C"}
            tk.Label(card, textvariable=var, bg=CARD, fg=metric_colors[key], font=("Segoe UI", 25, "bold")).pack(anchor="w", padx=17, pady=(0, 14))

        # Source files + preview split
        workspace = tk.Frame(body, bg=BG)
        workspace.grid(row=1, column=0, sticky="nsew", pady=(0, 12))
        workspace.grid_columnconfigure(0, minsize=340, weight=0)
        workspace.grid_columnconfigure(1, weight=1)
        workspace.grid_rowconfigure(0, weight=1)

        left_panel = self._panel(workspace)
        left_panel.grid(row=0, column=0, sticky="nsew", padx=(0, 14))
        left = left_panel.content
        self._section_title(left, "01", "SOURCE REPORTS", "Select individual files or scan a folder")
        file_buttons = tk.Frame(left, bg=CARD)
        file_buttons.pack(fill="x", padx=16, pady=(12, 10))
        self._button(file_buttons, "+ Add CSV / EXCEL", self._add_files, "Secondary.TButton").pack(side="left", padx=(0, 6))
        self._button(file_buttons, "Scan Folder", self._add_folder, "Secondary.TButton").pack(side="left")
        self.files_tree = ttk.Treeview(left, columns=("file", "state"), show="headings", selectmode="extended", height=13)
        self.files_tree.heading("file", text="FILE")
        self.files_tree.heading("state", text="STATUS")
        self.files_tree.column("file", width=220, minwidth=130, anchor="w")
        self.files_tree.column("state", width=80, minwidth=65, anchor="center")
        self.files_tree.pack(fill="both", expand=True, padx=15, pady=(0, 10))
        file_actions = tk.Frame(left, bg=CARD)
        file_actions.pack(fill="x", padx=15, pady=(0, 14))
        self._button(file_actions, "Remove Selected", self._remove_selected, "Danger.TButton").pack(side="left")
        self._button(file_actions, "Clear All", self._clear_files, "Secondary.TButton").pack(side="right")

        right_panel = self._panel(workspace)
        right_panel.grid(row=0, column=1, sticky="nsew")
        right = right_panel.content
        self._section_title(right, "02", "ATTENDANCE PREVIEW", "Attendance date, employee identity, Time In and Time Out")

        filterbar = tk.Frame(right, bg=CARD)
        filterbar.pack(fill="x", padx=16, pady=(13, 11))
        tk.Label(filterbar, text="REPORT", bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).pack(side="left", padx=(0, 7))
        self.preview_combo = ttk.Combobox(filterbar, textvariable=self.preview_file_var, state="readonly", width=28)
        self.preview_combo.pack(side="left", padx=(0, 10))
        self.preview_combo.bind("<<ComboboxSelected>>", self._change_preview_file)
        tk.Label(filterbar, text="LAYOUT", bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).pack(side="left", padx=(0, 7))
        self.format_combo = ttk.Combobox(filterbar, textvariable=self.format_var, values=list(EXPORT_FORMATS), state="readonly", width=32)
        self.format_combo.pack(side="left", padx=(0, 10))
        self.format_combo.bind("<<ComboboxSelected>>", self._change_preview_format)
        tk.Label(filterbar, text="FILTER", bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).pack(side="left", padx=(0, 7))
        self.search_entry = ttk.Entry(filterbar, textvariable=self.search_var, width=16)
        self.search_entry.pack(side="left", fill="x", expand=True)
        self.search_var.trace_add("write", lambda *_: self._render_preview())

        table_wrap = tk.Frame(right, bg=CARD)
        table_wrap.pack(fill="both", expand=True, padx=15, pady=(0, 10))
        self.preview_tree = ttk.Treeview(
            table_wrap,
            columns=("day", "weekday", "code", "employee", "timein", "timeout"),
            show="headings",
            height=15,
        )
        coldefs = [
            ("day", "DATE", 100, "center"),
            ("weekday", "WEEKDAY", 90, "center"),
            ("code", "EMP CODE", 88, "center"),
            ("employee", "EMPLOYEE", 170, "w"),
            ("timein", "TIME IN", 100, "center"),
            ("timeout", "TIME OUT", 100, "center"),
        ]
        for col, heading, width, anchor in coldefs:
            self.preview_tree.heading(col, text=heading)
            self.preview_tree.column(col, width=width, minwidth=55, anchor=anchor, stretch=(col == "employee"))
        self.preview_tree.tag_configure("missing", foreground="#B45309", background="#FFFBEB")
        self.preview_tree.tag_configure("stripe", background="#F8FAFC", foreground=TEXT)
        ybar = ttk.Scrollbar(table_wrap, orient="vertical", command=self.preview_tree.yview)
        xbar = ttk.Scrollbar(table_wrap, orient="horizontal", command=self.preview_tree.xview)
        self.preview_tree.configure(yscrollcommand=ybar.set, xscrollcommand=xbar.set)
        self.preview_tree.grid(row=0, column=0, sticky="nsew")
        ybar.grid(row=0, column=1, sticky="ns")
        xbar.grid(row=1, column=0, sticky="ew")
        table_wrap.grid_columnconfigure(0, weight=1)
        table_wrap.grid_rowconfigure(0, weight=1)
        self.preview_note = tk.Label(right, text="Select reports, then click ANALYZE & PREVIEW.", bg=CARD, fg=MUTED, font=("Segoe UI", 9), anchor="w")
        self.preview_note.pack(fill="x", padx=14, pady=(0, 10))

        # Settings strip
        settings_panel = self._panel(body)
        settings_panel.grid(row=2, column=0, sticky="ew", pady=(0, 6))
        settings = settings_panel.content
        settings.grid_columnconfigure(3, weight=1)
        tk.Label(settings, text="03  /  EXPORT SETTINGS", bg=CARD, fg=TEXT, font=("Segoe UI", 9, "bold")).grid(row=0, column=0, sticky="w", padx=13, pady=(8, 4))
        tk.Label(settings, text="REPORT MONTH (CSV FALLBACK)", bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).grid(row=1, column=0, sticky="w", padx=(13, 5), pady=(0, 6))
        self.month_entry = ttk.Entry(settings, textvariable=self.month_var, width=13)
        self.month_entry.grid(row=1, column=1, sticky="w", pady=(0, 6))
        tk.Label(settings, text="Auto-detected in Excel reports; enter YYYY-MM only when a CSV has no period. Dates export as DD-MM-YY.", bg=CARD, fg=MUTED, font=("Segoe UI", 8)).grid(row=1, column=2, sticky="w", padx=10, pady=(0, 6))
        tk.Label(settings, text="OUTPUT FOLDER", bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).grid(row=2, column=0, sticky="w", padx=(13, 5), pady=(0, 6))
        tk.Label(settings, textvariable=self.output_path_var, bg=CARD, fg=GREEN, font=("Segoe UI", 9), anchor="w").grid(row=2, column=1, columnspan=2, sticky="ew", padx=(0, 8), pady=(0, 6))
        self._button(settings, "Choose Folder", self._choose_output, "Secondary.TButton").grid(row=2, column=3, sticky="e", padx=13, pady=(0, 6))
        tk.Label(settings, text="OUTPUTS", bg=CARD, fg=MUTED, font=("Segoe UI", 9, "bold")).grid(row=3, column=0, sticky="w", padx=(13, 5), pady=(0, 10))
        tk.Label(
            settings,
            text="1 attendance-only CSV (blank row + repeated employee header) + 1 A4 portrait PDF (one employee per page). Date format DD-MM-YY. No duration columns.",
            bg=CARD, fg=GREEN, font=("Segoe UI", 9, "bold"), anchor="w", justify="left", wraplength=930
        ).grid(row=3, column=1, columnspan=3, sticky="ew", padx=(0, 13), pady=(0, 10))

        # Log + action bar
        bottom = tk.Frame(body, bg=BG)
        bottom.grid(row=3, column=0, sticky="ew")
        bottom.grid_columnconfigure(0, weight=1)
        logcard_panel = self._panel(bottom)
        logcard_panel.grid(row=0, column=0, sticky="ew", pady=(0, 10))
        logcard = logcard_panel.content
        tk.Label(logcard, text="ACTIVITY LOG", bg=CARD, fg=TEXT, font=("Segoe UI", 9, "bold")).pack(anchor="w", padx=12, pady=(8, 4))
        self.log_text = tk.Text(logcard, height=3, bg="#F8FAFC", fg="#334155", insertbackground=WHITE, relief="flat", bd=0, wrap="word", font=("Consolas", 9), state="disabled")
        self.log_text.pack(fill="x", padx=10, pady=(0, 9))
        self.log_text.tag_configure("success", foreground="#047857")
        self.log_text.tag_configure("warning", foreground="#B45309")
        self.log_text.tag_configure("error", foreground="#B91C1C")
        self.log_text.tag_configure("info", foreground="#334155")

        actionbar = tk.Frame(bottom, bg=BG)
        actionbar.grid(row=1, column=0, sticky="ew")
        actionbar.grid_columnconfigure(0, weight=1)
        self.progress_text = tk.StringVar(value="Ready")
        tk.Label(actionbar, textvariable=self.progress_text, bg=BG, fg=MUTED, font=("Segoe UI", 10)).grid(row=0, column=0, sticky="w")
        self.progress = ttk.Progressbar(actionbar, mode="determinate", maximum=100, length=260)
        self.progress.grid(row=0, column=1, sticky="e", padx=(0, 12))
        self.analyze_button = self._button(actionbar, "ANALYZE & PREVIEW", self._start_analyze, "Accent.TButton")
        self.analyze_button.grid(row=0, column=2, padx=(0, 8))
        self.export_button = self._button(actionbar, "EXPORT CSV + A4 PDF", self._start_export, "Secondary.TButton", state="disabled")
        self.export_button.grid(row=0, column=3)

    def _section_title(self, parent, number, title, subtitle):
        line = tk.Frame(parent, bg=CARD)
        line.pack(fill="x", padx=13, pady=(13, 0))
        tk.Label(line, text=number, bg=PALE_BLUE, fg=ACCENT, font=("Segoe UI", 9, "bold"), padx=9, pady=6).pack(side="left")
        titlebox = tk.Frame(line, bg=CARD)
        titlebox.pack(side="left", padx=9)
        tk.Label(titlebox, text=title, bg=CARD, fg=TEXT, font=("Segoe UI", 12, "bold")).pack(anchor="w")
        tk.Label(titlebox, text=subtitle, bg=CARD, fg=MUTED, font=("Segoe UI", 9)).pack(anchor="w", pady=(2, 0))

    def _log(self, text, level="info"):
        self.log_text.configure(state="normal")
        self.log_text.insert("end", text.rstrip() + "\n", level)
        self.log_text.see("end")
        self.log_text.configure(state="disabled")

    def _refresh_file_list(self):
        for item in self.files_tree.get_children():
            self.files_tree.delete(item)
        for p in self.files:
            status = "PREVIEWED" if str(p) in self.preview_data else ("ERROR" if str(p) in self.errors else "READY")
            self.files_tree.insert("", "end", iid=str(p), values=(p.name, status))
        self.metric_vars["files"].set(str(len(self.files)))
        self._refresh_preview_combo()

    def _refresh_preview_combo(self):
        names = [p.name for p in self.files if str(p) in self.preview_data]
        self.preview_combo["values"] = names
        if names:
            if self.preview_file_var.get() not in names:
                self.preview_file_var.set(names[0])
        else:
            self.preview_file_var.set("")

    def _add_files(self):
        paths = filedialog.askopenfilenames(
            title="Select EasyTimePro monthly CSV / Excel reports",
            filetypes=[("Attendance reports", "*.csv *.xls *.xlsx *.xlsm"), ("CSV files", "*.csv"), ("Excel files", "*.xls *.xlsx *.xlsm"), ("All files", "*.*")],
        )
        self._add_paths([Path(x) for x in paths])

    def _add_folder(self):
        folder = filedialog.askdirectory(title="Select folder containing monthly attendance CSV / Excel reports")
        if not folder:
            return
        found = discover_report_files(Path(folder))
        self._add_paths(found)
        self._log(f"Folder scan complete: {len(found)} supported report file(s) found in {folder}.", "success" if found else "warning")

    def _add_paths(self, paths):
        known = {str(p.resolve()).casefold() for p in self.files}
        added = 0
        for p in paths:
            try:
                if p.suffix.lower() not in {".csv", ".xls", ".xlsx", ".xlsm"} or not p.is_file():
                    continue
                key = str(p.resolve()).casefold()
                if key not in known:
                    self.files.append(p)
                    known.add(key)
                    added += 1
            except OSError:
                continue
        self.files.sort(key=lambda p: (p.parent.as_posix().casefold(), p.name.casefold()))
        if added:
            self.preview_data.clear()
            self.errors.clear()
            self.export_button.configure(state="disabled")
            self._log(f"Added {added} CSV / Excel file(s). Run Analyze & Preview before exporting.")
        self._refresh_file_list()

    def _remove_selected(self):
        selected = self.files_tree.selection()
        if not selected:
            return
        remove = {str(Path(x)) for x in selected}
        self.files = [p for p in self.files if str(p) not in remove]
        for key in list(self.preview_data):
            if key in remove:
                self.preview_data.pop(key, None)
        for key in list(self.errors):
            if key in remove:
                self.errors.pop(key, None)
        self._refresh_file_list()
        self._update_overall_metrics()
        self.export_button.configure(state="normal" if self.preview_data else "disabled")

    def _clear_files(self):
        if self.busy:
            return
        self.files.clear()
        self.preview_data.clear()
        self.errors.clear()
        self._refresh_file_list()
        self._clear_preview_table()
        self._update_overall_metrics(reset=True)
        self.export_button.configure(state="disabled")
        self._log("Source list cleared.")

    def _choose_output(self):
        folder = filedialog.askdirectory(title="Choose output folder for attendance CSV and A4 PDF files")
        if folder:
            self.output_dir = Path(folder)
            self.output_path_var.set(str(self.output_dir))
            self._log(f"Output folder set to: {folder}")

    def _clear_preview_table(self):
        for item in self.preview_tree.get_children():
            self.preview_tree.delete(item)
        self.preview_note.configure(text="Select reports, then click ANALYZE & PREVIEW.")

    def _change_preview_file(self, _event=None):
        selected_name = self.preview_file_var.get()
        for key, value in self.preview_data.items():
            if Path(key).name == selected_name:
                rep_m = value.get("report_month")
                if rep_m and not self.month_var.get().strip():
                    self.month_var.set(rep_m)
                break
        self._render_preview()

    def _change_preview_format(self, _event=None):
        self._render_preview()

    def _render_preview(self):
        for item in self.preview_tree.get_children():
            self.preview_tree.delete(item)
        selected_name = self.preview_file_var.get()
        data = None
        for key, value in self.preview_data.items():
            if Path(key).name == selected_name:
                data = value
                break
        if not data:
            self.preview_note.configure(text="No preview available. Run ANALYZE & PREVIEW first.")
            return

        query = self.search_var.get().strip().casefold()
        format_mode = self.format_var.get()
        self.preview_tree.tag_configure("missing", foreground="#B45309", background="#FFFBEB")
        self.preview_tree.tag_configure("stripe", background="#F8FAFC", foreground=TEXT)
        self.preview_tree.tag_configure("separator", background="#E9EFF7", foreground="#E9EFF7")
        self.preview_tree.tag_configure("repeat_header", background="#DBEAFE", foreground="#1D4ED8", font=("Segoe UI", 10, "bold"))

        try:
            metadata, year_month = _resolve_month_and_dates(data, self.month_var.get(), require_full_date=False)
            date_note = "Dates shown as DD-MM-YY."
        except ValueError as exc:
            metadata, year_month = _resolve_month_and_dates(data, "", require_full_date=False)
            date_note = f"Month input needs correction: {exc}"

        if not year_month:
            date_note = "Report month is required before export. Enter YYYY-MM for CSV reports without a date range."

        if format_mode == FORMAT_MATRIX:
            days = sorted(data["days"])
            columns = ["code", "employee"] + [f"d{day}" for day in days]
            self.preview_tree.configure(columns=columns)
            self.preview_tree.heading("code", text="EMP CODE")
            self.preview_tree.heading("employee", text="EMPLOYEE")
            self.preview_tree.column("code", width=88, minwidth=70, anchor="center", stretch=False)
            self.preview_tree.column("employee", width=175, minwidth=120, anchor="w", stretch=False)
            for day in days:
                col = f"d{day}"
                self.preview_tree.heading(col, text=metadata[day]["date"])
                self.preview_tree.column(col, width=120, minwidth=100, anchor="center", stretch=False)
            shown = 0
            for emp in data["employees"]:
                if query and query not in emp["name"].casefold() and query not in emp["code"].casefold():
                    continue
                row = [emp["code"], emp["name"]]
                for day in days:
                    rec = emp["attendance"].get(day, {})
                    row.append(_combined_punch(rec) or "—")
                self.preview_tree.insert("", "end", values=row, tags=("stripe",) if shown % 2 else ())
                shown += 1
            self.preview_note.configure(text=f"Showing {shown} employees · {len(days)} date columns · IN → OUT. {date_note}")
            return

        columns = ("day", "weekday", "code", "employee", "timein", "timeout")
        self.preview_tree.configure(columns=columns)
        coldefs = [
            ("day", "DATE", 105, "center"),
            ("weekday", "WEEKDAY", 90, "center"),
            ("code", "EMP CODE", 88, "center"),
            ("employee", "EMPLOYEE", 175, "w"),
            ("timein", "TIME IN", 100, "center"),
            ("timeout", "TIME OUT", 100, "center"),
        ]
        for col, heading, width, anchor in coldefs:
            self.preview_tree.heading(col, text=heading)
            self.preview_tree.column(col, width=width, minwidth=65, anchor=anchor, stretch=(col == "employee"))

        count = 0
        if format_mode == FORMAT_CHRONOLOGICAL:
            ordered = []
            for emp in data["employees"]:
                if query and query not in emp["name"].casefold() and query not in emp["code"].casefold():
                    continue
                for day in sorted(emp["attendance"]):
                    ordered.append((day, sort_employee_key(emp), emp, emp["attendance"][day]))
            ordered.sort(key=lambda item: (item[0], item[1]))
            for day, _sort_key, emp, rec in ordered:
                meta = metadata[day]
                tags = ("missing",) if not rec.get("in") or not rec.get("out") else ()
                if count % 2:
                    tags = tuple(tags) + ("stripe",)
                self.preview_tree.insert("", "end", values=(
                    meta["date"], meta["weekday"], emp["code"], emp["name"],
                    rec.get("in") or "—", rec.get("out") or "—",
                ), tags=tags)
                count += 1
            self.preview_note.configure(text=f"Chronological register · {count:,} employee-day records · sorted by date, then employee. {date_note}")
            return

        filtered = [e for e in data["employees"] if not query or query in e["name"].casefold() or query in e["code"].casefold()]
        for employee_index, emp in enumerate(filtered):
            for day in sorted(emp["attendance"]):
                rec = emp["attendance"][day]
                meta = metadata[day]
                tags = ("missing",) if not rec.get("in") or not rec.get("out") else ()
                if count % 2:
                    tags = tuple(tags) + ("stripe",)
                self.preview_tree.insert("", "end", values=(
                    meta["date"], meta["weekday"], emp["code"], emp["name"],
                    rec.get("in") or "—", rec.get("out") or "—",
                ), tags=tags)
                count += 1
            if employee_index < len(filtered) - 1:
                self.preview_tree.insert("", "end", values=("", "", "", "", "", ""), tags=("separator",))
                self.preview_tree.insert(
                    "", "end",
                    values=("DATE", "WEEKDAY", "EMP CODE", "EMPLOYEE", "TIME IN", "TIME OUT"),
                    tags=("repeat_header",)
                )
        self.preview_note.configure(
            text=f"Employee sections · {len(filtered)} employees · {count:,} daily records · blank separator + repeated header. {date_note}"
        )


    def _update_overall_metrics(self, reset=False):
        if reset or not self.preview_data:
            self.metric_vars["employees"].set("—")
            self.metric_vars["days"].set("—")
            self.metric_vars["punches"].set("—")
            return
        employees = sum(d["employee_count"] for d in self.preview_data.values())
        days = sum(d["day_count"] for d in self.preview_data.values())
        punches = sum(d["in_count"] + d["out_count"] for d in self.preview_data.values())
        self.metric_vars["employees"].set(str(employees))
        self.metric_vars["days"].set(str(days))
        self.metric_vars["punches"].set(f"{punches:,}")


    def _set_busy(self, busy, label="Working..."):
        self.busy = busy
        state = "disabled" if busy else "normal"
        self.analyze_button.configure(state=state)
        self.export_button.configure(state="disabled" if busy or not self.preview_data else "normal")
        self.progress_text.set(label)

    def _start_analyze(self):
        if self.busy:
            return
        if not self.files:
            messagebox.showwarning(APP_NAME, "Add CSV or Excel files, or scan a folder first.")
            return
        self.preview_data.clear()
        self.errors.clear()
        self.export_button.configure(state="disabled")
        self._refresh_file_list()
        self.progress.configure(value=0, maximum=max(1, len(self.files)))
        self._set_busy(True, "Analyzing source reports...")
        paths = list(self.files)
        threading.Thread(target=self._analyze_worker, args=(paths,), daemon=True).start()

    def _analyze_worker(self, paths):
        results = {}
        errors = {}
        total = len(paths)
        for index, path in enumerate(paths, start=1):
            self.events.put(("log", f"Analyzing {path.name}...", "info"))
            try:
                data = extract_report(path)
                results[str(path)] = data
                period_label = data.get("report_period") or data.get("report_month") or "month not found; enter it below"
                punch_count = data["in_count"] + data["out_count"]
                self.events.put((
                    "log",
                    f"  OK · {data['employee_count']} employees · {data['day_count']} days · "
                    f"{data['record_count']} employee-day rows · {punch_count} punches · "
                    f"{data.get('source_format', 'source')} · {period_label}",
                    "success"
                ))
                for warning in data["warnings"]:
                    self.events.put(("log", f"  WARNING · {warning}", "warning"))
            except Exception as exc:
                errors[str(path)] = str(exc)
                self.events.put(("log", f"  FAILED · {path.name}: {exc}", "error"))
            self.events.put(("step", index, total))
        self.events.put(("analyzed", results, errors))


    def _start_export(self):
        if self.busy:
            return
        if not self.preview_data:
            messagebox.showwarning(APP_NAME, "Run ANALYZE & PREVIEW successfully before exporting.")
            return
        if not REPORTLAB_AVAILABLE and not ensure_reportlab():
            answer = messagebox.askyesno(
                "PDF Support Required",
                "PDF generation requires ReportLab.\n\n"
                "Would you like to install it automatically now via pip?"
            )
            if answer:
                self._log("Installing ReportLab via pip...", "info")
                try:
                    import subprocess
                    subprocess.run(
                        [sys.executable, "-m", "pip", "install", "--user", "reportlab"],
                        capture_output=True, text=True, check=True
                    )
                    if ensure_reportlab():
                        self._log("ReportLab installed and loaded successfully!", "success")
                    else:
                        raise RuntimeError("ReportLab installed but could not be imported.")
                except Exception as exc:
                    messagebox.showerror(
                        "Installation Failed",
                        f"Could not install ReportLab automatically:\n{exc}\n\n"
                        f"Run manually: {sys.executable} -m pip install reportlab"
                    )
                    return
            else:
                return

        month_text = self.month_var.get().strip()
        format_mode = self.format_var.get()
        try:
            for data in self.preview_data.values():
                _resolve_month_and_dates(data, month_text, require_full_date=True)
                make_export_rows(data, month_text, format_mode)
        except Exception as exc:
            messagebox.showerror("Report date required or invalid", str(exc))
            return

        source_count = len(self.preview_data)
        expected_files = source_count * 2
        employee_pages = sum(len(data["employees"]) for data in self.preview_data.values())
        if not messagebox.askyesno(
            "Confirm CSV + PDF export",
            f"Source reports: {source_count}\n"
            f"Expected output files: {expected_files} ({source_count} CSV + {source_count} PDF)\n"
            f"PDF pages: {employee_pages} (one A4 portrait page per employee)\n\n"
            "CSV columns: Date, Weekday, Emp Code, Employee, Time In, Time Out.\n"
            "Date format: DD-MM-YY.\n"
            "No working-hours, overtime, late-hours, or early-leave columns will be exported.\n\n"
            "The source CSV / Excel files will not be modified."
        ):
            return

        self.progress.configure(value=0, maximum=max(1, source_count))
        self._set_busy(True, "Exporting attendance CSV and A4 employee PDFs...")
        snapshot = list(self.preview_data.items())
        output_dir = self.output_dir
        threading.Thread(
            target=self._export_worker,
            args=(snapshot, output_dir, month_text, format_mode),
            daemon=True
        ).start()


    def _export_worker(self, snapshot, output_dir, month_text, format_mode=FORMAT_EMPLOYEE):
        results = []
        errors = []
        reserved = set()
        total = len(snapshot)

        for index, (source_key, data) in enumerate(snapshot, start=1):
            source = Path(source_key)
            destination_folder = output_dir if output_dir else source.parent
            destination_folder.mkdir(parents=True, exist_ok=True)

            try:
                if format_mode == FORMAT_MATRIX:
                    csv_suffix = "Matrix"
                elif format_mode == FORMAT_CHRONOLOGICAL:
                    csv_suffix = "Chronological"
                else:
                    csv_suffix = "Employee_Sections"
                csv_name = f"{source.stem}_Attendance_{csv_suffix}.csv"
                csv_destination = unique_destination(destination_folder, csv_name, reserved)
                record_count = export_report(data, csv_destination, month_text, format_mode)
                results.append((str(csv_destination), "CSV", record_count))
                self.events.put((
                    "log",
                    f"EXPORTED CSV · {csv_destination.name} · {record_count:,} daily attendance rows",
                    "success"
                ))
            except Exception as exc:
                errors.append((source.name, f"CSV: {exc}"))
                self.events.put(("log", f"CSV EXPORT FAILED · {source.name}: {exc}", "error"))

            # One PDF per source file, with exactly one A4 portrait page per employee.
            try:
                pdf_name = f"{source.stem}_Attendance_A4_Employee_Pages.pdf"
                pdf_destination = unique_destination(destination_folder, pdf_name, reserved)
                page_count = export_employee_pdf(data, pdf_destination, month_text)
                results.append((str(pdf_destination), "PDF", page_count))
                self.events.put((
                    "log",
                    f"EXPORTED PDF · {pdf_destination.name} · {page_count} A4 employee pages",
                    "success"
                ))
            except Exception as exc:
                errors.append((source.name, f"PDF: {exc}"))
                self.events.put(("log", f"PDF EXPORT FAILED · {source.name}: {exc}", "error"))

            self.events.put(("step", index, total))

        self.events.put(("exported", results, errors))

    def _poll_events(self):
        try:
            while True:
                event = self.events.get_nowait()
                kind = event[0]
                if kind == "log":
                    _, text, level = event
                    self._log(text, level)
                elif kind == "step":
                    _, current, total = event
                    self.progress.configure(value=current, maximum=max(total, 1))
                    self.progress_text.set(f"Processed {current} of {total}")
                elif kind == "analyzed":
                    _, results, errors = event
                    self.preview_data = results
                    self.errors = errors
                    if self.preview_data:
                        first_data = next(iter(self.preview_data.values()))
                        if first_data.get("report_month") and not self.month_var.get().strip():
                            self.month_var.set(first_data.get("report_month"))
                    self._refresh_file_list()
                    self._refresh_preview_combo()
                    self._update_overall_metrics()
                    if self.preview_data:
                        self._render_preview()
                    else:
                        self._clear_preview_table()
                    self._set_busy(False, f"Analysis complete · {len(results)} successful · {len(errors)} failed")
                    if results:
                        self.export_button.configure(state="normal")
                    else:
                        self.export_button.configure(state="disabled")
                    if errors:
                        messagebox.showwarning(
                            "Analysis completed with errors",
                            f"Successfully analyzed: {len(results)}\nCould not analyze: {len(errors)}\n\nSee the Activity Log for details."
                        )
                    elif results:
                        messagebox.showinfo(
                            "Preview ready",
                            f"Successfully analyzed {len(results)} report(s).\n\nReview the preview, then click EXPORT CSV + A4 PDF when ready."
                        )
                elif kind == "exported":
                    _, results, errors = event
                    csv_count = sum(1 for _path, kind_name, _count in results if kind_name == "CSV")
                    pdf_items = [(path, count) for path, kind_name, count in results if kind_name == "PDF"]
                    pdf_count = len(pdf_items)
                    pdf_pages = sum(count for _path, count in pdf_items)
                    self._set_busy(False, f"Export complete · {csv_count} CSV · {pdf_count} PDF · {len(errors)} failed")
                    if results:
                        self._log(
                            f"Finished. Created {csv_count} CSV file(s) and {pdf_count} PDF file(s) "
                            f"containing {pdf_pages} employee page(s).", "success"
                        )
                        folder = str(Path(results[0][0]).parent)
                        try:
                            if os.name == "nt":
                                os.startfile(folder)
                            elif sys.platform == "darwin":
                                os.system(f'open "{folder}"')
                            else:
                                os.system(f'xdg-open "{folder}" >/dev/null 2>&1 &')
                        except Exception:
                            pass
                    details = "\n".join(f"{name}: {err}" for name, err in errors[:5])
                    message = (
                        f"CSV files created: {csv_count}\n"
                        f"PDF files created: {pdf_count}\n"
                        f"Employee pages in PDFs: {pdf_pages}\n"
                        f"Failed exports: {len(errors)}"
                    )
                    if details:
                        message += "\n\n" + details
                    messagebox.showinfo("Export finished", message)
        except queue.Empty:
            pass
        self.root.after(100, self._poll_events)


def main():
    root = tk.Tk()
    app = AttendanceApp(root)
    root.mainloop()


if __name__ == "__main__":
    main()
