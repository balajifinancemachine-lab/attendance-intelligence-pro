# Attendance Register Pro

Pure-Rust desktop app (embedded WebView2 UI) for ZKTeco LAN & easyTimePro/BioTime PostgreSQL attendance sync, A4 PDF/JPG report generation, and scheduled WhatsApp delivery via `wa-bridge`.

## Build & Run
```powershell
cargo test --release
cargo build --release
.\target\release\attendance_register.exe
```

## CLI Modes (Windows Task Scheduler)
- `--daily-report [--date YYYY-MM-DD] [--phones 91...,91...] [--no-send]` — syncs sources, generates A4 daily JPG, sends via authenticated `wa-bridge` (`127.0.0.1:8769`).
- `--monthly-report [--month YYYY-MM] [--phones 91...,91...] [--no-send]` — generates previous month's all-staff PDF and sends via `wa-bridge`.
- Task installation uses PowerShell Scheduled Tasks with `StartWhenAvailable` and `WakeToRun` so missed reports run when the PC wakes.
- Reads `wa-bridge` bearer token automatically from `WHATSAPP\data\.bridge_token` (or `WA_BRIDGE_TOKEN`).
