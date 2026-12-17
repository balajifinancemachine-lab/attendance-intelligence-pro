"""
Daily Attendance Register — Single-Page A4 PDF/JPG & WhatsApp Auto-Sender
------------------------------------------------------------------------
Runs automatically at 11:55 PM (or on demand):
  1. Auto-installs missing dependencies (reportlab, pymupdf, psycopg if C:\\easytime exists)
  2. Syncs today's attendance from C:\\easytime (if present) and ZKTeco LAN devices (TCP:4370)
  3. Generates a single A4 portrait PDF + 200-DPI JPG with ALL employees' TIME IN / TIME OUT
  4. Sends both the JPG and PDF to WhatsApp (919167298798) via the installed WhatsApp Desktop app
"""

from __future__ import annotations

import argparse
import ctypes
import importlib
import importlib.util
import logging
from logging.handlers import RotatingFileHandler
import os
import subprocess
import sys
import time
from datetime import date, datetime
from pathlib import Path
from urllib.parse import quote

BASE_DIR = Path(__file__).resolve().parent
LOG_PATH = BASE_DIR / "daily_whatsapp_report.log"
DEFAULT_PHONES = ["919167298798", "918080089009"]

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(message)s",
    handlers=[RotatingFileHandler(LOG_PATH, maxBytes=512 * 1024, backupCount=1, encoding="utf-8")],
)
logger = logging.getLogger(__name__)


def _ensure_dependencies() -> None:
    """Auto-install required packages on a fresh PC if missing."""
    needed: list[str] = []
    for mod, pkg in (("reportlab", "reportlab>=3.6.0"), ("pymupdf", "pymupdf>=1.24.0")):
        try:
            importlib.import_module(mod)
        except ImportError:
            needed.append(pkg)
    if Path(r"C:\easytime\attsite.ini").exists():
        try:
            importlib.import_module("psycopg")
        except ImportError:
            needed.append("psycopg[binary]>=3.1.0")
    if needed:
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        subprocess.check_call(
            [sys.executable, "-m", "pip", "install", "--upgrade", "--no-warn-script-location", *needed],
            creationflags=flags,
        )
        importlib.invalidate_caches()


_ensure_dependencies()

import pymupdf
from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.pdfgen import canvas as pdf_canvas


