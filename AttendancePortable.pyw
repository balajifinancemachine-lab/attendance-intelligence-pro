"""
Attendance Register Pro — Portable Edition (All-Inclusive)
----------------------------------------------------------
100% standalone, zero-server-setup Python application for ANY Windows PC:
  - Auto-installs required packages (PyQt6, reportlab) on first run if missing
  - Auto-detects ZKTeco attendance devices on the local LAN (TCP:4370)
  - Pulls employees & all attendance logs directly from the device(s)
  - Stores data locally in SQLite (WAL mode) — no BioTime/PostgreSQL needed
  - Full-width responsive PyQt6 GUI with live A4 Register Preview (DATE, WEEKDAY, TIME IN, TIME OUT)
  - Exports 1-page-per-employee A4 portrait PDFs and Employee-Sections CSVs
"""

from __future__ import annotations

import calendar
import configparser
import csv
import ctypes
import importlib
import ipaddress
import logging
from logging.handlers import RotatingFileHandler
import os
import re
import socket
import sqlite3
import struct
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from pathlib import Path

BASE_DIR = Path(__file__).resolve().parent
LOG_PATH = BASE_DIR / "attendance_portable.log"

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(message)s",
    handlers=[RotatingFileHandler(LOG_PATH, maxBytes=512 * 1024, backupCount=1, encoding="utf-8")],
)
logger = logging.getLogger(__name__)


def _show_fatal_error(title: str, message: str) -> None:
    """Display a native Windows error dialog (works even under pythonw.exe)."""
    logger.error("%s: %s", title, message)
    try:
        ctypes.windll.user32.MessageBoxW(None, message, title, 0x10)
    except Exception:
        print(f"{title}: {message}", file=sys.stderr)


def _pip_install(packages: list[str]) -> None:
    """Install or upgrade pip packages without --user, showing a progress window if possible."""
    creation_flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)

    def _run_pip() -> tuple[int, str]:
        try:
            subprocess.run(
                [sys.executable, "-m", "pip", "--version"],
                check=True,
                capture_output=True,
                creationflags=creation_flags,
            )
        except (subprocess.CalledProcessError, FileNotFoundError):
            subprocess.run(
                [sys.executable, "-m", "ensurepip", "--upgrade"],
                check=False,
                capture_output=True,
                creationflags=creation_flags,
            )
        proc = subprocess.run(
            [
                sys.executable,
                "-m",
                "pip",
                "install",
                "--upgrade",
                "--no-warn-script-location",
                *packages,
            ],
            capture_output=True,
            text=True,
            creationflags=creation_flags,
        )
        output = (proc.stderr or proc.stdout or "").strip()
        return proc.returncode, output

    code, err = _run_pip()

    if code != 0:
        _show_fatal_error(
            "Setup Failed",
            "Could not automatically install required Python packages.\n\n"
            f"Packages: {', '.join(packages)}\n"
            f"Details:\n{err[-600:] if err else 'Unknown pip error'}\n\n"
            "Please check your internet connection and try again.",
        )
        sys.exit(1)
    importlib.invalidate_caches()


def _ensure_dependencies() -> None:
    """Auto-install PyQt6>=6.6.0 and reportlab>=3.6.0 on any fresh PC if missing."""
    to_install: list[str] = []
    try:
        importlib.import_module("PyQt6.QtWidgets")
    except ImportError:
        to_install.append("PyQt6>=6.6.0")

    try:
        importlib.import_module("reportlab")
    except ImportError:
        to_install.append("reportlab>=3.6.0")

    if Path(r"C:\easytime\attsite.ini").exists():
        try:
            importlib.import_module("psycopg")
        except ImportError:
            to_install.append("psycopg[binary]>=3.1.0")

    if to_install:
        logger.info("Auto-installing missing dependencies: %s", to_install)
        _pip_install(to_install)


_ensure_dependencies()

from PyQt6.QtCore import QObject, Qt, QTimer, pyqtSignal
from PyQt6.QtGui import QColor
from PyQt6.QtWidgets import (
    QApplication,
    QCheckBox,
    QComboBox,
    QFrame,
    QHBoxLayout,
    QHeaderView,
    QLabel,
    QLineEdit,
    QListWidget,
    QListWidgetItem,
    QMainWindow,
    QPushButton,
    QScrollArea,
    QStackedWidget,
    QTableWidget,
    QTableWidgetItem,
    QVBoxLayout,
    QWidget,
)
from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.pdfgen import canvas as pdf_canvas

APP_NAME = "Attendance Register Pro (Portable)"
DB_PATH = BASE_DIR / "attendance_portable.db"
EXPORT_DIR = BASE_DIR / "export"
EASYTIME_INI_PATH = Path(r"C:\easytime\attsite.ini")
_PDF_FONTS_CACHE: tuple[str, str] | None = None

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
# Data Models
# =============================================================================


@dataclass
class DayRecord:
    day_date: date
    date_str: str
    weekday: str
    time_in: str
    time_out: str
    punch_count: int
    raw_times: list[str] = field(default_factory=list)
    work_minutes: int = 0

    @property
    def is_present(self) -> bool:
        return self.punch_count > 0

    @property
    def is_missing(self) -> bool:
        return self.time_in == "-" or self.time_out == "-"

    @property
    def work_hours_str(self) -> str:
        if self.work_minutes <= 0:
            return "-"
        return f"{self.work_minutes // 60}h {self.work_minutes % 60:02d}m"


@dataclass
class EmployeeReport:
    emp_code: str
    name: str
    days: list[DayRecord]
    present_days: int
    complete_days: int
    single_punch_days: int
    absent_days: int
    total_work_minutes: int = 0

    @property
    def total_work_str(self) -> str:
        return f"{self.total_work_minutes // 60}h {self.total_work_minutes % 60:02d}m"


