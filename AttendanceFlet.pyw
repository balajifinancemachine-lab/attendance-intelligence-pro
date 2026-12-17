"""
Attendance Register Pro (Standalone All-Inclusive PyQt6 App)
-----------------------------------------------------------
Single-file, full-width, responsive desktop application that:
  - Connects directly to the local easyTimePro / BioTime PostgreSQL database
  - Auto-calculates monthly employee attendance (DATE, WEEKDAY, TIME IN, TIME OUT)
  - Syncs directly with the ZKTeco attendance terminal over TCP:4370
  - Provides a live A4 Register Preview, Monthly Summary, and Raw Punches audit
  - Exports 1-page-per-employee A4 portrait PDFs and Employee-Sections CSVs
"""

from __future__ import annotations

import calendar
import configparser
import csv
import logging
import os
import socket
import struct
import sys
import threading
import time
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from pathlib import Path
from typing import Callable

from PyQt6.QtCore import QObject, Qt, QTimer, pyqtSignal
from PyQt6.QtGui import QColor
from PyQt6.QtWidgets import (
    QApplication,
    QCheckBox,
    QComboBox,
    QDialog,
    QFrame,
    QHBoxLayout,
    QHeaderView,
    QLabel,
    QLineEdit,
    QListWidget,
    QListWidgetItem,
    QMainWindow,
    QMenu,
    QProgressBar,
    QPushButton,
    QRadioButton,
    QScrollArea,
    QStackedWidget,
    QTableWidget,
    QTableWidgetItem,
    QToolButton,
    QVBoxLayout,
    QWidget,
)
import psycopg
from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.pdfgen import canvas as pdf_canvas

logger = logging.getLogger(__name__)

APP_NAME = "Attendance Register Pro"
ATTSITE_INI_PATH = Path(r"C:\easytime\attsite.ini")
BASE_DIR = Path(__file__).resolve().parent
EXPORT_DIR = BASE_DIR / "export"

# Palette matching the A4 Monthly Attendance Register
NAVY = "#17365D"
BLUE = "#2563EB"
BG = "#F3F6FC"
CARD = "#FFFFFF"
SURFACE = "#F8FAFD"
STRIPE = "#F7F9FC"
AMBER_FILL = "#FFF8E8"
AMBER_TEXT = "#B45309"
GREEN = "#059669"
GREEN_BG = "#E8F8F1"
RED = "#DC2626"
RED_BG = "#FEF0F0"
BORDER = "#D8E1ED"
TEXT = "#182538"
MUTED = "#64748B"


# =============================================================================
# Data Models & BioTime PostgreSQL / ZKTeco Device Engine
# =============================================================================


@dataclass
class DbConfig:
    host: str = "127.0.0.1"
    port: int = 7496
    dbname: str = "biotime"
    user: str = "postgres"
    password: str = "123456"


@dataclass
class DayRecord:
    day_date: date
    date_str: str
    weekday: str
    time_in: str
    time_out: str
    punch_count: int
    raw_times: list[str] = field(default_factory=list)

    @property
    def is_present(self) -> bool:
        return self.punch_count > 0

    @property
    def is_complete(self) -> bool:
        return self.time_in != "-" and self.time_out != "-"

    @property
    def is_single_punch(self) -> bool:
        return self.time_in != "-" and self.time_out == "-"

    @property
    def is_missing(self) -> bool:
        return self.time_in == "-" or self.time_out == "-"


@dataclass
class EmployeeReport:
    emp_id: int
    emp_code: str
    name: str
    days: list[DayRecord]
    present_days: int
    complete_days: int
    single_punch_days: int
    absent_days: int


@dataclass
class MonthlyReportData:
    year: int
    month: int
    period_start: date
    period_end: date
    employees: list[EmployeeReport]
    source_label: str
    generated_at: datetime


def load_db_config(ini_path: Path = ATTSITE_INI_PATH) -> DbConfig:
    """Read PostgreSQL connection settings from C:\\easytime\\attsite.ini if present."""
    cfg = DbConfig()
    if not ini_path.exists():
        return cfg
    parser = configparser.ConfigParser()
    try:
        parser.read(ini_path, encoding="utf-8")
        if parser.has_section("DATABASE"):
            sec = parser["DATABASE"]
            cfg.host = sec.get("HOST", cfg.host).strip() or cfg.host
            cfg.port = int(sec.get("PORT", str(cfg.port)).strip() or cfg.port)
            cfg.dbname = sec.get("NAME", cfg.dbname).strip() or cfg.dbname
            cfg.user = sec.get("USER", cfg.user).strip() or cfg.user
            cfg.password = sec.get("PASSWORD", cfg.password).strip() or cfg.password
    except (configparser.Error, OSError, ValueError) as exc:
        logger.warning("Failed to read %s, using defaults: %s", ini_path, exc)
    return cfg


def get_connection(cfg: DbConfig | None = None) -> psycopg.Connection:
    cfg = cfg or load_db_config()
    return psycopg.connect(
        host=cfg.host,
        port=cfg.port,
        dbname=cfg.dbname,
        user=cfg.user,
        password=cfg.password,
        connect_timeout=5,
    )


def _to_local_naive(dt: datetime) -> datetime:
    """Convert timezone-aware datetimes to local wall-clock time without tzinfo."""
    return dt.astimezone().replace(tzinfo=None) if dt.tzinfo else dt


def get_available_months(cfg: DbConfig | None = None) -> list[tuple[int, int]]:
    """Return distinct (year, month) pairs available in iclock_transaction, newest first."""
    with get_connection(cfg) as conn, conn.cursor() as cur:
        cur.execute(
            """
            SELECT DISTINCT
                EXTRACT(YEAR FROM punch_time)::int AS yr,
                EXTRACT(MONTH FROM punch_time)::int AS mo
            FROM iclock_transaction
            WHERE punch_time IS NOT NULL
            ORDER BY yr DESC, mo DESC
            """
        )
        rows = cur.fetchall()
    now = datetime.now()
    months = [(int(r[0]), int(r[1])) for r in rows if r[0] is not None and r[1] is not None]
    if (now.year, now.month) not in months:
        months.insert(0, (now.year, now.month))
    return months


def get_terminal_info(cfg: DbConfig | None = None) -> dict | None:
    """Return primary terminal info from iclock_terminal."""
    with get_connection(cfg) as conn, conn.cursor() as cur:
        cur.execute(
            """
            SELECT id, sn, alias, ip_address, terminal_name, fw_ver
            FROM iclock_terminal
            ORDER BY id ASC
            LIMIT 1
            """
        )
        row = cur.fetchone()
        if not row:
            return None
        raw_ip = row[3]
        ip_str = str(raw_ip).split("/")[0].strip() if raw_ip is not None else ""
        return {
            "id": row[0],
            "sn": str(row[1]).strip() if row[1] is not None else "",
            "alias": row[2],
            "ip_address": ip_str,
            "terminal_name": row[4] or "K45 Pro",
            "fw_ver": row[5] or "",
        }


def fetch_monthly_report(
    year: int,
    month: int,
    cfg: DbConfig | None = None,
) -> MonthlyReportData:
    """
    Auto-calculate monthly attendance directly from personnel_employee and iclock_transaction.
    For each day:
      - 0 punches -> TIME IN = "-", TIME OUT = "-"
      - 1 punch (or multiple punches in same HH:MM) -> TIME IN = HH:MM, TIME OUT = "-"
      - 2+ punches in different minutes -> TIME IN = earliest HH:MM, TIME OUT = latest HH:MM
    """
    num_days = calendar.monthrange(year, month)[1]
    start_date = date(year, month, 1)
    end_date = date(year, month, num_days)
    next_month_start = end_date + timedelta(days=1)

    with get_connection(cfg) as conn, conn.cursor() as cur:
        cur.execute(
            """
            SELECT id, emp_code, COALESCE(first_name, ''), COALESCE(last_name, '')
            FROM personnel_employee
            ORDER BY NULLIF(regexp_replace(emp_code, '\\D', '', 'g'), '')::bigint NULLS LAST, emp_code
            """
        )
        emp_rows = cur.fetchall()

        cur.execute(
            """
            SELECT emp_code, punch_time
            FROM iclock_transaction
            WHERE punch_time IS NOT NULL AND punch_time >= %s AND punch_time < %s
            ORDER BY punch_time ASC
            """,
            (start_date, next_month_start),
        )
        tx_rows = cur.fetchall()

    punches_by_emp_day: dict[tuple[str, date], list[datetime]] = {}
    for emp_code, punch_dt in tx_rows:
        if emp_code is None or punch_dt is None:
            continue
        local_dt = _to_local_naive(punch_dt)
        key = (str(emp_code).strip(), local_dt.date())
        punches_by_emp_day.setdefault(key, []).append(local_dt)

    employee_reports: list[EmployeeReport] = []
    for emp_id, emp_code, first_name, last_name in emp_rows:
        code_str = str(emp_code).strip()
        full_name = f"{first_name} {last_name}".strip() or f"Employee {code_str}"

        day_records: list[DayRecord] = []
        present_days = 0
        complete_days = 0
        single_punch_days = 0
        absent_days = 0

        for day_num in range(1, num_days + 1):
            cur_date = date(year, month, day_num)
            day_punches = punches_by_emp_day.get((code_str, cur_date), [])
            raw_times = [dt.strftime("%H:%M:%S") for dt in day_punches]

            if not day_punches:
                time_in = "-"
                time_out = "-"
                absent_days += 1
            else:
                present_days += 1
                time_in = day_punches[0].strftime("%H:%M")
                out_str = day_punches[-1].strftime("%H:%M")
                if out_str == time_in:
                    time_out = "-"
                    single_punch_days += 1
                else:
                    time_out = out_str
                    complete_days += 1

            day_records.append(
                DayRecord(
                    day_date=cur_date,
                    date_str=cur_date.strftime("%d-%m-%y"),
                    weekday=cur_date.strftime("%a"),
                    time_in=time_in,
                    time_out=time_out,
                    punch_count=len(day_punches),
                    raw_times=raw_times,
                )
            )

        employee_reports.append(
            EmployeeReport(
                emp_id=emp_id,
                emp_code=code_str,
                name=full_name,
                days=day_records,
                present_days=present_days,
                complete_days=complete_days,
                single_punch_days=single_punch_days,
                absent_days=absent_days,
            )
        )

    return MonthlyReportData(
        year=year,
        month=month,
        period_start=start_date,
        period_end=end_date,
        employees=employee_reports,
        source_label="BioTime PostgreSQL (Auto-Calculated)",
        generated_at=datetime.now(),
    )