def _load_portable_module():
    """Load AttendancePortable.pyw helpers without launching the Flet GUI."""
    ap_path = BASE_DIR / "AttendancePortable.pyw"
    spec = importlib.util.spec_from_file_location("attendance_portable_core", ap_path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Could not load {ap_path}")
    mod = importlib.util.module_from_spec(spec)
    sys.modules["attendance_portable_core"] = mod
    spec.loader.exec_module(mod)
    return mod


def sync_all_sources(ap) -> None:
    """Sync from C:\\easytime (if present) and all ZKTeco LAN devices."""
    try:
        db_res = ap.sync_from_easytime_db()
        if db_res:
            logger.info("easyTimePro DB synced: %s terminals, %s employees, %s new", *db_res)
    except Exception as exc:
        logger.warning("easyTimePro DB sync skipped: %s", exc)

    ips = [d["ip"] for d in ap.get_saved_devices()]
    if not ips:
        ips = [d["ip"] for d in ap.scan_lan_devices()]

    synced_ok = 0
    for ip in ips:
        try:
            sn, u_cnt, l_cnt, n_cnt = ap.sync_device(ip)
            logger.info("Synced ZKTeco %s (%s): %d users, %d logs (%d new)", ip, sn, u_cnt, l_cnt, n_cnt)
            synced_ok += 1
        except Exception as exc:
            logger.warning("Device %s unreachable: %s", ip, exc)

    if synced_ok == 0 and ips:
        # Recover if device IP changed via DHCP
        for dev in ap.scan_lan_devices():
            if dev["ip"] not in ips:
                try:
                    ap.sync_device(dev["ip"])
                    synced_ok += 1
                except Exception as exc:
                    logger.warning("Retry sync %s failed: %s", dev["ip"], exc)


def generate_daily_single_a4(ap, target_date: date) -> Path:
    """
    Generate a single A4 portrait 200-DPI JPG with ALL employees'
    EMPLOYEE NAME, TIME IN, TIME OUT for `target_date`.
    """
    import tempfile

    report = ap.fetch_monthly_report(target_date.year, target_date.month)
    day_idx = target_date.day - 1
    rows: list[tuple[str, str, str]] = []
    for emp in report.employees:
        d = emp.days[day_idx]
        rows.append((emp.name, d.time_in, d.time_out))

    ap.EXPORT_DIR.mkdir(parents=True, exist_ok=True)
    jpg_path = ap.EXPORT_DIR / f"DailyAttendance_{target_date:%Y_%m_%d}.jpg"

    font_reg, font_bold = ap._get_pdf_fonts()
    page_w, page_h = A4

    with tempfile.NamedTemporaryFile(suffix=".pdf", delete=False) as tf:
        tmp_pdf = Path(tf.name)

    try:
        pdf = pdf_canvas.Canvas(str(tmp_pdf), pagesize=A4, pageCompression=1)
        pdf.setTitle(f"Daily Attendance - {target_date:%d-%m-%Y}")

        navy = colors.HexColor("#17365D")
        blue = colors.HexColor("#2563EB")
        stripe = colors.HexColor("#F7F9FC")
        border = colors.HexColor("#D8E1ED")
        text = colors.HexColor("#182538")
        amber_fill = colors.HexColor("#FFF8E8")

        left, right = 26, page_w - 26
        cw = right - left

        # Header Banner: Title + Date only
        band_y = page_h - 82
        pdf.setFillColor(navy)
        pdf.roundRect(left, band_y, cw, 54, 8, fill=1, stroke=0)
        pdf.setFillColor(colors.white)
        pdf.setFont(font_bold, 20)
        pdf.drawString(left + 16, band_y + 29, "DAILY ATTENDANCE")
        pdf.setFont(font_reg, 12.5)
        pdf.drawString(left + 16, band_y + 11, f"Date: {target_date:%d-%m-%Y (%A)}")

        # Table: EMPLOYEE NAME (44%) | TIME IN (28%) | TIME OUT (28%)
        table_top = page_h - 100
        header_h = 34
        footer_top = 24
        avail_h = max(140, table_top - footer_top - header_h)
        row_h = min(46.0, avail_h / max(len(rows), 1))
        font_sz = min(15.5, max(8.0, row_h * 0.38))

        name_w = cw * 0.44
        time_w = (cw - name_w) / 2.0
        col_widths = [name_w, time_w, time_w]
        x_pos = [left]
        for w in col_widths:
            x_pos.append(x_pos[-1] + w)
        headings = ["EMPLOYEE NAME", "TIME IN", "TIME OUT"]

        pdf.setFillColor(blue)
        pdf.roundRect(left, table_top - header_h, cw, header_h, 6, fill=1, stroke=0)
        pdf.setFillColor(colors.white)
        pdf.setFont(font_bold, 12.5)
        pdf.drawString(x_pos[0] + 14, table_top - 21.5, headings[0])
        pdf.drawCentredString((x_pos[1] + x_pos[2]) / 2, table_top - 21.5, headings[1])
        pdf.drawCentredString((x_pos[2] + x_pos[3]) / 2, table_top - 21.5, headings[2])

        y = table_top - header_h
        for r_idx, (name, t_in, t_out) in enumerate(rows):
            y -= row_h
            if t_in == "-" or t_out == "-":
                pdf.setFillColor(amber_fill)
            else:
                pdf.setFillColor(colors.white if r_idx % 2 == 0 else stripe)
            pdf.rect(left, y, cw, row_h, fill=1, stroke=0)
            pdf.setStrokeColor(border)
            pdf.setLineWidth(0.45)
            pdf.line(left, y, right, y)

            text_y = y + max(4.0, (row_h - font_sz * 0.72) / 2)
            pdf.setFont(font_bold, font_sz)
            pdf.setFillColor(text)

            max_nw = col_widths[0] - 22
            disp_name = name
            if pdf.stringWidth(disp_name, font_bold, font_sz) > max_nw:
                while disp_name and pdf.stringWidth(disp_name + "...", font_bold, font_sz) > max_nw:
                    disp_name = disp_name[:-1]
                disp_name = (disp_name.rstrip() + "...") if disp_name else "..."
            pdf.drawString(x_pos[0] + 14, text_y, disp_name)
            pdf.setFont(font_reg, font_sz)
            pdf.drawCentredString((x_pos[1] + x_pos[2]) / 2, text_y, t_in)
            pdf.drawCentredString((x_pos[2] + x_pos[3]) / 2, text_y, t_out)

        table_bottom = y
        pdf.setStrokeColor(border)
        pdf.setLineWidth(0.55)
        pdf.rect(left, table_bottom, cw, table_top - header_h - table_bottom, fill=0, stroke=1)
        for x in x_pos[1:-1]:
            pdf.line(x, table_bottom, x, table_top - header_h)

        pdf.showPage()
        pdf.save()

        doc = pymupdf.open(str(tmp_pdf))
        try:
            pix = doc[0].get_pixmap(dpi=200, alpha=False)
            pix.save(str(jpg_path), jpg_quality=92)
        finally:
            doc.close()
    finally:
        tmp_pdf.unlink(missing_ok=True)

    return jpg_path


def _find_whatsapp_window() -> int | None:
    """Find the main WhatsApp Desktop window handle (preferring exact 'WhatsApp' title)."""
    user32 = ctypes.windll.user32
    exact: list[int] = []
    partial: list[int] = []

    @ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)
    def enum_cb(hwnd, _lparam):
        if user32.IsWindowVisible(hwnd):
            length = user32.GetWindowTextLengthW(hwnd)
            if length > 0:
                buf = ctypes.create_unicode_buffer(length + 1)
                user32.GetWindowTextW(hwnd, buf, length + 1)
                title = buf.value.strip().lower()
                if title == "whatsapp":
                    exact.append(hwnd)
                elif "whatsapp" in title and "business" not in title:
                    partial.append(hwnd)
        return True

    user32.EnumWindows(enum_cb, 0)
    return (exact or partial or [None])[0]