@dataclass
class MonthlyReportData:
    year: int
    month: int
    period_start: date
    period_end: date
    employees: list[EmployeeReport]
    source_label: str
    generated_at: datetime


# =============================================================================
# Local SQLite Storage (WAL Mode)
# =============================================================================


def get_db() -> sqlite3.Connection:
    conn = sqlite3.connect(str(DB_PATH), timeout=10)
    conn.execute("PRAGMA journal_mode=WAL;")
    conn.execute("PRAGMA synchronous=NORMAL;")
    conn.executescript(
        """
        CREATE TABLE IF NOT EXISTS devices (
            sn TEXT PRIMARY KEY,
            ip TEXT NOT NULL,
            name TEXT NOT NULL DEFAULT 'ZKTeco Device',
            user_count INTEGER NOT NULL DEFAULT 0,
            log_count INTEGER NOT NULL DEFAULT 0,
            last_sync TEXT
        );
        CREATE TABLE IF NOT EXISTS employees (
            emp_code TEXT PRIMARY KEY,
            name TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS transactions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            emp_code TEXT NOT NULL,
            punch_time TEXT NOT NULL,
            terminal_sn TEXT NOT NULL DEFAULT '',
            synced_at TEXT NOT NULL,
            UNIQUE(emp_code, punch_time)
        );
        CREATE INDEX IF NOT EXISTS idx_tx_punch_time ON transactions(punch_time);
        CREATE INDEX IF NOT EXISTS idx_tx_emp_time ON transactions(emp_code, punch_time);
        """
    )
    return conn


def get_saved_devices() -> list[dict]:
    with get_db() as conn:
        rows = conn.execute(
            "SELECT sn, ip, name, user_count, log_count, last_sync FROM devices ORDER BY sn"
        ).fetchall()
    return [
        {
            "sn": r[0],
            "ip": r[1],
            "name": r[2],
            "user_count": r[3],
            "log_count": r[4],
            "last_sync": r[5] or "-",
        }
        for r in rows
    ]


def get_available_months() -> list[tuple[int, int]]:
    with get_db() as conn:
        rows = conn.execute(
            """
            SELECT DISTINCT
                CAST(strftime('%Y', punch_time) AS INTEGER) AS yr,
                CAST(strftime('%m', punch_time) AS INTEGER) AS mo
            FROM transactions
            ORDER BY yr DESC, mo DESC
            """
        ).fetchall()
    now = datetime.now()
    months = [(r[0], r[1]) for r in rows if r[0] and r[1]]
    if (now.year, now.month) not in months:
        months.insert(0, (now.year, now.month))
    return months