def fetch_raw_punches(
    emp_code: str,
    year: int,
    month: int,
    cfg: DbConfig | None = None,
) -> list[tuple[datetime, str, str]]:
    """Return raw punches (punch_time, terminal_sn, upload_time) for an employee in a month."""
    num_days = calendar.monthrange(year, month)[1]
    start_date = date(year, month, 1)
    next_month_start = date(year, month, num_days) + timedelta(days=1)

    with get_connection(cfg) as conn, conn.cursor() as cur:
        cur.execute(
            """
            SELECT punch_time, COALESCE(terminal_sn, ''), upload_time
            FROM iclock_transaction
            WHERE emp_code = %s AND punch_time IS NOT NULL AND punch_time >= %s AND punch_time < %s
            ORDER BY punch_time DESC
            """,
            (emp_code, start_date, next_month_start),
        )
        return [
            (
                _to_local_naive(r[0]),
                r[1],
                (_to_local_naive(r[2]).strftime("%Y-%m-%d %H:%M:%S") if r[2] else "-"),
            )
            for r in cur.fetchall()
            if r[0] is not None
        ]


def _make_commkey(key: int, session_id: int, ticks: int = 50) -> bytes:
    k = 0
    for i in range(32):
        k = (k << 1 | 1) if (key & (1 << i)) else (k << 1)
    k += session_id
    b = struct.unpack("4B", struct.pack("<I", k))
    b = bytes([b[0] ^ ord("Z"), b[1] ^ ord("K"), b[2] ^ ord("S"), b[3] ^ ord("O")])
    h = struct.unpack("<HH", b)
    b = struct.pack("<HH", h[1], h[0])
    tick_byte = 0xFF & ticks
    return bytes([b[0] ^ tick_byte, b[1] ^ tick_byte, tick_byte, b[3] ^ tick_byte])


def _create_zk_packet(cmd: int, session_id: int = 0, reply_id: int = 0, data: bytes = b"") -> bytes:
    buf = struct.pack("<HHHH", cmd, 0, session_id, reply_id) + data
    chk = 0
    padded = buf + (b"\x00" if len(buf) % 2 else b"")
    for i in range(0, len(padded), 2):
        chk += struct.unpack("<H", padded[i : i + 2])[0]
    chk = (chk & 0xFFFF) + (chk >> 16)
    chk = (~chk) & 0xFFFF
    buf = struct.pack("<HHHH", cmd, chk, session_id, reply_id) + data
    return b"\x50\x50\x82\x7d" + struct.pack("<I", len(buf)) + buf


def _recv_zk_packet(sock: socket.socket) -> tuple[int | None, int | None, int | None, bytes]:
    hdr = b""
    while len(hdr) < 8:
        chunk = sock.recv(8 - len(hdr))
        if not chunk:
            return None, None, None, b""
        hdr += chunk
    if hdr[:4] != b"\x50\x50\x82\x7d":
        logger.warning("Unexpected ZKTeco packet magic header: %r", hdr[:4])
        return None, None, None, b""
    _, length = struct.unpack("<II", hdr)
    if length < 8 or length > 16 * 1024 * 1024:
        logger.warning("Invalid ZKTeco packet length: %s", length)
        return None, None, None, b""
    data = b""
    while len(data) < length:
        chunk = sock.recv(length - len(data))
        if not chunk:
            break
        data += chunk
    if len(data) < 8:
        return None, None, None, b""
    cmd, _, sess, rep = struct.unpack("<HHHH", data[:8])
    return cmd, sess, rep, data[8:]


def _decode_zk_time(val: int) -> datetime:
    if val <= 0:
        raise ValueError(f"Invalid ZKTeco timestamp value: {val}")
    sec = val % 60
    val //= 60
    minute = val % 60
    val //= 60
    hour = val % 24
    val //= 24
    day = (val % 31) + 1
    val //= 31
    month = (val % 12) + 1
    val //= 12
    year = val + 2000
    return datetime(year, month, day, hour, minute, sec)


def sync_from_device(cfg: DbConfig | None = None) -> tuple[int, int, str]:
    """
    Pull attendance logs directly from the ZKTeco device over TCP:4370 and insert any
    missing records into iclock_transaction.
    Returns (total_on_device, newly_inserted, device_ip).
    """
    term = get_terminal_info(cfg)
    if not term or not term.get("ip_address"):
        raise RuntimeError("No terminal configured in iclock_terminal.")

    # psycopg3 returns inet columns as ipaddress.IPv4Address/IPv6Address; socket.connect requires str
    device_ip = str(term["ip_address"]).split("/")[0].strip()
    if not device_ip:
        raise RuntimeError("Terminal IP address is empty.")
    terminal_id = term["id"]
    terminal_sn = term["sn"]
    terminal_alias = term["alias"] or "Auto add"

    records: list[tuple[str, datetime, int, int]] = []
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.settimeout(10)
        sock.connect((device_ip, 4370))
        sock.sendall(_create_zk_packet(1000, 0, 0))
        cmd, sess, rep, _ = _recv_zk_packet(sock)
        if cmd == 2005 and sess is not None and rep is not None:
            rep += 1
            sock.sendall(_create_zk_packet(1102, sess, rep, _make_commkey(0, sess)))
            cmd, sess, rep, _ = _recv_zk_packet(sock)
        if cmd != 2000 or sess is None or rep is None:
            raise RuntimeError(f"Device authentication failed (code {cmd}).")

        rep += 1
        sock.sendall(_create_zk_packet(13, sess, rep))
        rcmd, _, _, rpayload = _recv_zk_packet(sock)
        if rcmd == 1500 and len(rpayload) >= 4:
            total_size = struct.unpack("<I", rpayload[:4])[0]
            buf = b""
            while len(buf) < total_size:
                c, _, _, p = _recv_zk_packet(sock)
                if c == 1501:
                    buf += p
                else:
                    break
            rec_data = buf[4:]
            rec_size = 40
            count = len(rec_data) // rec_size
            for i in range(count):
                rec = rec_data[i * rec_size : (i + 1) * rec_size]
                _, user_id, status, ts, punch = struct.unpack("<H24sBI4s", rec[:35])
                pin = user_id.split(b"\x00")[0].decode("ascii", "ignore").strip()
                if not pin:
                    continue
                try:
                    punch_dt = _decode_zk_time(ts)
                except ValueError as exc:
                    logger.warning("Skipping corrupt ZKTeco timestamp for PIN %s (%s): %s", pin, ts, exc)
                    continue
                records.append((pin, punch_dt, int(punch[0]), int(status)))
        try:
            sock.sendall(_create_zk_packet(1001, sess, rep + 1))
        except OSError:
            pass

    if not records:
        return 0, 0, device_ip

    min_dt = min(r[1] for r in records) - timedelta(days=1)
    max_dt = max(r[1] for r in records) + timedelta(days=1)
    now = datetime.now()
    to_insert: list[tuple] = []

    with get_connection(cfg) as conn, conn.cursor() as cur:
        cur.execute("SELECT id, emp_code, company_id FROM personnel_employee")
        emp_map = {str(r[1]).strip(): (r[0], r[2]) for r in cur.fetchall() if r[1] is not None}

        cur.execute(
            """
            SELECT emp_code, punch_time
            FROM iclock_transaction
            WHERE punch_time IS NOT NULL AND punch_time >= %s AND punch_time <= %s
            """,
            (min_dt, max_dt),
        )
        existing = {
            (str(r[0]).strip(), _to_local_naive(r[1]).strftime("%Y-%m-%d %H:%M:%S"))
            for r in cur.fetchall()
            if r[0] is not None and r[1] is not None
        }

        for pin, punch_dt, punch_state, verify_type in records:
            key = (pin, punch_dt.strftime("%Y-%m-%d %H:%M:%S"))
            if key in existing:
                continue
            emp_id, company_id = emp_map.get(pin, (None, None))
            to_insert.append(
                (
                    pin,
                    punch_dt,
                    str(punch_state),
                    verify_type,
                    "",
                    terminal_sn,
                    terminal_alias,
                    "JMD",
                    1,
                    9,
                    1,
                    now,
                    0,
                    company_id,
                    emp_id,
                    terminal_id,
                )
            )
            existing.add(key)

        if to_insert:
            cur.executemany(
                """
                INSERT INTO iclock_transaction (
                    emp_code, punch_time, punch_state, verify_type, work_code,
                    terminal_sn, terminal_alias, area_alias, source, purpose,
                    is_attendance, upload_time, sync_status, company_id, emp_id, terminal_id
                ) VALUES (
                    %s, %s, %s, %s, %s,
                    %s, %s, %s, %s, %s,
                    %s, %s, %s, %s, %s, %s
                )
                """,
                to_insert,
            )
        conn.commit()

    return len(records), len(to_insert), device_ip