def _focus_hwnd(hwnd: int | None) -> bool:
    if not hwnd:
        return False
    user32 = ctypes.windll.user32
    user32.ShowWindow(hwnd, 9)  # SW_RESTORE
    user32.SetForegroundWindow(hwnd)
    return True


def _click_at(x: int, y: int) -> None:
    user32 = ctypes.windll.user32
    user32.SetCursorPos(x, y)
    time.sleep(0.05)
    user32.mouse_event(0x0002, 0, 0, 0, 0)  # MOUSEEVENTF_LEFTDOWN
    time.sleep(0.05)
    user32.mouse_event(0x0004, 0, 0, 0, 0)  # MOUSEEVENTF_LEFTUP


def _get_window_rect(hwnd: int) -> tuple[int, int, int, int]:
    class RECT(ctypes.Structure):
        _fields_ = [("left", ctypes.c_long), ("top", ctypes.c_long), ("right", ctypes.c_long), ("bottom", ctypes.c_long)]

    rect = RECT()
    ctypes.windll.user32.GetWindowRect(hwnd, ctypes.byref(rect))
    return rect.left, rect.top, rect.right, rect.bottom


def _send_keys_ctrl_v() -> None:
    user32 = ctypes.windll.user32
    VK_CONTROL, VK_V, KEYEVENTF_KEYUP = 0x11, 0x56, 0x0002
    user32.keybd_event(VK_CONTROL, 0, 0, 0)
    user32.keybd_event(VK_V, 0, 0, 0)
    time.sleep(0.05)
    user32.keybd_event(VK_V, 0, KEYEVENTF_KEYUP, 0)
    user32.keybd_event(VK_CONTROL, 0, KEYEVENTF_KEYUP, 0)