def fetch_monthly_report(year: int, month: int) -> MonthlyReportData:
    num_days = calendar.monthrange(year, month)[1]
    start_date = date(year, month, 1)
    end_date = date(year, month, num_days)
    next_month_start = end_date + timedelta(days=1)

    with get_db() as conn:
        emp_rows = conn.execute(
            """
            SELECT emp_code, name
            FROM employees
            ORDER BY CASE WHEN emp_code GLOB '[0-9]*' THEN CAST(emp_code AS INTEGER) ELSE 999999 END, emp_code
            """
        ).fetchall()
        tx_rows = conn.execute(
            """
            SELECT emp_code, punch_time
            FROM transactions
            WHERE punch_time >= ? AND punch_time < ?
            ORDER BY punch_time ASC
            """,
            (start_date.strftime("%Y-%m-%d 00:00:00"), next_month_start.strftime("%Y-%m-%d 00:00:00")),
        ).fetchall()

    emp_names: dict[str, str] = {str(r[0]).strip(): r[1] for r in emp_rows}
    punches_by_emp_day: dict[tuple[str, date], list[datetime]] = {}
    for emp_code, punch_str in tx_rows:
        code = str(emp_code).strip()
        if code not in emp_names:
            emp_names[code] = f"Employee {code}"
        dt = datetime.strptime(punch_str[:19], "%Y-%m-%d %H:%M:%S")
        punches_by_emp_day.setdefault((code, dt.date()), []).append(dt)

    sorted_codes = sorted(
        emp_names.keys(),
        key=lambda c: (0, int(c)) if c.isdigit() else (1, c),
    )

    today = date.today()
    employee_reports: list[EmployeeReport] = []
    for code in sorted_codes:
        full_name = emp_names[code] or f"Employee {code}"
        day_records: list[DayRecord] = []
        present_days = 0
        complete_days = 0
        single_punch_days = 0
        absent_days = 0
        total_work_minutes = 0

        for day_num in range(1, num_days + 1):
            cur_date = date(year, month, day_num)
            day_punches = sorted(punches_by_emp_day.get((code, cur_date), []))
            raw_times = [dt.strftime("%H:%M:%S") for dt in day_punches]
            work_minutes = 0

            if not day_punches:
                time_in = "-"
                time_out = "-"
                if cur_date <= today:
                    absent_days += 1
            else:
                present_days += 1
                first_dt = day_punches[0].replace(second=0, microsecond=0)
                last_dt = day_punches[-1].replace(second=0, microsecond=0)
                time_in = first_dt.strftime("%H:%M")
                out_str = last_dt.strftime("%H:%M")
                if out_str == time_in:
                    time_out = "-"
                    single_punch_days += 1
                else:
                    time_out = out_str
                    complete_days += 1
                    work_minutes = max(0, int((last_dt - first_dt).total_seconds() // 60))
                    total_work_minutes += work_minutes

            day_records.append(
                DayRecord(
                    day_date=cur_date,
                    date_str=cur_date.strftime("%d-%m-%y"),
                    weekday=cur_date.strftime("%a"),
                    time_in=time_in,
                    time_out=time_out,
                    punch_count=len(day_punches),
                    raw_times=raw_times,
                    work_minutes=work_minutes,
                )
            )

        employee_reports.append(
            EmployeeReport(
                emp_code=code,
                name=full_name,
                days=day_records,
                present_days=present_days,
                complete_days=complete_days,
                single_punch_days=single_punch_days,
                absent_days=absent_days,
                total_work_minutes=total_work_minutes,
            )
        )

    return MonthlyReportData(
        year=year,
        month=month,
        period_start=start_date,
        period_end=end_date,
        employees=employee_reports,
        source_label="Direct ZKTeco LAN Sync (Portable)",
        generated_at=datetime.now(),
    )


def fetch_raw_punches(emp_code: str, year: int, month: int) -> list[tuple[datetime, str, str]]:
    num_days = calendar.monthrange(year, month)[1]
    start_date = date(year, month, 1)
    next_month_start = date(year, month, num_days) + timedelta(days=1)

    with get_db() as conn:
        rows = conn.execute(
            """
            SELECT punch_time, terminal_sn, synced_at
            FROM transactions
            WHERE emp_code = ? AND punch_time >= ? AND punch_time < ?
            ORDER BY punch_time DESC
            """,
            (
                emp_code,
                start_date.strftime("%Y-%m-%d 00:00:00"),
                next_month_start.strftime("%Y-%m-%d 00:00:00"),
            ),
        ).fetchall()
    return [
        (datetime.strptime(r[0][:19], "%Y-%m-%d %H:%M:%S"), r[1], r[2])
        for r in rows
    ]


# =============================================================================
# ZKTeco TCP Protocol & LAN Auto-Discovery (Port 4370)
# =============================================================================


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
        raise RuntimeError("Invalid ZKTeco packet header")
    _, length = struct.unpack("<II", hdr)
    if length < 8:
        raise RuntimeError(f"Invalid ZKTeco packet length: {length}")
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


def _decode_zk_time(val: int) -> datetime | None:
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
    try:
        return datetime(year, month, day, hour, minute, sec)
    except ValueError:
        logger.warning("Skipping invalid ZKTeco timestamp value: %s", val)
        return None


def _decode_text(raw: bytes) -> str:
    cleaned = raw.split(b"\x00", 1)[0]
    for enc in ("utf-8", "cp1252", "latin-1"):
        try:
            return cleaned.decode(enc).strip()
        except UnicodeDecodeError:
            continue
    return cleaned.decode("utf-8", "ignore").strip()


def _zk_connect(ip: str, timeout: float = 5.0) -> tuple[socket.socket, int, int]:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    sock.connect((ip, 4370))
    sock.sendall(_create_zk_packet(1000, 0, 0))
    cmd, sess, rep, _ = _recv_zk_packet(sock)
    if cmd == 2005:
        rep += 1
        sock.sendall(_create_zk_packet(1102, sess, rep, _make_commkey(0, sess)))
        cmd, sess, rep, _ = _recv_zk_packet(sock)
    if cmd != 2000 or sess is None or rep is None:
        sock.close()
        raise RuntimeError(f"Auth failed on {ip} (code {cmd})")
    return sock, sess, rep


def probe_zk_device(ip: str, timeout: float = 0.6) -> dict | None:
    """Check if `ip:4370` is a ZKTeco device and read its SN, name, and counts."""
    probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    probe.settimeout(timeout)
    try:
        if probe.connect_ex((ip, 4370)) != 0:
            return None
    except OSError:
        return None
    finally:
        probe.close()

    try:
        sock, sess, rep = _zk_connect(ip, timeout=3.0)
    except (OSError, RuntimeError):
        return None

    try:
        def get_opt(opt_name: bytes) -> str:
            nonlocal rep
            rep += 1
            sock.sendall(_create_zk_packet(11, sess, rep, opt_name))
            rcmd, _, _, rpayload = _recv_zk_packet(sock)
            if rcmd == 2000 and b"=" in rpayload:
                return rpayload.split(b"=", 1)[1].split(b"\x00")[0].decode("utf-8", "ignore").strip()
            return ""

        sn = get_opt(b"~SerialNumber\x00") or f"ZK-{ip}"
        name = get_opt(b"~DeviceName\x00") or "ZKTeco Terminal"

        user_count, log_count = 0, 0
        rep += 1
        sock.sendall(_create_zk_packet(50, sess, rep))
        rcmd, _, _, rpayload = _recv_zk_packet(sock)
        if rcmd == 2000 and len(rpayload) >= 36:
            vals = struct.unpack("<9I", rpayload[:36])
            user_count, log_count = vals[4], vals[8]

        sock.sendall(_create_zk_packet(1001, sess, rep + 1))
        return {
            "sn": sn,
            "ip": ip,
            "name": name,
            "user_count": user_count,
            "log_count": log_count,
        }
    except OSError:
        return None
    finally:
        sock.close()


def _local_subnets() -> list[ipaddress.IPv4Network]:
    """Return unique /24 IPv4 LAN subnets for this PC (works offline too)."""
    ips: set[str] = set()
    try:
        for info in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET):
            ip_str = str(info[4][0])
            if not ip_str.startswith("127.") and not ip_str.startswith("169.254."):
                ips.add(ip_str)
    except OSError:
        pass
    try:
        proc = subprocess.run(
            ["ipconfig"],
            capture_output=True,
            text=True,
            timeout=3,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        for match in re.findall(r"IPv4 Address[^\d]*([\d.]+)", proc.stdout or ""):
            if not match.startswith("127.") and not match.startswith("169.254."):
                ips.add(match)
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("8.8.8.8", 80))
            ips.add(s.getsockname()[0])
    except OSError:
        pass

    def _ip_priority(ip_s: str) -> tuple[int, str]:
        if ip_s.startswith("192.168."):
            return (0, ip_s)
        if ip_s.startswith("10."):
            return (1, ip_s)
        return (2, ip_s)

    nets: list[ipaddress.IPv4Network] = []
    seen: set[str] = set()
    for ip_str in sorted(ips, key=_ip_priority):
        net = ipaddress.IPv4Network(f"{ip_str}/24", strict=False)
        if str(net) not in seen:
            seen.add(str(net))
            nets.append(net)
    return nets


def scan_lan_devices() -> list[dict]:
    """Concurrently scan local /24 LAN subnets for ZKTeco devices on port 4370."""
    subnets = _local_subnets()
    candidate_ips = [str(host) for net in subnets for host in net.hosts()]
    found: list[dict] = []

    with ThreadPoolExecutor(max_workers=64) as pool:
        futures = {pool.submit(probe_zk_device, ip): ip for ip in candidate_ips}
        for fut in as_completed(futures):
            res = fut.result()
            if res:
                found.append(res)

    if found:
        with get_db() as conn:
            for dev in found:
                conn.execute(
                    """
                    INSERT INTO devices (sn, ip, name, user_count, log_count)
                    VALUES (?, ?, ?, ?, ?)
                    ON CONFLICT(sn) DO UPDATE SET
                        ip = excluded.ip,
                        name = excluded.name,
                        user_count = excluded.user_count,
                        log_count = excluded.log_count
                    """,
                    (dev["sn"], dev["ip"], dev["name"], dev["user_count"], dev["log_count"]),
                )
            conn.commit()
    return found


def _read_zk_bulk(sock: socket.socket, sess: int, rep: int, cmd: int, payload: bytes = b"") -> tuple[int, bytes]:
    """Send a ZKTeco bulk-read command and collect payload from CMD_PREPARE_DATA or CMD_ACK_OK."""
    rep += 1
    sock.sendall(_create_zk_packet(cmd, sess, rep, payload))
    rcmd, _, _, rp = _recv_zk_packet(sock)
    if rcmd == 1500 and len(rp) >= 4:
        sz = struct.unpack("<I", rp[:4])[0]
        buf = b""
        while len(buf) < sz:
            c, _, _, p = _recv_zk_packet(sock)
            if c == 1501:
                buf += p
            else:
                break
        else:
            _recv_zk_packet(sock)  # Drain trailing ACK_OK
        return rep, buf[4:]
    if rcmd == 2000 and len(rp) > 4:
        return rep, rp[4:]
    return rep, b""


def sync_device(ip: str) -> tuple[str, int, int, int]:
    """
    Pull all employees and attendance logs from a ZKTeco device at `ip:4370`
    into local SQLite. Returns (sn, users_synced, total_logs, new_logs).
    """
    sock, sess, rep = _zk_connect(ip, timeout=10.0)
    users: list[tuple[str, str]] = []
    records: list[tuple[str, str]] = []
    sn = f"ZK-{ip}"
    name = "ZKTeco Terminal"

    try:
        rep += 1
        sock.sendall(_create_zk_packet(11, sess, rep, b"~SerialNumber\x00"))
        rcmd, _, _, rp = _recv_zk_packet(sock)
        if rcmd == 2000 and b"=" in rp:
            sn = _decode_text(rp.split(b"=", 1)[1]) or sn

        rep += 1
        sock.sendall(_create_zk_packet(11, sess, rep, b"~DeviceName\x00"))
        rcmd, _, _, rp = _recv_zk_packet(sock)
        if rcmd == 2000 and b"=" in rp:
            name = _decode_text(rp.split(b"=", 1)[1]) or name

        # 1. Read Users (CMD_USERTEMP_RRQ = 9, FCT_USER = 5)
        rep, raw_u = _read_zk_bulk(sock, sess, rep, 9, b"\x05")
        for i in range(len(raw_u) // 72):
            rec = raw_u[i * 72 : (i + 1) * 72]
            _, _, _, uname_b, _, _, _, uid_b = struct.unpack("<HB8s24sIB8s24s", rec)
            pin = _decode_text(uid_b)
            uname = _decode_text(uname_b)
            if pin:
                users.append((pin, uname or f"Employee {pin}"))

        # 2. Read Attendance Logs (CMD_ATTLOG_RRQ = 13)
        rep, raw_a = _read_zk_bulk(sock, sess, rep, 13)
        if raw_a:
            if len(raw_a) % 40 == 0:
                for i in range(len(raw_a) // 40):
                    rec = raw_a[i * 40 : (i + 1) * 40]
                    _, uid_b, _, ts, _ = struct.unpack("<H24sBI4s", rec[:35])
                    pin = _decode_text(uid_b)
                    dt = _decode_zk_time(ts)
                    if pin and dt is not None:
                        records.append((pin, dt.strftime("%Y-%m-%d %H:%M:%S")))
            elif len(raw_a) % 16 == 0:
                for i in range(len(raw_a) // 16):
                    rec = raw_a[i * 16 : (i + 1) * 16]
                    uid, ts, _, _ = struct.unpack("<IIBB", rec[:10])
                    dt = _decode_zk_time(ts)
                    if uid and dt is not None:
                        records.append((str(uid), dt.strftime("%Y-%m-%d %H:%M:%S")))
            elif len(raw_a) % 8 == 0:
                for i in range(len(raw_a) // 8):
                    rec = raw_a[i * 8 : (i + 1) * 8]
                    uid, _, ts = struct.unpack("<HHI", rec)
                    dt = _decode_zk_time(ts)
                    if uid and dt is not None:
                        records.append((str(uid), dt.strftime("%Y-%m-%d %H:%M:%S")))

        sock.sendall(_create_zk_packet(1001, sess, rep + 1))
    finally:
        sock.close()

    now_str = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    new_logs = 0
    with get_db() as conn:
        if users:
            conn.executemany(
                """
                INSERT INTO employees (emp_code, name)
                VALUES (?, ?)
                ON CONFLICT(emp_code) DO UPDATE SET name = excluded.name
                """,
                users,
            )

        if records:
            before_changes = conn.total_changes
            conn.executemany(
                """
                INSERT OR IGNORE INTO transactions (emp_code, punch_time, terminal_sn, synced_at)
                VALUES (?, ?, ?, ?)
                """,
                [(pin, punch_str, sn, now_str) for pin, punch_str in records],
            )
            new_logs = conn.total_changes - before_changes

        conn.execute(
            """
            INSERT INTO devices (sn, ip, name, user_count, log_count, last_sync)
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(sn) DO UPDATE SET
                ip = excluded.ip,
                name = excluded.name,
                user_count = excluded.user_count,
                log_count = excluded.log_count,
                last_sync = excluded.last_sync
            """,
            (sn, ip, name, len(users), len(records), now_str),
        )
        conn.commit()

    return sn, len(users), len(records), new_logs


def sync_from_easytime_db(ini_path: Path = EASYTIME_INI_PATH) -> tuple[int, int, int] | None:
    """
    If C:\\easytime\\attsite.ini exists and PostgreSQL is reachable, import terminals,
    employees, and punches from easyTimePro/BioTime into local SQLite.
    Returns (terminals_synced, employees_synced, new_logs) or None if unavailable.
    """
    if not ini_path.exists():
        return None
    try:
        psycopg = importlib.import_module("psycopg")
    except ImportError:
        return None

    parser = configparser.ConfigParser()
    try:
        parser.read(ini_path, encoding="utf-8")
        if not parser.has_section("DATABASE"):
            return None
        sec = parser["DATABASE"]
        host = sec.get("HOST", "127.0.0.1").strip() or "127.0.0.1"
        port = int(sec.get("PORT", "7496").strip() or 7496)
        dbname = sec.get("NAME", "biotime").strip() or "biotime"
        user = sec.get("USER", "postgres").strip() or "postgres"
        password = sec.get("PASSWORD", "").strip()
    except (configparser.Error, OSError, ValueError) as exc:
        logger.warning("Could not parse %s: %s", ini_path, exc)
        return None

    try:
        with psycopg.connect(
            host=host,
            port=port,
            dbname=dbname,
            user=user,
            password=password,
            connect_timeout=4,
        ) as pg_conn, pg_conn.cursor() as cur:
            cur.execute(
                """
                SELECT sn, ip_address, COALESCE(NULLIF(terminal_name, ''), NULLIF(alias, ''), 'ZKTeco Terminal')
                FROM iclock_terminal
                WHERE sn IS NOT NULL AND ip_address IS NOT NULL
                """
            )
            term_rows = cur.fetchall()

            cur.execute(
                """
                SELECT emp_code, COALESCE(first_name, ''), COALESCE(last_name, '')
                FROM personnel_employee
                WHERE emp_code IS NOT NULL
                """
            )
            emp_rows = cur.fetchall()

            cur.execute(
                """
                SELECT emp_code, punch_time, COALESCE(terminal_sn, '')
                FROM iclock_transaction
                WHERE emp_code IS NOT NULL AND punch_time IS NOT NULL
                """
            )
            tx_rows = cur.fetchall()
    except Exception as exc:
        logger.info("easyTimePro PostgreSQL not reachable (%s); using direct LAN sync only.", exc)
        return None

    now_str = datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    terms: list[tuple[str, str, str]] = []
    for sn, raw_ip, tname in term_rows:
        sn_s = str(sn).strip()
        ip_s = str(raw_ip).split("/")[0].strip()
        if sn_s and ip_s:
            terms.append((sn_s, ip_s, str(tname).strip() or "ZKTeco Terminal"))

    emps: list[tuple[str, str]] = []
    for code, fn, ln in emp_rows:
        c_str = str(code).strip()
        full = f"{fn} {ln}".strip() or f"Employee {c_str}"
        if c_str:
            emps.append((c_str, full))

    txs: list[tuple[str, str, str, str]] = []
    for code, punch_dt, t_sn in tx_rows:
        c_str = str(code).strip()
        if not c_str or punch_dt is None:
            continue
        local_dt = punch_dt.astimezone().replace(tzinfo=None) if getattr(punch_dt, "tzinfo", None) else punch_dt
        txs.append((c_str, local_dt.strftime("%Y-%m-%d %H:%M:%S"), str(t_sn).strip(), now_str))

    new_logs = 0
    with get_db() as conn:
        for sn_s, ip_s, tname in terms:
            conn.execute(
                """
                INSERT INTO devices (sn, ip, name)
                VALUES (?, ?, ?)
                ON CONFLICT(sn) DO UPDATE SET ip = excluded.ip, name = excluded.name
                """,
                (sn_s, ip_s, tname),
            )
        if emps:
            conn.executemany(
                """
                INSERT INTO employees (emp_code, name)
                VALUES (?, ?)
                ON CONFLICT(emp_code) DO UPDATE SET name = excluded.name
                """,
                emps,
            )
        if txs:
            before = conn.total_changes
            conn.executemany(
                """
                INSERT OR IGNORE INTO transactions (emp_code, punch_time, terminal_sn, synced_at)
                VALUES (?, ?, ?, ?)
                """,
                txs,
            )
            new_logs = conn.total_changes - before
        conn.commit()

    logger.info(
        "Synced easyTimePro DB: %d terminals, %d employees, %d new punches",
        len(terms),
        len(emps),
        new_logs,
    )
    return len(terms), len(emps), new_logs


# =============================================================================
# Export: A4 PDF & Employee-Sections CSV
# =============================================================================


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


def export_employee_pdf(
    data: MonthlyReportData,
    destination: Path,
    employees_subset: list[EmployeeReport] | None = None,
) -> int:
    employees = employees_subset if employees_subset is not None else data.employees
    if not employees:
        raise ValueError(f"No employees to export for {data.year}-{data.month:02d}.")

    font_reg, font_bold = _get_pdf_fonts()
    destination.parent.mkdir(parents=True, exist_ok=True)
    page_width, page_height = A4
    pdf = pdf_canvas.Canvas(str(destination), pagesize=A4, pageCompression=1)
    pdf.setTitle(f"{APP_NAME} - {data.year}-{data.month:02d}")
    pdf.setAuthor(APP_NAME)
    pdf.setSubject("A4 portrait attendance register; one employee per page")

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
    total_emps = len(employees)

    for page_index, employee in enumerate(employees, start=1):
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
        pdf.drawRightString(right, page_height - 135, f"Employee {page_index} of {total_emps}")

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
        pdf.drawRightString(right, 34, f"Page {page_index} of {total_emps}")
        pdf.showPage()

    pdf.save()
    return total_emps


def export_employee_csv(
    data: MonthlyReportData,
    destination: Path,
    employees_subset: list[EmployeeReport] | None = None,
) -> int:
    employees = employees_subset if employees_subset is not None else data.employees
    if not employees:
        raise ValueError(f"No employees to export for {data.year}-{data.month:02d}.")
    destination.parent.mkdir(parents=True, exist_ok=True)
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
    """Thread-safe signal bridge for background LAN/DB/sync workers."""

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


class PortableAttendanceApp(QMainWindow):
    """Main PyQt6 window for Attendance Register Pro (Portable LAN + SQLite)."""

    def __init__(self) -> None:
        super().__init__()
        self.report: MonthlyReportData | None = None
        self.filtered_employees: list[EmployeeReport] = []
        self.selected_emp_idx: int = 0
        self.active_tab: str = "preview"
        self.day_filter: str = "all"
        self.auto_refresh_enabled: bool = True
        self.last_exported_pdf: Path | None = None
        self.devices: list[dict] = []
        self._sync_lock = threading.Lock()

        self._bridge = _Bridge(self)
        self._bridge.call_ui.connect(lambda fn: fn())

        self._configure_window()
        self._build_ui()
        self._load_initial_data()

        self._auto_timer = QTimer(self)
        self._auto_timer.setInterval(60_000)
        self._auto_timer.timeout.connect(self._on_auto_sync_tick)
        self._auto_timer.start()

    def _run_on_ui(self, fn) -> None:
        self._bridge.call_ui.emit(fn)

    def _configure_window(self) -> None:
        self.setWindowTitle("Attendance Register Pro — Portable LAN Auto-Sync")
        self.setMinimumSize(960, 640)
        self.resize(1380, 860)
        self.setStyleSheet(
            f"""
            QMainWindow, QWidget#CentralRoot {{ background: {BG}; color: {TEXT}; font-family: "Segoe UI", Arial; }}
            QFrame#HeaderBar, QFrame#Sidebar, QFrame#Card {{
                background: {CARD}; border: 1px solid {BORDER};
            }}
            QFrame#KpiBox, QFrame#KpiChip {{
                background: {SURFACE}; border: 1px solid {BORDER}; border-radius: 8px;
            }}
            QLineEdit, QComboBox {{
                background: {CARD}; border: 1px solid {BORDER}; border-radius: 6px;
                padding: 5px 10px; font-size: 13px; color: {TEXT};
            }}
            QPushButton {{
                background: {CARD}; border: 1px solid {BORDER}; border-radius: 7px;
                padding: 6px 12px; font-size: 13px; color: {TEXT}; font-weight: 500;
            }}
            QPushButton:hover {{ background: {SURFACE}; }}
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
        header_lay.setSpacing(8)

        icon_box = QLabel("📡")
        icon_box.setFixedSize(36, 36)
        icon_box.setAlignment(Qt.AlignmentFlag.AlignCenter)
        icon_box.setStyleSheet(f"background: {NAVY}; color: white; border-radius: 8px; font-size: 17px;")
        header_lay.addWidget(icon_box)

        title_col = QVBoxLayout()
        title_col.setSpacing(1)
        t_lbl = QLabel(APP_NAME)
        t_lbl.setStyleSheet(f"font-size: 15px; font-weight: 700; color: {TEXT};")
        s_lbl = QLabel("Zero-Setup LAN Device Discovery & Offline SQLite Reports")
        s_lbl.setStyleSheet(f"font-size: 11px; color: {MUTED};")
        title_col.addWidget(t_lbl)
        title_col.addWidget(s_lbl)
        header_lay.addLayout(title_col)

        self.device_badge = QLabel("No devices yet")
        self.device_badge.setStyleSheet(
            f"background: {SURFACE}; color: {TEXT}; border: 1px solid {BORDER}; "
            "border-radius: 14px; padding: 4px 10px; font-size: 12px; font-weight: 600;"
        )
        header_lay.addWidget(self.device_badge)
        header_lay.addStretch()

        self.month_dd = QComboBox()
        self.month_dd.setFixedWidth(165)
        self.month_dd.currentIndexChanged.connect(self._on_month_change)
        header_lay.addWidget(self.month_dd)

        self.search_tf = QLineEdit()
        self.search_tf.setPlaceholderText("Filter employee (name or code)...")
        self.search_tf.setFixedWidth(185)
        self.search_tf.textChanged.connect(self._on_search_change)
        header_lay.addWidget(self.search_tf)

        self.manual_ip_tf = QLineEdit()
        self.manual_ip_tf.setPlaceholderText("Device IP (optional)")
        self.manual_ip_tf.setFixedWidth(140)
        header_lay.addWidget(self.manual_ip_tf)

        self.scan_btn = QPushButton("Scan LAN")
        self.scan_btn.setStyleSheet(f"background: {NAVY}; color: white; border: none; font-weight: 600;")
        self.scan_btn.clicked.connect(lambda: self._on_scan_lan(auto_sync=False))
        header_lay.addWidget(self.scan_btn)

        self.sync_btn = QPushButton("Sync All")
        self.sync_btn.setStyleSheet(f"background: {BLUE}; color: white; border: none; font-weight: 600;")
        self.sync_btn.clicked.connect(self._on_sync_all)
        header_lay.addWidget(self.sync_btn)

        self.export_pdf_btn = QPushButton("Export All PDF")
        self.export_pdf_btn.setStyleSheet(f"background: {GREEN}; color: white; border: none; font-weight: 600;")
        self.export_pdf_btn.clicked.connect(self._on_export_pdf)
        header_lay.addWidget(self.export_pdf_btn)

        self.export_one_pdf_btn = QPushButton("Export Current PDF")
        self.export_one_pdf_btn.setStyleSheet(f"background: {CARD}; color: {GREEN}; border: 1px solid {GREEN}; font-weight: 600;")
        self.export_one_pdf_btn.clicked.connect(self._on_export_single_pdf)
        header_lay.addWidget(self.export_one_pdf_btn)

        self.export_csv_btn = QPushButton("Export CSV")
        self.export_csv_btn.clicked.connect(self._on_export_csv)
        header_lay.addWidget(self.export_csv_btn)

        self.open_pdf_btn = QPushButton("Open Last PDF")
        self.open_pdf_btn.setStyleSheet(f"background: {CARD}; color: {BLUE}; border: 1px solid {BLUE}; font-weight: 600;")
        self.open_pdf_btn.setVisible(False)
        self.open_pdf_btn.clicked.connect(self._on_open_last_pdf)
        header_lay.addWidget(self.open_pdf_btn)

        self.open_folder_btn = QPushButton("📁")
        self.open_folder_btn.setToolTip("Open Export Folder")
        self.open_folder_btn.clicked.connect(self._on_open_export_folder)
        header_lay.addWidget(self.open_folder_btn)

        self.auto_sync_sw = QCheckBox("Auto-Sync (60s)")
        self.auto_sync_sw.setChecked(True)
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
        self.raw_table.setHorizontalHeaderLabels(["Date", "Day", "Punch Time", "Device IP", "Synced At"])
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

    def _update_device_badge(self) -> None:
        self.devices = get_saved_devices()
        if not self.devices:
            self.device_badge.setText("No devices yet — click Scan LAN")
        elif len(self.devices) == 1:
            d = self.devices[0]
            self.device_badge.setText(f"{d['name']} ({d['ip']})")
        else:
            self.device_badge.setText(f"{len(self.devices)} ZKTeco Devices")

    def _refresh_months_and_load(self) -> None:
        months = get_available_months()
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

        val = self.month_dd.currentData()
        if val and "-" in val:
            yr, mo = map(int, val.split("-"))
            self.report = fetch_monthly_report(yr, mo)
            self._apply_filter()
            self._render_all()

    def _load_initial_data(self) -> None:
        self._update_device_badge()
        self._refresh_months_and_load()
        if not self.devices:
            self._on_scan_lan(auto_sync=True)
        else:
            self._on_sync_all()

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
        raw = fetch_raw_punches(emp.emp_code, self.report.year, self.report.month)
        self.raw_title_lbl.setText(
            f"Raw Device Punches — {emp.name} (Code: {emp.emp_code}) • {len(raw)} punches"
        )
        self.raw_table.setRowCount(len(raw))
        for r_idx, (punch_dt, ip, up) in enumerate(raw):
            for c_idx, val in enumerate(
                [punch_dt.strftime("%d-%m-%Y"), punch_dt.strftime("%a"), punch_dt.strftime("%H:%M:%S"), ip, up]
            ):
                it = QTableWidgetItem(val)
                if c_idx < 3:
                    it.setTextAlignment(Qt.AlignmentFlag.AlignCenter)
                self.raw_table.setItem(r_idx, c_idx, it)

    def _on_auto_sync_tick(self) -> None:
        if self.auto_refresh_enabled:
            threading.Thread(target=self._run_sync_worker, daemon=True).start()

    def _on_toggle_auto_refresh(self) -> None:
        self.auto_refresh_enabled = self.auto_sync_sw.isChecked()
        self._notify(f"Auto-Sync {'enabled (every 60s)' if self.auto_refresh_enabled else 'disabled'}.")

    def _on_month_change(self) -> None:
        self._refresh_months_and_load()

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

    def _on_scan_lan(self, auto_sync: bool = False) -> None:
        self.scan_btn.setEnabled(False)
        self.scan_btn.setText("Scanning...")

        def worker() -> None:
            try:
                found = scan_lan_devices()
                self._run_on_ui(self._update_device_badge)
                if not found:
                    self._run_on_ui(
                        lambda: self._notify("No ZKTeco devices found on local LAN (port 4370).", is_error=True)
                    )
                else:
                    names = ", ".join(f"{d['name']} ({d['ip']})" for d in found)
                    self._run_on_ui(lambda m=names, n=len(found): self._notify(f"Found {n} device(s): {m}"))
                    if auto_sync:
                        self._run_sync_worker()
            except (OSError, sqlite3.Error) as exc:
                self._run_on_ui(lambda e=str(exc): self._notify(f"LAN scan error: {e}", is_error=True))
            finally:
                self._run_on_ui(lambda: (self.scan_btn.setEnabled(True), self.scan_btn.setText("Scan LAN")))

        threading.Thread(target=worker, daemon=True).start()

    def _run_sync_worker(self) -> None:
        if not self._sync_lock.acquire(blocking=False):
            return
        try:
            db_res = sync_from_easytime_db()
            db_new = db_res[2] if db_res else 0

            ips = [d["ip"] for d in get_saved_devices()]
            manual_ip = self.manual_ip_tf.text().strip()
            if manual_ip and manual_ip not in ips:
                ips.append(manual_ip)
            if not ips:
                found = scan_lan_devices()
                ips = [d["ip"] for d in found]
            if not ips and not db_res:
                self._run_on_ui(
                    lambda: self._notify("No device IP found. Click 'Scan LAN' or enter Device IP.", is_error=True)
                )
                return

            total_new = db_new
            total_logs = 0
            synced_ok = 0
            errors: list[str] = []
            failed_saved_ips = False

            for ip in ips:
                try:
                    _, _, logs_cnt, new_cnt = sync_device(ip)
                    total_logs += logs_cnt
                    total_new += new_cnt
                    synced_ok += 1
                except (OSError, RuntimeError, sqlite3.Error) as exc:
                    logger.warning("Sync failed for %s: %s", ip, exc)
                    errors.append(f"{ip}: {exc}")
                    if ip != manual_ip:
                        failed_saved_ips = True

            if synced_ok == 0 and failed_saved_ips:
                found = scan_lan_devices()
                new_ips = [d["ip"] for d in found if d["ip"] not in ips]
                for ip in new_ips:
                    try:
                        _, _, logs_cnt, new_cnt = sync_device(ip)
                        total_logs += logs_cnt
                        total_new += new_cnt
                        synced_ok += 1
                    except (OSError, RuntimeError, sqlite3.Error) as exc:
                        errors.append(f"{ip}: {exc}")

            self._run_on_ui(self._refresh_months_and_load)
            self._run_on_ui(self._update_device_badge)
            if synced_ok > 0:
                msg = f"Synced {synced_ok} device(s): {total_logs} logs read, {total_new} new punches saved."
                if errors:
                    msg += f" ({len(errors)} unreachable)"
                self._run_on_ui(lambda m=msg: self._notify(m))
            elif db_res is not None:
                self._run_on_ui(
                    lambda c=db_res[1], n=db_new: self._notify(
                        f"Synced easyTimePro DB ({c} staff, {n} new punches). Device LAN unreachable."
                    )
                )
            else:
                self._run_on_ui(
                    lambda err="; ".join(errors): self._notify(f"Sync failed: {err}", is_error=True)
                )
        finally:
            self._sync_lock.release()

    def _on_sync_all(self) -> None:
        self.sync_btn.setEnabled(False)
        self.sync_btn.setText("Syncing...")

        def worker() -> None:
            try:
                self._run_sync_worker()
            except (OSError, RuntimeError, sqlite3.Error) as exc:
                self._run_on_ui(lambda e=str(exc): self._notify(f"Sync failed: {e}", is_error=True))
            finally:
                self._run_on_ui(lambda: (self.sync_btn.setEnabled(True), self.sync_btn.setText("Sync All")))

        threading.Thread(target=worker, daemon=True).start()

    def _on_export_pdf(self) -> None:
        if not self.report or not self.report.employees:
            return
        filename = f"PortableAttendance_{self.report.year}_{self.report.month:02d}_A4_Pages.pdf"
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
        safe_name = "".join(ch if ch.isalnum() or ch in ("-", "_") else "_" for ch in emp.name).strip("_")
        filename = f"PortableAttendance_{self.report.year}_{self.report.month:02d}_{emp.emp_code}_{safe_name}.pdf"
        dest = EXPORT_DIR / filename
        try:
            export_employee_pdf(self.report, dest, employees_subset=[emp])
            self.last_exported_pdf = dest
            self.open_pdf_btn.setVisible(True)
            self._notify(f"Exported PDF for {emp.name}: {dest.name}")
        except (OSError, RuntimeError, ValueError) as exc:
            self._notify(f"Single PDF export failed: {exc}", is_error=True)

    def _on_export_csv(self) -> None:
        if not self.report or not self.report.employees:
            return
        filename = f"PortableAttendance_{self.report.year}_{self.report.month:02d}_Employee_Sections.csv"
        dest = EXPORT_DIR / filename
        try:
            rows = export_employee_csv(self.report, dest)
            self._notify(f"Exported CSV ({rows} daily rows): {dest.name}")
        except (OSError, RuntimeError, ValueError) as exc:
            self._notify(f"CSV export failed: {exc}", is_error=True)

    def _on_open_last_pdf(self) -> None:
        if self.last_exported_pdf and self.last_exported_pdf.exists():
            os.startfile(str(self.last_exported_pdf))

    def _on_open_export_folder(self) -> None:
        EXPORT_DIR.mkdir(parents=True, exist_ok=True)
        os.startfile(str(EXPORT_DIR))


def main() -> int:
    app = QApplication.instance() or QApplication(sys.argv)
    win = PortableAttendanceApp()
    win.showMaximized()
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main())