_PDF_FONTS_CACHE: tuple[str, str] | None = None


def _get_pdf_fonts() -> tuple[str, str]:
    """Return (regular_font, bold_font), preferring Unicode-capable Arial when installed."""
    global _PDF_FONTS_CACHE
    if _PDF_FONTS_CACHE is not None:
        return _PDF_FONTS_CACHE

    win_fonts = Path(r"C:\Windows\Fonts")
    reg_path = win_fonts / "arial.ttf"
    bold_path = win_fonts / "arialbd.ttf"
    if reg_path.exists() and bold_path.exists():
        try:
            if "AppArial" not in pdfmetrics.getRegisteredFontNames():
                pdfmetrics.registerFont(TTFont("AppArial", str(reg_path)))
            if "AppArial-Bold" not in pdfmetrics.getRegisteredFontNames():
                pdfmetrics.registerFont(TTFont("AppArial-Bold", str(bold_path)))
            _PDF_FONTS_CACHE = ("AppArial", "AppArial-Bold")
            return _PDF_FONTS_CACHE
        except (OSError, RuntimeError) as exc:
            logger.debug("Falling back to Helvetica PDF fonts: %s", exc)

    _PDF_FONTS_CACHE = ("Helvetica", "Helvetica-Bold")
    return _PDF_FONTS_CACHE


def _render_employee_page(
    pdf: pdf_canvas.Canvas,
    data: MonthlyReportData,
    employee: EmployeeReport,
    page_index: int,
    total_pages: int,
    emp_index: int,
    total_emps: int,
    fonts: tuple[str, str],
) -> None:
    """Draw a single A4 portrait attendance register page for one employee."""
    font_reg, font_bold = fonts
    page_width, page_height = A4
    navy = colors.HexColor("#17365D")
    blue = colors.HexColor("#2563EB")
    stripe = colors.HexColor("#F7F9FC")
    border = colors.HexColor("#D8E1ED")
    text = colors.HexColor("#182538")
    muted = colors.HexColor("#64748B")
    amber_fill = colors.HexColor("#FFF8E8")

    left, right = 34, page_width - 34
    content_width = right - left
    period_text = f"Period: {data.period_start:%d-%m-%y} to {data.period_end:%d-%m-%y}"

    band_y = page_height - 78
    pdf.setFillColor(navy)
    pdf.roundRect(left, band_y, content_width, 44, 8, fill=1, stroke=0)
    pdf.setFillColor(colors.white)
    pdf.setFont(font_bold, 14)
    pdf.drawString(left + 16, band_y + 25, "MONTHLY ATTENDANCE REGISTER")
    pdf.setFont(font_reg, 8.5)
    pdf.drawString(left + 16, band_y + 11, period_text)

    name = employee.name or "Employee"
    pdf.setFillColor(text)
    pdf.setFont(font_bold, 19)
    max_name_width = content_width - 180
    if pdf.stringWidth(name, font_bold, 19) > max_name_width:
        while name and pdf.stringWidth(name + "...", font_bold, 19) > max_name_width:
            name = name[:-1]
        name = (name.rstrip() + "...") if name else "..."
    pdf.drawString(left, page_height - 116, name)
    pdf.setFillColor(muted)
    pdf.setFont(font_reg, 9)
    pdf.drawString(left, page_height - 135, f"Employee Code: {employee.emp_code or '-'}")
    pdf.drawRightString(right, page_height - 135, f"Employee {emp_index} of {total_emps}")

    table_top = page_height - 165
    header_h = 27
    footer_top = 66
    available_row_area = max(100, table_top - footer_top - header_h)
    row_h = min(18.0, available_row_area / max(len(employee.days), 1))
    col_widths = [135, 100, 146, content_width - 381]
    x_positions = [left]
    for width in col_widths:
        x_positions.append(x_positions[-1] + width)
    headings = ["DATE", "WEEKDAY", "TIME IN", "TIME OUT"]

    pdf.setFillColor(blue)
    pdf.roundRect(left, table_top - header_h, content_width, header_h, 5, fill=1, stroke=0)
    pdf.setFillColor(colors.white)
    pdf.setFont(font_bold, 8.5)
    for idx, title in enumerate(headings):
        x0, x1 = x_positions[idx], x_positions[idx + 1]
        pdf.drawCentredString((x0 + x1) / 2, table_top - 17, title)

    y = table_top - header_h
    for row_index, day_rec in enumerate(employee.days):
        values = [day_rec.date_str, day_rec.weekday, day_rec.time_in, day_rec.time_out]
        y -= row_h
        if day_rec.is_missing:
            pdf.setFillColor(amber_fill)
        else:
            pdf.setFillColor(colors.white if row_index % 2 == 0 else stripe)
        pdf.rect(left, y, content_width, row_h, fill=1, stroke=0)
        pdf.setStrokeColor(border)
        pdf.setLineWidth(0.35)
        pdf.line(left, y, right, y)
        pdf.setFillColor(text)
        pdf.setFont(font_reg, 8.7)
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
    pdf.setFont(font_reg, 7.2)
    pdf.drawString(left, 34, f"Source: {data.source_label[:78]}")
    pdf.drawRightString(right, 34, f"Page {page_index} of {total_pages}")
    pdf.showPage()


def export_employee_pdf(
    data: MonthlyReportData,
    destination: Path,
    employees_subset: list[EmployeeReport] | None = None,
) -> int:
    """
    Generate an A4 portrait PDF with 1 page per employee, matching the
    MonthlyAttendanceSummary A4 register layout (DATE, WEEKDAY, TIME IN, TIME OUT).
    """
    employees = employees_subset if employees_subset is not None else data.employees
    if not employees:
        raise ValueError(f"No employees to export for {data.year}-{data.month:02d}.")

    destination.parent.mkdir(parents=True, exist_ok=True)
    pdf = pdf_canvas.Canvas(str(destination), pagesize=A4, pageCompression=1)
    pdf.setTitle(f"{APP_NAME} - {data.year}-{data.month:02d}")
    pdf.setAuthor(APP_NAME)
    pdf.setSubject("A4 portrait attendance register; one employee per page")

    fonts = _get_pdf_fonts()
    total_emps = len(employees)
    for page_index, employee in enumerate(employees, start=1):
        _render_employee_page(pdf, data, employee, page_index, total_emps, page_index, total_emps, fonts)

    pdf.save()
    return total_emps


def export_combined_months_pdf(
    reports: list[MonthlyReportData],
    destination: Path,
    emp_codes_filter: set[str] | None = None,
) -> int:
    """Generate a single combined A4 portrait PDF spanning multiple months."""
    pages_plan: list[tuple[MonthlyReportData, EmployeeReport, int, int]] = []
    for report in reports:
        emps = (
            [e for e in report.employees if e.emp_code in emp_codes_filter]
            if emp_codes_filter is not None
            else report.employees
        )
        total_emps = len(emps)
        for emp_idx, emp in enumerate(emps, start=1):
            pages_plan.append((report, emp, emp_idx, total_emps))

    if not pages_plan:
        raise ValueError("No employee records found for the selected months.")

    destination.parent.mkdir(parents=True, exist_ok=True)
    pdf = pdf_canvas.Canvas(str(destination), pagesize=A4, pageCompression=1)
    first, last = reports[0], reports[-1]
    pdf.setTitle(f"{APP_NAME} - Bulk {first.year}-{first.month:02d} to {last.year}-{last.month:02d}")
    pdf.setAuthor(APP_NAME)
    pdf.setSubject("A4 portrait bulk monthly attendance register")

    fonts = _get_pdf_fonts()
    total_pages = len(pages_plan)
    for page_index, (report, emp, emp_idx, total_emps) in enumerate(pages_plan, start=1):
        _render_employee_page(pdf, report, emp, page_index, total_pages, emp_idx, total_emps, fonts)

    pdf.save()
    return total_pages