def _send_key_enter() -> None:
    user32 = ctypes.windll.user32
    VK_RETURN, KEYEVENTF_KEYUP = 0x0D, 0x0002
    user32.keybd_event(VK_RETURN, 0, 0, 0)
    time.sleep(0.05)
    user32.keybd_event(VK_RETURN, 0, KEYEVENTF_KEYUP, 0)


def _copy_file_to_clipboard(file_path: Path) -> None:
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    escaped = str(file_path).replace("'", "''")
    subprocess.run(
        [
            "powershell",
            "-NoProfile",
            "-Command",
            f"Set-Clipboard -LiteralPath '{escaped}'",
        ],
        check=True,
        capture_output=True,
        creationflags=flags,
    )


def send_via_whatsapp_app(phone: str, caption: str, files: list[Path]) -> None:
    """Open WhatsApp Desktop chat for `phone`, send caption, then paste & send each file."""
    os.startfile(f"whatsapp://send?phone={phone}&text={quote(caption)}")
    time.sleep(6.0)

    hwnd = _find_whatsapp_window()
    _focus_hwnd(hwnd)
    time.sleep(0.8)
    _send_key_enter()  # Send caption text
    time.sleep(1.5)

    for fpath in files:
        _copy_file_to_clipboard(fpath)
        _focus_hwnd(hwnd)
        time.sleep(0.7)
        _send_keys_ctrl_v()
        time.sleep(3.0)
        _send_key_enter()
        time.sleep(0.8)
        # PDF attachment preview in WhatsApp Desktop often doesn't focus the caption box;
        # clicking the caption area and pressing Enter ensures it sends (safe no-op if already sent).
        if hwnd:
            left, top, right, bottom = _get_window_rect(hwnd)
            if right - left > 300 and bottom - top > 250:
                _click_at(right - 200, bottom - 115)
                time.sleep(0.3)
                _send_key_enter()
        time.sleep(2.0)


def main() -> int:
    parser = argparse.ArgumentParser(description="Daily Attendance A4 JPG & WhatsApp Sender")
    parser.add_argument(
        "--phones",
        default=",".join(DEFAULT_PHONES),
        help="Comma-separated WhatsApp phone numbers with country code",
    )
    parser.add_argument("--date", default="", help="Target date YYYY-MM-DD (default: today)")
    parser.add_argument("--no-send", action="store_true", help="Generate JPG only without sending")
    args = parser.parse_args()

    target_date = datetime.strptime(args.date, "%Y-%m-%d").date() if args.date else date.today()
    ap = _load_portable_module()
    sync_all_sources(ap)
    jpg_path = generate_daily_single_a4(ap, target_date)
    logger.info("Generated %s", jpg_path.name)
    print(f"JPG: {jpg_path}")

    if not args.no_send:
        phones = [p.strip() for p in args.phones.split(",") if p.strip()]
        caption = f"Daily Attendance\n{target_date:%d-%m-%Y}"
        for idx, phone in enumerate(phones):
            send_via_whatsapp_app(phone, caption, [jpg_path])
            logger.info("Sent JPG to WhatsApp %s", phone)
            if idx + 1 < len(phones):
                time.sleep(2.5)
    return 0