def export_employee_csv(
    data: MonthlyReportData,
    destination: Path,
    employees_subset: list[EmployeeReport] | None = None,
) -> int:
    """Export employee-section CSV with repeated headers per employee (TIME IN / TIME OUT only)."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    employees = employees_subset if employees_subset is not None else data.employees
    rows_written = 0
    with destination.open("w", newline="", encoding="utf-8-sig") as f:
        writer = csv.writer(f)
        for idx, emp in enumerate(employees):
            if idx > 0:
                writer.writerow([])
            writer.writerow(["Employee Code", emp.emp_code, "Name", emp.name])
            writer.writerow(["Date", "Weekday", "Time In", "Time Out"])
            for day_rec in emp.days:
                writer.writerow([
                    day_rec.date_str,
                    day_rec.weekday,
                    day_rec.time_in,
                    day_rec.time_out,
                ])
                rows_written += 1
    return rows_written


# =============================================================================
# =============================================================================
# PyQt6 GUI Application
# =============================================================================


class _Bridge(QObject):
    """Thread-safe signal bridge for background DB/device/export workers."""

    call_ui = pyqtSignal(object)


def _make_kpi_chip(label: str, value: str, color: str) -> QFrame:
    box = QFrame()
    box.setObjectName("KpiChip")
    lay = QVBoxLayout(box)
    lay.setContentsMargins(6, 6, 6, 6)
    lay.setSpacing(1)
    v_lbl = QLabel(value)
    v_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
    v_lbl.setStyleSheet(f"font-size: 14px; font-weight: 700; color: {color}; border: none; background: transparent;")
    t_lbl = QLabel(label)
    t_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
    t_lbl.setStyleSheet(f"font-size: 10px; color: {MUTED}; border: none; background: transparent;")
    lay.addWidget(v_lbl)
    lay.addWidget(t_lbl)
    return box


class BulkExportDialog(QDialog):
    """Modal dialog for exporting multiple months to separate or combined PDFs."""

    def __init__(self, app: "AttendanceApp", months: list[tuple[int, int]]) -> None:
        super().__init__(app)
        self.app = app
        self.months = months
        self.setWindowTitle("Bulk Export Monthly PDFs")
        self.setMinimumWidth(480)
        self.setModal(True)

        self._bridge = _Bridge(self)
        self._bridge.call_ui.connect(lambda fn: fn())

        root = QVBoxLayout(self)
        root.setSpacing(12)
        root.setContentsMargins(18, 18, 18, 18)

        title = QLabel("Bulk Export Monthly PDFs")
        title.setStyleSheet(f"font-size: 16px; font-weight: 700; color: {TEXT};")
        sub = QLabel("Select months to export A4 attendance registers")
        sub.setStyleSheet(f"font-size: 12px; color: {MUTED};")
        root.addWidget(title)
        root.addWidget(sub)

        top_bar = QHBoxLayout()
        btn_all = QPushButton("Select All")
        btn_last3 = QPushButton("Last 3")
        btn_clear = QPushButton("Clear")
        for b in (btn_all, btn_last3, btn_clear):
            b.setCursor(Qt.CursorShape.PointingHandCursor)
            top_bar.addWidget(b)
        top_bar.addStretch()
        self.count_lbl = QLabel("")
        self.count_lbl.setStyleSheet(f"font-size: 12px; font-weight: 600; color: {NAVY};")
        top_bar.addWidget(self.count_lbl)
        root.addLayout(top_bar)

        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFixedHeight(210)
        scroll.setStyleSheet(f"QScrollArea {{ border: 1px solid {BORDER}; border-radius: 8px; background: {BG}; }}")
        scroll_w = QWidget()
        scroll_lay = QVBoxLayout(scroll_w)
        scroll_lay.setSpacing(6)
        scroll_lay.setContentsMargins(8, 8, 8, 8)

        current_key = self.app.month_dd.currentData() or ""
        self.month_checks: list[tuple[tuple[int, int], QCheckBox]] = []
        for yr, mo in months:
            key = f"{yr:04d}-{mo:02d}"
            cb = QCheckBox(f"{calendar.month_name[mo]} {yr}")
            cb.setChecked(key == current_key or len(months) == 1)
            cb.stateChanged.connect(self._update_count)
            self.month_checks.append(((yr, mo), cb))
            scroll_lay.addWidget(cb)
        scroll_lay.addStretch()
        scroll.setWidget(scroll_w)
        root.addWidget(scroll)

        fmt_box = QFrame()
        fmt_box.setStyleSheet(f"QFrame {{ background: {SURFACE}; border: 1px solid {BORDER}; border-radius: 8px; }}")
        fmt_lay = QVBoxLayout(fmt_box)
        fmt_lay.setSpacing(6)
        fmt_title = QLabel("Export Format")
        fmt_title.setStyleSheet(f"font-size: 12px; font-weight: 700; color: {NAVY}; border: none;")
        fmt_lay.addWidget(fmt_title)

        self.rb_separate = QRadioButton("Separate PDF per month (recommended)")
        self.rb_combined = QRadioButton("Combined single multi-month PDF")
        self.rb_separate.setChecked(True)
        fmt_lay.addWidget(self.rb_separate)
        fmt_lay.addWidget(self.rb_combined)

        self.filtered_only_cb = QCheckBox("Export currently filtered employees only")
        self.filtered_only_cb.setEnabled(bool(self.app.search_tf.text().strip()))
        fmt_lay.addWidget(self.filtered_only_cb)
        root.addWidget(fmt_box)

        self.progress_bar = QProgressBar()
        self.progress_bar.setRange(0, 100)
        self.progress_bar.setVisible(False)
        self.progress_lbl = QLabel("")
        self.progress_lbl.setStyleSheet(f"font-size: 12px; color: {MUTED};")
        self.progress_lbl.setVisible(False)
        root.addWidget(self.progress_bar)
        root.addWidget(self.progress_lbl)

        btn_row = QHBoxLayout()
        btn_row.addStretch()
        self.cancel_btn = QPushButton("Cancel")
        self.export_btn = QPushButton("Export PDFs")
        self.export_btn.setStyleSheet(
            f"background: {GREEN}; color: white; font-weight: 600; padding: 8px 16px; border-radius: 6px;"
        )
        btn_row.addWidget(self.cancel_btn)
        btn_row.addWidget(self.export_btn)
        root.addLayout(btn_row)

        btn_all.clicked.connect(lambda: self._select_mode("all"))
        btn_last3.clicked.connect(lambda: self._select_mode("last3"))
        btn_clear.clicked.connect(lambda: self._select_mode("none"))
        self.cancel_btn.clicked.connect(self.reject)
        self.export_btn.clicked.connect(self._start_export)
        self._update_count()

    def _select_mode(self, mode: str) -> None:
        for idx, (_, cb) in enumerate(self.month_checks):
            if mode == "all":
                cb.setChecked(True)
            elif mode == "last3":
                cb.setChecked(idx < 3)
            else:
                cb.setChecked(False)
        self._update_count()

    def _update_count(self) -> None:
        cnt = sum(1 for _, cb in self.month_checks if cb.isChecked())
        self.count_lbl.setText(f"{cnt} of {len(self.month_checks)} selected")
        self.export_btn.setEnabled(cnt > 0)

    def _start_export(self) -> None:
        chosen = [ym for ym, cb in self.month_checks if cb.isChecked()]
        if not chosen:
            return
        chosen_sorted = sorted(chosen)
        export_mode = "combined" if self.rb_combined.isChecked() else "separate"
        emp_codes_filter: set[str] | None = None
        if self.filtered_only_cb.isChecked() and self.app.filtered_employees:
            emp_codes_filter = {emp.emp_code for emp in self.app.filtered_employees}

        self.export_btn.setEnabled(False)
        self.cancel_btn.setEnabled(False)
        self.progress_bar.setVisible(True)
        self.progress_bar.setValue(0)
        self.progress_lbl.setVisible(True)
        self.progress_lbl.setText("Preparing bulk export...")

        def bulk_worker() -> None:
            try:
                total = len(chosen_sorted)
                reports: list[MonthlyReportData] = []
                generated_files: list[Path] = []
                total_pages = 0

                for idx, (yr, mo) in enumerate(chosen_sorted, start=1):
                    pct = int(((idx - 0.5) / total) * 100)
                    msg = f"Loading {calendar.month_name[mo]} {yr} ({idx}/{total})..."
                    self._bridge.call_ui.emit(
                        lambda p=pct, m=msg: (self.progress_bar.setValue(p), self.progress_lbl.setText(m))
                    )
                    report = fetch_monthly_report(yr, mo, self.app.cfg)
                    if export_mode == "separate":
                        subset = (
                            [emp for emp in report.employees if emp.emp_code in emp_codes_filter]
                            if emp_codes_filter is not None
                            else None
                        )
                        if (subset is not None and not subset) or not report.employees:
                            continue
                        fname = f"MonthlyAttendanceSummary_{yr}_{mo:02d}_Attendance_A4_Pages.pdf"
                        dest = EXPORT_DIR / fname
                        pages = export_employee_pdf(report, dest, employees_subset=subset)
                        generated_files.append(dest)
                        total_pages += pages
                    else:
                        reports.append(report)

                if export_mode == "combined":
                    first_y, first_m = chosen_sorted[0]
                    last_y, last_m = chosen_sorted[-1]
                    fname = f"MonthlyAttendanceSummary_Bulk_{first_y}_{first_m:02d}_to_{last_y}_{last_m:02d}.pdf"
                    dest = EXPORT_DIR / fname
                    total_pages = export_combined_months_pdf(reports, dest, emp_codes_filter=emp_codes_filter)
                    generated_files.append(dest)

                if not generated_files:
                    raise ValueError("No employee records matched for the selected months.")

                last_pdf = generated_files[-1]
                file_count = len(generated_files)

                def on_done() -> None:
                    self.app.last_exported_pdf = last_pdf
                    self.app.open_pdf_btn.setVisible(True)
                    self.accept()
                    if export_mode == "combined":
                        self.app._notify(f"Bulk exported {total_pages}-page PDF ({total} months): {last_pdf.name}")
                    else:
                        self.app._notify(f"Bulk exported {file_count} monthly PDFs ({total_pages} total pages) to export/.")

                self._bridge.call_ui.emit(on_done)
            except Exception as exc:
                logger.exception("Bulk PDF export failed")
                err_msg = str(exc)

                def on_err() -> None:
                    self.export_btn.setEnabled(True)
                    self.cancel_btn.setEnabled(True)
                    self.progress_bar.setVisible(False)
                    self.progress_lbl.setVisible(False)
                    self.app._notify(f"Bulk PDF export failed: {err_msg}", is_error=True)

                self._bridge.call_ui.emit(on_err)

        threading.Thread(target=bulk_worker, daemon=True).start()


class AttendanceApp(QMainWindow):
    """Main PyQt6 window for Attendance Register Pro (BioTime PostgreSQL + ZKTeco)."""

    def __init__(self) -> None:
        super().__init__()
        self.cfg = load_db_config()
        self.report: MonthlyReportData | None = None
        self.filtered_employees: list[EmployeeReport] = []
        self.selected_emp_idx: int = 0
        self.active_tab: str = "preview"  # "preview" | "summary" | "raw"
        self.day_filter: str = "all"      # "all" | "present" | "missing" | "absent"
        self.auto_refresh_enabled: bool = False
        self.last_exported_pdf: Path | None = None
        self.terminal_info: dict | None = None
        self.available_months: list[tuple[int, int]] = []

        self._bridge = _Bridge(self)
        self._bridge.call_ui.connect(lambda fn: fn())

        self._configure_window()
        self._build_ui()
        self._load_initial_data()

        self._auto_timer = QTimer(self)
        self._auto_timer.setInterval(60_000)
        self._auto_timer.timeout.connect(self._on_auto_refresh_tick)
        self._auto_timer.start()

    def _run_on_ui(self, fn: Callable[[], None]) -> None:
        self._bridge.call_ui.emit(fn)

    def _configure_window(self) -> None:
        self.setWindowTitle("Attendance Register Pro — Monthly Auto-Calculator")
        self.setMinimumSize(960, 640)
        self.resize(1360, 860)
        self.setStyleSheet(
            f"""
            QMainWindow, QWidget#CentralRoot {{ background: {BG}; color: {TEXT}; font-family: "Segoe UI", Arial; }}
            QFrame#HeaderBar, QFrame#Sidebar, QFrame#Card {{
                background: {CARD}; border: 1px solid {BORDER};
            }}
            QFrame#KpiBox, QFrame#KpiChip, QFrame#StatPill {{
                background: {SURFACE}; border: 1px solid {BORDER}; border-radius: 8px;
            }}
            QLineEdit, QComboBox {{
                background: {CARD}; border: 1px solid {BORDER}; border-radius: 6px;
                padding: 5px 10px; font-size: 13px; color: {TEXT};
            }}
            QPushButton, QToolButton {{
                background: {CARD}; border: 1px solid {BORDER}; border-radius: 7px;
                padding: 6px 12px; font-size: 13px; color: {TEXT}; font-weight: 500;
            }}
            QPushButton:hover, QToolButton:hover {{ background: {SURFACE}; }}
            QTableWidget {{
                background: {CARD}; border: 1px solid {BORDER}; border-radius: 6px;
                gridline-color: {BORDER}; selection-background-color: #E0ECFF; selection-color: {TEXT};
            }}
            QHeaderView::section {{
                background: {SURFACE}; color: {TEXT}; font-weight: 700; font-size: 12px;
                border: none; border-bottom: 1px solid {BORDER}; padding: 8px;
            }}
            """
        )

    def _notify(self, message: str, is_error: bool = False) -> None:
        sb = self.statusBar()
        sb.setStyleSheet(
            f"QStatusBar {{ background: {RED if is_error else NAVY}; color: white; font-weight: 600; padding: 4px 12px; }}"
        )
        sb.showMessage(message, 5000)

    def _build_ui(self) -> None:
        central = QWidget()
        central.setObjectName("CentralRoot")
        self.setCentralWidget(central)
        outer = QVBoxLayout(central)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.setSpacing(0)

        header = QFrame()
        header.setObjectName("HeaderBar")
        header_lay = QHBoxLayout(header)
        header_lay.setContentsMargins(16, 10, 16, 10)
        header_lay.setSpacing(10)

        icon_box = QLabel("📅")
        icon_box.setFixedSize(36, 36)
        icon_box.setAlignment(Qt.AlignmentFlag.AlignCenter)
        icon_box.setStyleSheet(f"background: {NAVY}; color: white; border-radius: 8px; font-size: 17px;")
        header_lay.addWidget(icon_box)

        title_col = QVBoxLayout()
        title_col.setSpacing(1)
        t_lbl = QLabel(APP_NAME)
        t_lbl.setStyleSheet(f"font-size: 15px; font-weight: 700; color: {TEXT};")
        s_lbl = QLabel("Direct BioTime DB Auto-Calculation & A4 PDF Preview")
        s_lbl.setStyleSheet(f"font-size: 11px; color: {MUTED};")
        title_col.addWidget(t_lbl)
        title_col.addWidget(s_lbl)
        header_lay.addLayout(title_col)

        self.status_badge = QLabel("● Connected")
        self.status_badge.setStyleSheet(
            f"background: {GREEN_BG}; color: {TEXT}; border: 1px solid #A7F3D0; "
            "border-radius: 14px; padding: 4px 10px; font-size: 12px; font-weight: 600;"
        )
        self.terminal_badge = QLabel("Device: --")
        self.terminal_badge.setStyleSheet(
            f"background: {SURFACE}; color: {TEXT}; border: 1px solid {BORDER}; "
            "border-radius: 14px; padding: 4px 10px; font-size: 12px; font-weight: 500;"
        )
        header_lay.addWidget(self.status_badge)
        header_lay.addWidget(self.terminal_badge)
        header_lay.addStretch()

        self.month_dd = QComboBox()
        self.month_dd.setFixedWidth(175)
        self.month_dd.currentIndexChanged.connect(self._on_month_change)
        header_lay.addWidget(self.month_dd)

        self.search_tf = QLineEdit()
        self.search_tf.setPlaceholderText("Filter employee...")
        self.search_tf.setFixedWidth(190)
        self.search_tf.textChanged.connect(self._on_search_change)
        header_lay.addWidget(self.search_tf)

        self.sync_btn = QPushButton("Sync Device")
        self.sync_btn.setStyleSheet(f"background: {CARD}; color: {NAVY}; border: 1px solid {BORDER}; font-weight: 600;")
        self.sync_btn.clicked.connect(self._on_sync_device)
        header_lay.addWidget(self.sync_btn)

        self.refresh_btn = QPushButton("Recalculate")
        self.refresh_btn.setStyleSheet(f"background: {BLUE}; color: white; border: none; font-weight: 600;")
        self.refresh_btn.clicked.connect(self._on_refresh)
        header_lay.addWidget(self.refresh_btn)

        self.export_btn = QToolButton()
        self.export_btn.setText("Export ▾")
        self.export_btn.setPopupMode(QToolButton.ToolButtonPopupMode.InstantPopup)
        self.export_btn.setStyleSheet(f"background: {GREEN}; color: white; border: none; font-weight: 600; padding: 6px 14px;")
        export_menu = QMenu(self)
        export_menu.addAction("Export All Staff PDF (This Month)", self._on_export_pdf)
        export_menu.addAction("Export Current Employee PDF", self._on_export_single_pdf)
        export_menu.addAction("Bulk Export Months PDF...", self._on_open_bulk_pdf_dialog)
        export_menu.addSeparator()
        export_menu.addAction("Export CSV (This Month)", self._on_export_csv)
        self.export_btn.setMenu(export_menu)
        header_lay.addWidget(self.export_btn)

        self.open_pdf_btn = QPushButton("Open Last PDF")
        self.open_pdf_btn.setStyleSheet(f"background: {CARD}; color: {BLUE}; border: 1px solid {BLUE}; font-weight: 600;")
        self.open_pdf_btn.setVisible(False)
        self.open_pdf_btn.clicked.connect(self._on_open_last_pdf)
        header_lay.addWidget(self.open_pdf_btn)

        self.open_folder_btn = QPushButton("📁")
        self.open_folder_btn.setToolTip("Open Export Folder")
        self.open_folder_btn.clicked.connect(self._on_open_export_folder)
        header_lay.addWidget(self.open_folder_btn)

        self.auto_sync_sw = QCheckBox("Auto (60s)")
        self.auto_sync_sw.stateChanged.connect(self._on_toggle_auto_refresh)
        header_lay.addWidget(self.auto_sync_sw)

        outer.addWidget(header)

        body = QHBoxLayout()
        body.setContentsMargins(0, 0, 0, 0)
        body.setSpacing(0)

        sidebar = QFrame()
        sidebar.setObjectName("Sidebar")
        sidebar.setFixedWidth(290)
        sb_lay = QVBoxLayout(sidebar)
        sb_lay.setContentsMargins(14, 14, 14, 14)
        sb_lay.setSpacing(10)

        self.kpi_box = QFrame()
        self.kpi_box.setObjectName("KpiBox")
        self.kpi_lay = QVBoxLayout(self.kpi_box)
        self.kpi_lay.setContentsMargins(10, 10, 10, 10)
        self.kpi_lay.setSpacing(8)
        sb_lay.addWidget(self.kpi_box)

        emp_hdr = QHBoxLayout()
        h1 = QLabel("EMPLOYEES")
        h1.setStyleSheet(f"font-size: 11px; font-weight: 700; color: {MUTED};")
        h2 = QLabel("Click to preview")
        h2.setStyleSheet(f"font-size: 11px; color: {MUTED};")
        emp_hdr.addWidget(h1)
        emp_hdr.addStretch()
        emp_hdr.addWidget(h2)
        sb_lay.addLayout(emp_hdr)

        self.emp_list = QListWidget()
        self.emp_list.setStyleSheet(
            f"""
            QListWidget {{ border: none; background: transparent; outline: none; }}
            QListWidget::item {{
                background: {SURFACE}; border: 1px solid {BORDER}; border-radius: 8px;
                padding: 8px 10px; margin-bottom: 5px; color: {TEXT};
            }}
            QListWidget::item:selected {{
                background: {NAVY}; border-color: {NAVY}; color: white;
            }}
            """
        )
        self.emp_list.currentRowChanged.connect(self._on_emp_row_changed)
        sb_lay.addWidget(self.emp_list, 1)
        body.addWidget(sidebar)

        right = QWidget()
        right_lay = QVBoxLayout(right)
        right_lay.setContentsMargins(18, 12, 18, 14)
        right_lay.setSpacing(10)

        toolbar = QHBoxLayout()
        self.tab_buttons: dict[str, QPushButton] = {}
        for key, label in (
            ("preview", "A4 Register Preview"),
            ("summary", "Monthly Summary (All)"),
            ("raw", "Raw Device Punches"),
        ):
            btn = QPushButton(label)
            btn.clicked.connect(lambda _=False, k=key: self._switch_tab(k))
            self.tab_buttons[key] = btn
            toolbar.addWidget(btn)

        toolbar.addStretch()
        self.filter_buttons: dict[str, QPushButton] = {}
        for key, label in (
            ("all", "All Days"),
            ("present", "Present"),
            ("missing", "Missing Punch"),
            ("absent", "Absent"),
        ):
            btn = QPushButton(label)
            btn.clicked.connect(lambda _=False, k=key: self._set_day_filter(k))
            self.filter_buttons[key] = btn
            toolbar.addWidget(btn)

        toolbar.addSpacing(10)
        self.prev_emp_btn = QPushButton("◀")
        self.prev_emp_btn.setToolTip("Previous Employee")
        self.prev_emp_btn.setFixedWidth(34)
        self.prev_emp_btn.clicked.connect(self._on_prev_emp)
        self.emp_counter_lbl = QLabel("Employee 0 of 0")
        self.emp_counter_lbl.setStyleSheet(f"font-size: 12px; font-weight: 600; color: {MUTED};")
        self.next_emp_btn = QPushButton("▶")
        self.next_emp_btn.setToolTip("Next Employee")
        self.next_emp_btn.setFixedWidth(34)
        self.next_emp_btn.clicked.connect(self._on_next_emp)
        toolbar.addWidget(self.prev_emp_btn)
        toolbar.addWidget(self.emp_counter_lbl)
        toolbar.addWidget(self.next_emp_btn)
        right_lay.addLayout(toolbar)

        self.stack = QStackedWidget()
        self.preview_page = self._create_preview_page()
        self.summary_page = self._create_summary_page()
        self.raw_page = self._create_raw_page()
        self.stack.addWidget(self.preview_page)
        self.stack.addWidget(self.summary_page)
        self.stack.addWidget(self.raw_page)
        right_lay.addWidget(self.stack, 1)

        body.addWidget(right, 1)
        outer.addLayout(body, 1)

        self._refresh_tab_styles()
        self._refresh_filter_styles()

    def _create_preview_page(self) -> QWidget:
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.Shape.NoFrame)
        card = QFrame()
        card.setObjectName("Card")
        card.setStyleSheet(f"QFrame#Card {{ background: {CARD}; border: 1px solid {BORDER}; border-radius: 10px; }}")
        lay = QVBoxLayout(card)
        lay.setContentsMargins(22, 20, 22, 18)
        lay.setSpacing(12)

        banner = QFrame()
        banner.setStyleSheet(f"background: {NAVY}; border-radius: 8px;")
        b_lay = QHBoxLayout(banner)
        b_lay.setContentsMargins(16, 10, 16, 10)
        left_b = QVBoxLayout()
        t = QLabel("MONTHLY ATTENDANCE REGISTER")
        t.setStyleSheet("color: white; font-size: 16px; font-weight: 700;")
        self.prev_period_lbl = QLabel("Period: --")
        self.prev_period_lbl.setStyleSheet("color: #DBEAFE; font-size: 11px;")
        left_b.addWidget(t)
        left_b.addWidget(self.prev_period_lbl)
        b_lay.addLayout(left_b)
        b_lay.addStretch()
        self.prev_days_lbl = QLabel("")
        self.prev_days_lbl.setStyleSheet("color: #BFDBFE; font-size: 11px;")
        b_lay.addWidget(self.prev_days_lbl)
        lay.addWidget(banner)

        self.prev_emp_name = QLabel("No employee selected")
        self.prev_emp_name.setStyleSheet(f"font-size: 20px; font-weight: 700; color: {TEXT};")
        lay.addWidget(self.prev_emp_name)

        meta_row = QHBoxLayout()
        self.prev_emp_code = QLabel("Employee Code: --")
        self.prev_emp_code.setStyleSheet(f"font-size: 12px; color: {MUTED};")
        self.prev_emp_idx_lbl = QLabel("")
        self.prev_emp_idx_lbl.setStyleSheet(f"font-size: 12px; color: {MUTED};")
        meta_row.addWidget(self.prev_emp_code)
        meta_row.addStretch()
        meta_row.addWidget(self.prev_emp_idx_lbl)
        lay.addLayout(meta_row)

        self.stats_row = QHBoxLayout()
        self.stats_row.setSpacing(10)
        lay.addLayout(self.stats_row)

        self.preview_table = QTableWidget(0, 4)
        self.preview_table.setHorizontalHeaderLabels(["DATE", "WEEKDAY", "TIME IN", "TIME OUT"])
        self.preview_table.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        self.preview_table.verticalHeader().setVisible(False)
        self.preview_table.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.preview_table.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.preview_table.setMinimumHeight(460)
        lay.addWidget(self.preview_table)

        foot = QHBoxLayout()
        self.prev_source_lbl = QLabel("")
        self.prev_source_lbl.setStyleSheet(f"font-size: 10.5px; color: {MUTED};")
        self.prev_page_lbl = QLabel("")
        self.prev_page_lbl.setStyleSheet(f"font-size: 10.5px; color: {MUTED};")
        foot.addWidget(self.prev_source_lbl)
        foot.addStretch()
        foot.addWidget(self.prev_page_lbl)
        lay.addLayout(foot)

        scroll.setWidget(card)
        return scroll

    def _create_summary_page(self) -> QWidget:
        card = QFrame()
        card.setObjectName("Card")
        card.setStyleSheet(f"QFrame#Card {{ background: {CARD}; border: 1px solid {BORDER}; border-radius: 10px; }}")
        lay = QVBoxLayout(card)
        lay.setContentsMargins(18, 16, 18, 16)
        lay.setSpacing(10)

        hdr = QHBoxLayout()
        self.summary_title_lbl = QLabel("Monthly Summary")
        self.summary_title_lbl.setStyleSheet(f"font-size: 16px; font-weight: 700; color: {NAVY};")
        hint = QLabel("Click any employee row to open A4 preview")
        hint.setStyleSheet(f"font-size: 12px; color: {MUTED};")
        hdr.addWidget(self.summary_title_lbl)
        hdr.addStretch()
        hdr.addWidget(hint)
        lay.addLayout(hdr)

        self.summary_table = QTableWidget(0, 6)
        self.summary_table.setHorizontalHeaderLabels(
            ["Code", "Employee", "Present Days", "Complete (IN+OUT)", "Single Punch", "Absent Days"]
        )
        self.summary_table.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        self.summary_table.verticalHeader().setVisible(False)
        self.summary_table.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.summary_table.setSelectionBehavior(QTableWidget.SelectionBehavior.SelectRows)
        self.summary_table.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.summary_table.cellClicked.connect(lambda r, _c: self._jump_to_preview(r))
        lay.addWidget(self.summary_table, 1)
        return card

    def _create_raw_page(self) -> QWidget:
        card = QFrame()
        card.setObjectName("Card")
        card.setStyleSheet(f"QFrame#Card {{ background: {CARD}; border: 1px solid {BORDER}; border-radius: 10px; }}")
        lay = QVBoxLayout(card)
        lay.setContentsMargins(18, 16, 18, 16)
        lay.setSpacing(10)

        self.raw_title_lbl = QLabel("Raw Device Punches")
        self.raw_title_lbl.setStyleSheet(f"font-size: 15px; font-weight: 700; color: {NAVY};")
        lay.addWidget(self.raw_title_lbl)

        self.raw_table = QTableWidget(0, 5)
        self.raw_table.setHorizontalHeaderLabels(["Date", "Day", "Punch Time", "Terminal SN", "Synced At"])
        self.raw_table.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        self.raw_table.verticalHeader().setVisible(False)
        self.raw_table.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.raw_table.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        lay.addWidget(self.raw_table, 1)
        return card

    def _refresh_tab_styles(self) -> None:
        idx_map = {"preview": 0, "summary": 1, "raw": 2}
        self.stack.setCurrentIndex(idx_map.get(self.active_tab, 0))
        for k, btn in self.tab_buttons.items():
            active = k == self.active_tab
            btn.setStyleSheet(
                f"background: {NAVY if active else CARD}; color: {'white' if active else TEXT}; "
                f"border: 1px solid {NAVY if active else BORDER}; font-weight: 600; border-radius: 7px; padding: 6px 12px;"
            )
        show_filters = self.active_tab == "preview"
        for b in self.filter_buttons.values():
            b.setVisible(show_filters)

    def _refresh_filter_styles(self) -> None:
        for k, btn in self.filter_buttons.items():
            active = k == self.day_filter
            btn.setStyleSheet(
                f"background: {BLUE if active else SURFACE}; color: {'white' if active else TEXT}; "
                f"border: 1px solid {BLUE if active else BORDER}; border-radius: 14px; padding: 4px 10px; font-size: 12px;"
            )

    def _switch_tab(self, tab_key: str) -> None:
        self.active_tab = tab_key
        self._refresh_tab_styles()
        self._render_main_body()

    def _set_day_filter(self, filter_key: str) -> None:
        self.day_filter = filter_key
        self._refresh_filter_styles()
        self._render_main_body()

    def _refresh_month_options(self, months: list[tuple[int, int]]) -> None:
        self.available_months = list(months)
        prev_val = self.month_dd.currentData()
        self.month_dd.blockSignals(True)
        self.month_dd.clear()
        for yr, mo in months:
            self.month_dd.addItem(f"{calendar.month_name[mo]} {yr}", f"{yr:04d}-{mo:02d}")
        if prev_val:
            idx = self.month_dd.findData(prev_val)
            if idx >= 0:
                self.month_dd.setCurrentIndex(idx)
        elif months:
            self.month_dd.setCurrentIndex(0)
        self.month_dd.blockSignals(False)

    def _load_initial_data(self) -> None:
        try:
            self.terminal_info = get_terminal_info(self.cfg)
            if self.terminal_info:
                self.terminal_badge.setText(
                    f"{self.terminal_info.get('alias') or 'Device'} ({self.terminal_info.get('ip_address') or '--'})"
                )
            months = get_available_months(self.cfg)
            self._refresh_month_options(months)
            if months:
                yr, mo = months[0]
                self._load_month(yr, mo)
            self._set_status(True, "Connected")
        except (psycopg.Error, OSError, ValueError) as exc:
            logger.exception("Initial load failed")
            self._set_status(False, "DB Error")
            self._notify(f"Database connection error: {exc}", is_error=True)

    def _set_status(self, ok: bool, label: str) -> None:
        self.status_badge.setText(f"● {label}")
        self.status_badge.setStyleSheet(
            f"background: {GREEN_BG if ok else RED_BG}; color: {TEXT}; "
            f"border: 1px solid {'#A7F3D0' if ok else '#FECACA'}; "
            "border-radius: 14px; padding: 4px 10px; font-size: 12px; font-weight: 600;"
        )

    def _load_month(self, year: int, month: int) -> None:
        self.report = fetch_monthly_report(year, month, self.cfg)
        self._apply_filter()
        self._render_all()

    def _apply_filter(self) -> None:
        if not self.report:
            self.filtered_employees = []
            self.selected_emp_idx = 0
            return
        q = self.search_tf.text().strip().lower()
        if q:
            self.filtered_employees = [
                e for e in self.report.employees if q in e.name.lower() or q in e.emp_code.lower()
            ]
        else:
            self.filtered_employees = list(self.report.employees)
        if self.selected_emp_idx >= len(self.filtered_employees):
            self.selected_emp_idx = max(0, len(self.filtered_employees) - 1)

    def _render_all(self) -> None:
        self._render_sidebar()
        self._render_main_body()

    def _render_sidebar(self) -> None:
        while self.kpi_lay.count():
            item = self.kpi_lay.takeAt(0)
            if item.widget():
                item.widget().deleteLater()
            elif item.layout():
                while item.layout().count():
                    sub = item.layout().takeAt(0)
                    if sub.widget():
                        sub.widget().deleteLater()

        self.emp_list.blockSignals(True)
        self.emp_list.clear()

        if not self.report:
            self.emp_list.blockSignals(False)
            return

        emps = self.report.employees
        hdr = QHBoxLayout()
        m_lbl = QLabel(f"{calendar.month_name[self.report.month]} {self.report.year}")
        m_lbl.setStyleSheet(f"font-size: 13px; font-weight: 700; color: {NAVY}; border: none; background: transparent;")
        s_lbl = QLabel(f"{len(emps)} Staff")
        s_lbl.setStyleSheet(f"font-size: 12px; font-weight: 600; color: {BLUE}; border: none; background: transparent;")
        hdr.addWidget(m_lbl)
        hdr.addStretch()
        hdr.addWidget(s_lbl)
        self.kpi_lay.addLayout(hdr)

        chips = QHBoxLayout()
        chips.setSpacing(6)
        chips.addWidget(_make_kpi_chip("Present", str(sum(e.present_days for e in emps)), BLUE))
        chips.addWidget(_make_kpi_chip("Complete", str(sum(e.complete_days for e in emps)), GREEN))
        chips.addWidget(_make_kpi_chip("1-Punch", str(sum(e.single_punch_days for e in emps)), AMBER_TEXT))
        self.kpi_lay.addLayout(chips)

        for emp in self.filtered_employees:
            item = QListWidgetItem(
                f"{emp.name}  ({emp.present_days}d)\nCode: {emp.emp_code} | {emp.complete_days} full • {emp.single_punch_days} single"
            )
            self.emp_list.addItem(item)
        if self.filtered_employees:
            self.emp_list.setCurrentRow(self.selected_emp_idx)
        self.emp_list.blockSignals(False)

    def _on_emp_row_changed(self, row: int) -> None:
        if 0 <= row < len(self.filtered_employees):
            self.selected_emp_idx = row
            self._render_main_body()

    def _filter_days(self, days: list[DayRecord]) -> list[DayRecord]:
        if self.day_filter == "present":
            return [d for d in days if d.is_present]
        if self.day_filter == "missing":
            return [d for d in days if d.is_missing]
        if self.day_filter == "absent":
            return [d for d in days if not d.is_present]
        return days

    def _render_main_body(self) -> None:
        total = len(self.filtered_employees)
        if total == 0 or not self.report:
            self.emp_counter_lbl.setText("Employee 0 of 0")
            self.preview_table.setRowCount(0)
            self.summary_table.setRowCount(0)
            self.raw_table.setRowCount(0)
            return

        emp = self.filtered_employees[self.selected_emp_idx]
        self.emp_counter_lbl.setText(f"Employee {self.selected_emp_idx + 1} of {total}")

        if self.active_tab == "preview":
            self._populate_a4_preview(emp, self.selected_emp_idx + 1, total)
        elif self.active_tab == "summary":
            self._populate_summary_table()
        else:
            self._populate_raw_punches(emp)

    def _populate_a4_preview(self, emp: EmployeeReport, idx: int, total: int) -> None:
        assert self.report is not None
        visible_days = self._filter_days(emp.days)
        self.prev_period_lbl.setText(f"Period: {self.report.period_start:%d-%m-%y} to {self.report.period_end:%d-%m-%y}")
        self.prev_days_lbl.setText(f"Showing {len(visible_days)} of {len(emp.days)} days")
        self.prev_emp_name.setText(emp.name)
        self.prev_emp_code.setText(f"Employee Code: {emp.emp_code}")
        self.prev_emp_idx_lbl.setText(f"Employee {idx} of {total}")
        self.prev_source_lbl.setText(f"Source: {self.report.source_label}")
        self.prev_page_lbl.setText(f"Page {idx} of {total}")

        while self.stats_row.count():
            w = self.stats_row.takeAt(0).widget()
            if w:
                w.deleteLater()
        for lbl, val, col in (
            ("Present Days", str(emp.present_days), BLUE),
            ("Complete (IN+OUT)", str(emp.complete_days), GREEN),
            ("Single Punch", str(emp.single_punch_days), AMBER_TEXT),
            ("Absent Days", str(emp.absent_days), RED),
        ):
            self.stats_row.addWidget(_make_kpi_chip(lbl, val, col))

        self.preview_table.setRowCount(len(visible_days))
        for r_idx, d in enumerate(visible_days):
            row_bg = QColor(AMBER_FILL if d.is_missing else (CARD if r_idx % 2 == 0 else STRIPE))
            vals = [d.date_str, d.weekday, d.time_in, d.time_out]
            for c_idx, val in enumerate(vals):
                it = QTableWidgetItem(val)
                it.setTextAlignment(Qt.AlignmentFlag.AlignCenter)
                it.setBackground(row_bg)
                if c_idx in (2, 3) and val == "-":
                    it.setForeground(QColor(AMBER_TEXT))
                self.preview_table.setItem(r_idx, c_idx, it)

    def _populate_summary_table(self) -> None:
        assert self.report is not None
        self.summary_title_lbl.setText(
            f"Monthly Summary — {calendar.month_name[self.report.month]} {self.report.year}"
        )
        self.summary_table.setRowCount(len(self.filtered_employees))
        for r_idx, emp in enumerate(self.filtered_employees):
            cols = [
                (emp.emp_code, TEXT),
                (emp.name, NAVY),
                (str(emp.present_days), BLUE),
                (str(emp.complete_days), GREEN),
                (str(emp.single_punch_days), AMBER_TEXT),
                (str(emp.absent_days), RED),
            ]
            for c_idx, (val, col) in enumerate(cols):
                it = QTableWidgetItem(val)
                it.setForeground(QColor(col))
                if c_idx >= 2:
                    it.setTextAlignment(Qt.AlignmentFlag.AlignCenter)
                self.summary_table.setItem(r_idx, c_idx, it)

    def _jump_to_preview(self, idx: int) -> None:
        if 0 <= idx < len(self.filtered_employees):
            self.selected_emp_idx = idx
            self.emp_list.setCurrentRow(idx)
            self._switch_tab("preview")

    def _populate_raw_punches(self, emp: EmployeeReport) -> None:
        assert self.report is not None
        try:
            raw = fetch_raw_punches(emp.emp_code, self.report.year, self.report.month, self.cfg)
        except (psycopg.Error, OSError, ValueError) as exc:
            self.raw_title_lbl.setText(f"Failed to load raw punches: {exc}")
            self.raw_table.setRowCount(0)
            return

        self.raw_title_lbl.setText(
            f"Raw Device Punches — {emp.name} (Code: {emp.emp_code}) • {len(raw)} punches"
        )
        self.raw_table.setRowCount(len(raw))
        for r_idx, (punch_dt, sn, up) in enumerate(raw):
            for c_idx, val in enumerate(
                [punch_dt.strftime("%d-%m-%Y"), punch_dt.strftime("%a"), punch_dt.strftime("%H:%M:%S"), sn, up]
            ):
                it = QTableWidgetItem(val)
                if c_idx < 3:
                    it.setTextAlignment(Qt.AlignmentFlag.AlignCenter)
                self.raw_table.setItem(r_idx, c_idx, it)

    def _on_auto_refresh_tick(self) -> None:
        if not self.auto_refresh_enabled:
            return
        val = self.month_dd.currentData()
        if not val or "-" not in val:
            return

        def worker() -> None:
            try:
                yr, mo = map(int, val.split("-"))
                report = fetch_monthly_report(yr, mo, self.cfg)
                self._run_on_ui(lambda r=report: self._apply_live_report(r))
            except (psycopg.Error, OSError, ValueError, TypeError) as exc:
                logger.debug("Auto-refresh skipped: %s", exc)

        threading.Thread(target=worker, daemon=True).start()

    def _apply_live_report(self, report: MonthlyReportData) -> None:
        self.report = report
        self._apply_filter()
        self._render_all()

    def _on_toggle_auto_refresh(self) -> None:
        self.auto_refresh_enabled = self.auto_sync_sw.isChecked()
        state_lbl = "enabled (every 60s)" if self.auto_refresh_enabled else "disabled"
        self._notify(f"Auto-refresh {state_lbl}.")

    def _on_month_change(self) -> None:
        val = self.month_dd.currentData()
        if not val or "-" not in val:
            return
        try:
            yr, mo = map(int, val.split("-"))
            self._load_month(yr, mo)
        except (psycopg.Error, OSError, ValueError) as exc:
            self._notify(f"Failed to load month: {exc}", is_error=True)

    def _on_search_change(self) -> None:
        self._apply_filter()
        self._render_all()

    def _on_prev_emp(self) -> None:
        if self.filtered_employees and self.selected_emp_idx > 0:
            self.selected_emp_idx -= 1
            self._render_all()

    def _on_next_emp(self) -> None:
        if self.filtered_employees and self.selected_emp_idx < len(self.filtered_employees) - 1:
            self.selected_emp_idx += 1
            self._render_all()

    def _on_refresh(self) -> None:
        self._on_month_change()
        self._notify("Attendance recalculated from live BioTime database.")

    def _on_sync_device(self) -> None:
        self.sync_btn.setEnabled(False)
        self.sync_btn.setText("Syncing...")
        selected = self.month_dd.currentData()

        def worker() -> None:
            try:
                total_dev, inserted, dev_ip = sync_from_device(self.cfg)
                months = get_available_months(self.cfg)
                report: MonthlyReportData | None = None
                if selected and "-" in selected:
                    yr, mo = map(int, selected.split("-"))
                    report = fetch_monthly_report(yr, mo, self.cfg)

                def on_success() -> None:
                    self._refresh_month_options(months)
                    if report is not None:
                        self.report = report
                        self._apply_filter()
                        self._render_all()
                    self.sync_btn.setEnabled(True)
                    self.sync_btn.setText("Sync Device")
                    self._notify(
                        f"Synced with {dev_ip}: {total_dev} total logs on device, {inserted} new punches imported."
                    )

                self._run_on_ui(on_success)
            except Exception as exc:
                logger.exception("Device sync failed")
                err_msg = str(exc)

                def on_error() -> None:
                    self.sync_btn.setEnabled(True)
                    self.sync_btn.setText("Sync Device")
                    self._notify(f"Device sync error: {err_msg}", is_error=True)

                self._run_on_ui(on_error)

        threading.Thread(target=worker, daemon=True).start()

    def _on_export_pdf(self) -> None:
        if not self.report:
            return
        filename = f"MonthlyAttendanceSummary_{self.report.year}_{self.report.month:02d}_Attendance_A4_Pages.pdf"
        dest = EXPORT_DIR / filename
        try:
            pages = export_employee_pdf(self.report, dest)
            self.last_exported_pdf = dest
            self.open_pdf_btn.setVisible(True)
            self._notify(f"Exported {pages}-page A4 PDF: {dest.name}")
        except (OSError, RuntimeError, ValueError) as exc:
            self._notify(f"PDF export failed: {exc}", is_error=True)

    def _on_export_single_pdf(self) -> None:
        if not self.report or not self.filtered_employees:
            return
        emp = self.filtered_employees[self.selected_emp_idx]
        safe_name = "".join(ch if ch.isalnum() or ch in ("-", "_") else "_" for ch in emp.name).strip("_") or "Employee"
        filename = f"Attendance_{self.report.year}_{self.report.month:02d}_{emp.emp_code}_{safe_name}.pdf"
        dest = EXPORT_DIR / filename
        try:
            export_employee_pdf(self.report, dest, employees_subset=[emp])
            self.last_exported_pdf = dest
            self.open_pdf_btn.setVisible(True)
            self._notify(f"Exported PDF for {emp.name}: {dest.name}")
        except (OSError, RuntimeError, ValueError) as exc:
            self._notify(f"Single PDF export failed: {exc}", is_error=True)

    def _on_open_bulk_pdf_dialog(self) -> None:
        months = list(self.available_months)
        if not months:
            try:
                months = get_available_months(self.cfg)
                self._refresh_month_options(months)
            except (psycopg.Error, OSError, ValueError) as exc:
                self._notify(f"Could not load available months: {exc}", is_error=True)
                return
        if not months:
            self._notify("No months available to export.", is_error=True)
            return
        dlg = BulkExportDialog(self, months)
        dlg.exec()

    def _on_export_csv(self) -> None:
        if not self.report:
            return
        filename = f"MonthlyAttendanceSummary_{self.report.year}_{self.report.month:02d}_Attendance_Employee_Sections.csv"
        dest = EXPORT_DIR / filename
        try:
            rows = export_employee_csv(self.report, dest)
            self._notify(f"Exported CSV ({rows} daily rows): {dest.name}")
        except (OSError, RuntimeError, ValueError) as exc:
            self._notify(f"CSV export failed: {exc}", is_error=True)

    def _on_open_last_pdf(self) -> None:
        if self.last_exported_pdf and self.last_exported_pdf.exists():
            try:
                os.startfile(str(self.last_exported_pdf))
            except OSError as exc:
                self._notify(f"Could not open PDF: {exc}", is_error=True)

    def _on_open_export_folder(self) -> None:
        try:
            EXPORT_DIR.mkdir(parents=True, exist_ok=True)
            os.startfile(str(EXPORT_DIR))
        except OSError as exc:
            self._notify(f"Could not open export folder: {exc}", is_error=True)


def main() -> int:
    app = QApplication.instance() or QApplication(sys.argv)
    win = AttendanceApp()
    win.showMaximized()
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main())