def launch_gui() -> int:
    """Launch the PyQt6 GUI for Daily Attendance Register & WhatsApp Sender."""
    import threading
    from PyQt6.QtCore import QDate, QObject, Qt, pyqtSignal
    from PyQt6.QtGui import QPixmap
    from PyQt6.QtWidgets import (
        QApplication,
        QDateEdit,
        QFrame,
        QHBoxLayout,
        QLabel,
        QLineEdit,
        QMainWindow,
        QPlainTextEdit,
        QPushButton,
        QScrollArea,
        QVBoxLayout,
        QWidget,
    )

    class _Bridge(QObject):
        log_msg = pyqtSignal(str)
        status_msg = pyqtSignal(str, bool)
        preview_ready = pyqtSignal(str)
        busy_changed = pyqtSignal(bool)

    class _QtLogHandler(logging.Handler):
        def __init__(self, bridge: _Bridge) -> None:
            super().__init__()
            self.bridge = bridge

        def emit(self, record: logging.LogRecord) -> None:
            try:
                self.bridge.log_msg.emit(self.format(record))
            except Exception:
                pass

    class DailyWhatsAppWindow(QMainWindow):
        """PyQt6 GUI for syncing attendance, generating daily A4 JPG, and sending via WhatsApp."""

        def __init__(self) -> None:
            super().__init__()
            self.setWindowTitle("Daily Attendance Register — A4 JPG & WhatsApp Sender")
            self.setMinimumSize(920, 620)
            self.resize(1120, 740)
            self.last_jpg: Path | None = None
            self.bridge = _Bridge(self)
            self.bridge.log_msg.connect(self._append_log)
            self.bridge.status_msg.connect(self._set_status)
            self.bridge.preview_ready.connect(self._show_preview)
            self.bridge.busy_changed.connect(self._set_busy)

            self._log_handler = _QtLogHandler(self.bridge)
            self._log_handler.setFormatter(logging.Formatter("%(asctime)s [%(levelname)s] %(message)s"))
            logger.addHandler(self._log_handler)

            self._build_ui()

        def closeEvent(self, event) -> None:  # noqa: N802
            logger.removeHandler(self._log_handler)
            super().closeEvent(event)

        def _build_ui(self) -> None:
            self.setStyleSheet(
                """
                QMainWindow, QWidget#Root { background: #F3F6FC; color: #182538; font-family: "Segoe UI", Arial; }
                QFrame#Card { background: #FFFFFF; border: 1px solid #D8E1ED; border-radius: 10px; }
                QLineEdit, QDateEdit { background: #FFFFFF; border: 1px solid #D8E1ED; border-radius: 6px; padding: 6px 10px; }
                QPushButton { background: #FFFFFF; border: 1px solid #D8E1ED; border-radius: 7px; padding: 7px 14px; font-weight: 600; }
                QPushButton:hover { background: #F8FAFD; }
                """
            )
            root = QWidget()
            root.setObjectName("Root")
            self.setCentralWidget(root)
            outer = QVBoxLayout(root)
            outer.setContentsMargins(16, 14, 16, 14)
            outer.setSpacing(12)

            # Top controls card
            ctrl_card = QFrame()
            ctrl_card.setObjectName("Card")
            ctrl_lay = QVBoxLayout(ctrl_card)
            ctrl_lay.setContentsMargins(16, 14, 16, 14)
            ctrl_lay.setSpacing(10)

            title = QLabel("Daily Attendance Register — A4 JPG & WhatsApp Sender")
            title.setStyleSheet("font-size: 16px; font-weight: 700; color: #17365D;")
            ctrl_lay.addWidget(title)

            form_row = QHBoxLayout()
            form_row.addWidget(QLabel("Date:"))
            self.date_edit = QDateEdit(QDate.currentDate())
            self.date_edit.setCalendarPopup(True)
            self.date_edit.setDisplayFormat("yyyy-MM-dd")
            form_row.addWidget(self.date_edit)

            form_row.addSpacing(12)
            form_row.addWidget(QLabel("WhatsApp Phones:"))
            self.phones_edit = QLineEdit(",".join(DEFAULT_PHONES))
            self.phones_edit.setPlaceholderText("Comma-separated with country code, e.g. 919167298798")
            form_row.addWidget(self.phones_edit, 1)
            ctrl_lay.addLayout(form_row)

            btn_row = QHBoxLayout()
            self.sync_btn = QPushButton("1. Sync Sources")
            self.sync_btn.setStyleSheet("background: #17365D; color: white; border: none;")
            self.sync_btn.clicked.connect(lambda: self._run_task(do_sync=True, do_gen=False, do_send=False))

            self.gen_btn = QPushButton("2. Generate A4 JPG")
            self.gen_btn.setStyleSheet("background: #2563EB; color: white; border: none;")
            self.gen_btn.clicked.connect(lambda: self._run_task(do_sync=False, do_gen=True, do_send=False))

            self.send_btn = QPushButton("3. Send via WhatsApp")
            self.send_btn.setStyleSheet("background: #059669; color: white; border: none;")
            self.send_btn.clicked.connect(lambda: self._run_task(do_sync=False, do_gen=True, do_send=True))

            self.all_btn = QPushButton("Run Full Pipeline (Sync + Generate + Send)")
            self.all_btn.setStyleSheet("background: #047857; color: white; border: none;")
            self.all_btn.clicked.connect(lambda: self._run_task(do_sync=True, do_gen=True, do_send=True))

            self.open_folder_btn = QPushButton("Open Export Folder")
            self.open_folder_btn.clicked.connect(self._open_export_folder)

            for b in (self.sync_btn, self.gen_btn, self.send_btn, self.all_btn, self.open_folder_btn):
                btn_row.addWidget(b)
            btn_row.addStretch()
            ctrl_lay.addLayout(btn_row)
            outer.addWidget(ctrl_card)

            # Split preview + log
            mid = QHBoxLayout()
            mid.setSpacing(12)

            prev_card = QFrame()
            prev_card.setObjectName("Card")
            prev_lay = QVBoxLayout(prev_card)
            prev_lay.setContentsMargins(12, 12, 12, 12)
            prev_lay.addWidget(QLabel("Generated A4 JPG Preview"))
            scroll = QScrollArea()
            scroll.setWidgetResizable(True)
            self.preview_lbl = QLabel("Click 'Generate A4 JPG' to preview today's register.")
            self.preview_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
            self.preview_lbl.setStyleSheet("color: #64748B; padding: 20px;")
            scroll.setWidget(self.preview_lbl)
            prev_lay.addWidget(scroll, 1)
            mid.addWidget(prev_card, 3)

            log_card = QFrame()
            log_card.setObjectName("Card")
            log_lay = QVBoxLayout(log_card)
            log_lay.setContentsMargins(12, 12, 12, 12)
            log_lay.addWidget(QLabel("Activity Log"))
            self.log_box = QPlainTextEdit()
            self.log_box.setReadOnly(True)
            self.log_box.setStyleSheet("background: #F8FAFD; border: 1px solid #D8E1ED; font-family: Consolas; font-size: 11px;")
            log_lay.addWidget(self.log_box, 1)
            mid.addWidget(log_card, 2)

            outer.addLayout(mid, 1)
            self._set_status("Ready", False)

        def _append_log(self, text: str) -> None:
            self.log_box.appendPlainText(text)

        def _set_status(self, text: str, is_error: bool) -> None:
            sb = self.statusBar()
            sb.setStyleSheet(
                f"QStatusBar {{ background: {'#DC2626' if is_error else '#17365D'}; color: white; font-weight: 600; padding: 4px 12px; }}"
            )
            sb.showMessage(text)

        def _set_busy(self, busy: bool) -> None:
            for b in (self.sync_btn, self.gen_btn, self.send_btn, self.all_btn):
                b.setEnabled(not busy)

        def _show_preview(self, jpg_str: str) -> None:
            self.last_jpg = Path(jpg_str)
            pix = QPixmap(jpg_str)
            if not pix.isNull():
                self.preview_lbl.setPixmap(pix.scaledToWidth(480, Qt.TransformationMode.SmoothTransformation))

        def _open_export_folder(self) -> None:
            try:
                ap = _load_portable_module()
                ap.EXPORT_DIR.mkdir(parents=True, exist_ok=True)
                os.startfile(str(ap.EXPORT_DIR))
            except Exception as exc:
                self._set_status(f"Open folder failed: {exc}", True)

        def _run_task(self, do_sync: bool, do_gen: bool, do_send: bool) -> None:
            qd = self.date_edit.date()
            target_date = date(qd.year(), qd.month(), qd.day())
            phones = [p.strip() for p in self.phones_edit.text().split(",") if p.strip()]
            self.bridge.busy_changed.emit(True)
            self.bridge.status_msg.emit("Running...", False)

            def worker() -> None:
                try:
                    ap = _load_portable_module()
                    if do_sync:
                        self.bridge.status_msg.emit("Syncing easyTimePro & ZKTeco LAN devices...", False)
                        sync_all_sources(ap)
                    jpg_path = self.last_jpg
                    if do_gen or (do_send and (jpg_path is None or not jpg_path.exists())):
                        self.bridge.status_msg.emit("Generating A4 JPG...", False)
                        jpg_path = generate_daily_single_a4(ap, target_date)
                        logger.info("Generated %s", jpg_path.name)
                        self.bridge.preview_ready.emit(str(jpg_path))
                    if do_send and jpg_path is not None:
                        caption = f"Daily Attendance\n{target_date:%d-%m-%Y}"
                        for idx, phone in enumerate(phones):
                            self.bridge.status_msg.emit(f"Sending to WhatsApp {phone}...", False)
                            send_via_whatsapp_app(phone, caption, [jpg_path])
                            logger.info("Sent JPG to WhatsApp %s", phone)
                            if idx + 1 < len(phones):
                                time.sleep(2.5)
                    self.bridge.status_msg.emit("Completed successfully.", False)
                except Exception as exc:
                    logger.exception("Task failed")
                    self.bridge.status_msg.emit(f"Error: {exc}", True)
                finally:
                    self.bridge.busy_changed.emit(False)

            threading.Thread(target=worker, daemon=True).start()

    app = QApplication.instance() or QApplication(sys.argv)
    win = DailyWhatsAppWindow()
    win.show()
    return app.exec()


def main() -> int:
    parser = argparse.ArgumentParser(description="Daily Attendance A4 JPG & WhatsApp Sender")
    parser.add_argument("--gui", action="store_true", help="Launch PyQt6 desktop GUI")
    parser.add_argument(
        "--phones",
        default=",".join(DEFAULT_PHONES),
        help="Comma-separated WhatsApp phone numbers with country code",
    )
    parser.add_argument("--date", default="", help="Target date YYYY-MM-DD (default: today)")
    parser.add_argument("--no-send", action="store_true", help="Generate JPG only without sending")
    args = parser.parse_args()

    if args.gui:
        return launch_gui()

    target_date = datetime.strptime(args.date, "%Y-%m-%d").date() if args.date else date.today()
    ap = _load_portable_module()
    sync_all_sources(ap)
    jpg_path = generate_daily_single_a4(ap, target_date)
    logger.info("Generated %s", jpg_path.name)
    print(f"JPG: {jpg_path}")

    if not args.no_send:
        phones = [p.strip() for p in args.phones.split(",") if p.strip()]
        caption = f"Daily Attendance\n{target_date:%d-%m-%Y}"
        for idx, phone in enumerate(phones):
            send_via_whatsapp_app(phone, caption, [jpg_path])
            logger.info("Sent JPG to WhatsApp %s", phone)
            if idx + 1 < len(phones):
                time.sleep(2.5)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
