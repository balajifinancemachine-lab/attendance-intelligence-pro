use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const WA_BRIDGE_ADDR: &str = "127.0.0.1:8769";

fn http_request_local(
    method: &str,
    path: &str,
    json_body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String)> {
    let addr: SocketAddr = WA_BRIDGE_ADDR
        .parse()
        .context("parse wa-bridge socket address")?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .with_context(|| format!("wa-bridge not reachable at http://{WA_BRIDGE_ADDR}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let body = json_body.unwrap_or("");
    let req = if json_body.is_some() {
        format!(
            "{method} {path} HTTP/1.0\r\nHost: {WA_BRIDGE_ADDR}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        format!(
            "{method} {path} HTTP/1.0\r\nHost: {WA_BRIDGE_ADDR}\r\nConnection: close\r\n\r\n"
        )
    };
    stream.write_all(req.as_bytes())?;

    let mut raw_bytes = Vec::new();
    stream.take(2 * 1024 * 1024).read_to_end(&mut raw_bytes)?;
    let raw = String::from_utf8_lossy(&raw_bytes);
    let (head, resp_body) = raw
        .split_once("\r\n\r\n")
        .or_else(|| raw.split_once("\n\n"))
        .unwrap_or((&raw, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, resp_body.to_string()))
}

pub fn check_wa_bridge_status() -> Result<String> {
    let (status, body) = http_request_local("GET", "/metrics", None, Duration::from_secs(5))?;
    if status != 200 {
        bail!("wa-bridge /metrics returned HTTP {status}");
    }
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let total = v.get("accounts").and_then(|a| a.as_array()).map(|a| a.len()).unwrap_or(0);
    let online = v
        .get("accounts")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|x| x.get("connected").and_then(|b| b.as_bool()).unwrap_or(false))
                .count()
        })
        .unwrap_or(0);
    match pick_connected_bridge_account(&body) {
        Some(acc) => Ok(format!(
            "wa-bridge ONLINE ({online}/{total} accounts connected; active sender: {acc})."
        )),
        None => bail!("wa-bridge reachable at http://{WA_BRIDGE_ADDR}, but {online}/{total} accounts connected."),
    }
}

fn pick_connected_bridge_account(metrics_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(metrics_json).ok()?;
    let accounts = v.get("accounts")?.as_array()?;
    let mut first_connected: Option<String> = None;
    for acc in accounts {
        let connected = acc.get("connected").and_then(|b| b.as_bool()).unwrap_or(false);
        let id = acc.get("acc_id").and_then(|s| s.as_str()).unwrap_or("").trim();
        if connected && !id.is_empty() {
            if id == "acc1" {
                return Some(id.to_string());
            }
            if first_connected.is_none() {
                first_connected = Some(id.to_string());
            }
        }
    }
    first_connected
}

fn send_via_wa_bridge(
    phone: &str,
    caption: &str,
    attachment_paths: &[&Path],
) -> Result<String> {
    let (m_status, m_body) = http_request_local("GET", "/metrics", None, Duration::from_secs(5))?;
    if m_status != 200 {
        bail!("wa-bridge /metrics returned HTTP {m_status}");
    }
    let acc_id = pick_connected_bridge_account(&m_body).ok_or_else(|| {
        anyhow::anyhow!("wa-bridge is running, but no WhatsApp account is currently connected")
    })?;

    let send_one = |msg: &str, img: Option<&Path>| -> Result<()> {
        let mut payload = serde_json::Map::new();
        payload.insert("phone".to_string(), serde_json::json!(phone));
        payload.insert("message".to_string(), serde_json::json!(msg));
        payload.insert("separate_caption".to_string(), serde_json::json!(false));
        if let Some(p) = img {
            payload.insert(
                "image_path".to_string(),
                serde_json::json!(p.to_string_lossy().to_string()),
            );
        }
        let body = serde_json::to_string(&payload)?;
        let route = format!("/accounts/{acc_id}/send");
        let (code, resp) = http_request_local("POST", &route, Some(&body), Duration::from_secs(60))?;
        let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap_or_default();
        let ok = parsed.get("ok").and_then(|b| b.as_bool()).unwrap_or(false);
        if code == 200 && ok {
            Ok(())
        } else {
            let err = parsed
                .get("error")
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&resp);
            bail!("wa-bridge ({acc_id}) send failed (HTTP {code}): {err}");
        }
    };

    if attachment_paths.is_empty() {
        send_one(caption, None)?;
    } else {
        for (idx, &fpath) in attachment_paths.iter().enumerate() {
            let msg = if idx == 0 { caption } else { "" };
            send_one(msg, Some(fpath))?;
        }
    }
    Ok(acc_id)
}

#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    mouse_event, MapVirtualKeyW, SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
};
#[cfg(windows)]
use windows_sys::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetCursorPos,
    SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOWNORMAL,
};

#[cfg(windows)]
extern "system" {
    fn OpenInputDesktop(dwFlags: u32, fInherit: i32, dwDesiredAccess: u32) -> HANDLE;
    fn CloseDesktop(hDesktop: HANDLE) -> i32;
}

#[cfg(windows)]
fn get_process_image_path(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok != 0 && size > 0 {
            String::from_utf16_lossy(&buf[..size as usize])
        } else {
            String::new()
        }
    }
}

#[cfg(windows)]
fn exe_name_lower(path_str: &str) -> String {
    Path::new(path_str)
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default()
}

#[cfg(windows)]
fn get_parent_pid_map() -> HashMap<u32, u32> {
    let mut mapping = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE || snap.is_null() {
            return mapping;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                mapping.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    mapping
}

#[cfg(windows)]
struct EnumState {
    prefer_pid: Option<u32>,
    parent_map: HashMap<u32, u32>,
    webview_hits: Vec<isize>,
    root_hits: Vec<isize>,
}

#[cfg(windows)]
unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
    if IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return 1;
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
    if copied <= 0 {
        return 1;
    }
    let title = String::from_utf16_lossy(&buf[..copied as usize])
        .trim()
        .to_lowercase();
    if !title.contains("whatsapp") {
        return 1;
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    let exe_path = get_process_image_path(pid).to_lowercase();
    let exe_name = exe_name_lower(&exe_path);

    const BROWSER_EXES: &[&str] = &[
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
    ];
    if BROWSER_EXES.contains(&exe_name.as_str()) {
        return 1;
    }

    let state = &mut *(lparam as *mut EnumState);
    let hwnd_val = hwnd as isize;

    if exe_name == "msedgewebview2.exe" {
        let ppid = state.parent_map.get(&pid).copied().unwrap_or(0);
        let p_exe = if ppid != 0 {
            get_process_image_path(ppid).to_lowercase()
        } else {
            String::new()
        };
        if p_exe.contains("whatsapp")
            && (state.prefer_pid.is_none()
                || state.prefer_pid == Some(ppid)
                || state.prefer_pid == Some(pid))
        {
            state.webview_hits.push(hwnd_val);
        }
    } else if exe_name.contains("whatsapp")
        && (state.prefer_pid.is_none() || state.prefer_pid == Some(pid))
    {
        state.root_hits.push(hwnd_val);
    }

    1
}

#[cfg(windows)]
fn find_whatsapp_window_with_pid(prefer_pid: Option<u32>) -> Option<isize> {
    let mut state = EnumState {
        prefer_pid,
        parent_map: get_parent_pid_map(),
        webview_hits: Vec::new(),
        root_hits: Vec::new(),
    };
    unsafe {
        EnumWindows(
            Some(enum_windows_cb),
            (&mut state as *mut EnumState) as LPARAM,
        );
    }
    state
        .webview_hits
        .into_iter()
        .next()
        .or_else(|| state.root_hits.into_iter().next())
}

pub fn find_whatsapp_window() -> Option<isize> {
    #[cfg(windows)]
    {
        find_whatsapp_window_with_pid(None)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn resolve_active_whatsapp_hwnd(timeout_secs: f64) -> Result<isize> {
    let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs);
    while Instant::now() < deadline {
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.is_null() {
                let mut fg_pid: u32 = 0;
                GetWindowThreadProcessId(fg, &mut fg_pid);
                let fg_exe = exe_name_lower(&get_process_image_path(fg_pid));
                if fg_exe == "msedgewebview2.exe" {
                    let parent_map = get_parent_pid_map();
                    let ppid = parent_map.get(&fg_pid).copied().unwrap_or(0);
                    let p_exe = get_process_image_path(ppid).to_lowercase();
                    if p_exe.contains("whatsapp") {
                        return Ok(fg as isize);
                    }
                } else if fg_exe.contains("whatsapp") {
                    return Ok(find_whatsapp_window_with_pid(Some(fg_pid)).unwrap_or(fg as isize));
                }
            }
        }
        thread::sleep(Duration::from_millis(400));
    }

    find_whatsapp_window().ok_or_else(|| {
        anyhow::anyhow!(
            "WhatsApp Desktop window not found. Please open and sign in to WhatsApp Desktop first."
        )
    })
}

#[cfg(windows)]
fn is_desktop_unlocked() -> bool {
    unsafe {
        let h_desk = OpenInputDesktop(0, 0, 0x0001);
        if h_desk.is_null() {
            return false;
        }
        CloseDesktop(h_desk);
        true
    }
}

pub fn focus_hwnd(hwnd_val: isize) -> Result<()> {
    #[cfg(windows)]
    {
        if !is_desktop_unlocked() {
            bail!("Windows desktop is locked or asleep; WhatsApp Desktop cannot receive input.");
        }
        let hwnd = hwnd_val as HWND;
        unsafe {
            for _ in 0..3 {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                let fg = GetForegroundWindow();
                let curr_tid = GetCurrentThreadId();
                let fg_tid = if !fg.is_null() {
                    GetWindowThreadProcessId(fg, std::ptr::null_mut())
                } else {
                    0
                };
                let target_tid = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());

                let attached_fg =
                    fg_tid != 0 && fg_tid != curr_tid && AttachThreadInput(curr_tid, fg_tid, 1) != 0;
                let attached_tgt = target_tid != 0
                    && target_tid != curr_tid
                    && AttachThreadInput(curr_tid, target_tid, 1) != 0;

                BringWindowToTop(hwnd);
                SetForegroundWindow(hwnd);
                SetFocus(hwnd);

                if attached_tgt {
                    AttachThreadInput(curr_tid, target_tid, 0);
                }
                if attached_fg {
                    AttachThreadInput(curr_tid, fg_tid, 0);
                }

                thread::sleep(Duration::from_millis(250));
                let new_fg = GetForegroundWindow();
                if new_fg == hwnd {
                    return Ok(());
                }
                if !new_fg.is_null() {
                    let mut fg_pid: u32 = 0;
                    let mut tgt_pid: u32 = 0;
                    GetWindowThreadProcessId(new_fg, &mut fg_pid);
                    GetWindowThreadProcessId(hwnd, &mut tgt_pid);
                    if fg_pid == tgt_pid {
                        return Ok(());
                    }
                    let fg_exe = exe_name_lower(&get_process_image_path(fg_pid));
                    if matches!(
                        fg_exe.as_str(),
                        "msedgewebview2.exe" | "whatsapp.root.exe" | "whatsapp.exe"
                    ) {
                        return Ok(());
                    }
                }
            }
        }
        bail!("Could not bring WhatsApp Desktop to the foreground (Windows focus lock).")
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_val;
        bail!("WhatsApp Desktop automation is only supported on Windows.")
    }
}

#[cfg(windows)]
fn send_vk(vk: u16, key_up: bool) {
    unsafe {
        let flags = if key_up { KEYEVENTF_KEYUP } else { 0 };
        let scan = MapVirtualKeyW(vk as u32, 0) as u16;
        let inp = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let sent = SendInput(1, &inp, std::mem::size_of::<INPUT>() as i32);
        if sent != 1 {
            log::warn!("SendInput(vk=0x{:X}, up={}) returned {}", vk, key_up, sent);
        }
    }
}

#[cfg(windows)]
fn get_window_rect(hwnd_val: isize) -> (i32, i32, i32, i32) {
    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        GetWindowRect(hwnd_val as HWND, &mut rect);
        (rect.left, rect.top, rect.right, rect.bottom)
    }
}

#[cfg(windows)]
fn click_at(x: i32, y: i32) {
    unsafe {
        SetCursorPos(x, y);
        thread::sleep(Duration::from_millis(50));
        mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
        thread::sleep(Duration::from_millis(50));
        mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
    }
}

#[cfg(windows)]
fn send_keys_ctrl_v() {
    const VK_CONTROL: u16 = 0x11;
    const VK_V: u16 = 0x56;
    send_vk(VK_CONTROL, false);
    send_vk(VK_V, false);
    thread::sleep(Duration::from_millis(50));
    send_vk(VK_V, true);
    send_vk(VK_CONTROL, true);
}

#[cfg(windows)]
fn send_key_enter() {
    const VK_RETURN: u16 = 0x0D;
    send_vk(VK_RETURN, false);
    thread::sleep(Duration::from_millis(50));
    send_vk(VK_RETURN, true);
}

fn copy_file_to_clipboard(file_path: &Path) -> Result<()> {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let escaped = file_path.to_string_lossy().replace('\'', "''");
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("Set-Clipboard -LiteralPath '{escaped}'"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("launch powershell Set-Clipboard")?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        bail!("Set-Clipboard failed: {}", err.trim());
    }
    Ok(())
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", b));
            }
        }
    }
    out
}

#[cfg(windows)]
fn open_uri(uri: &str) -> Result<()> {
    let wide_op: Vec<u16> = "open\0".encode_utf16().collect();
    let wide_uri: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide_op.as_ptr(),
            wide_uri.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res as isize) <= 32 {
        bail!("ShellExecuteW failed for WhatsApp URI (code {})", res as isize);
    }
    Ok(())
}

pub fn send_via_whatsapp_app(
    phone: &str,
    caption: &str,
    attachment_paths: &[&Path],
) -> Result<()> {
    for &fpath in attachment_paths {
        if !fpath.exists() {
            bail!("Attachment not found: {}", fpath.display());
        }
    }

    // Strictly use the lightweight Multi-Device wa-bridge (shared with the WHATSAPP app).
    // Microsoft Store WhatsApp Desktop is intentionally not used.
    let acc_id = send_via_wa_bridge(phone, caption, attachment_paths).with_context(|| {
        "Cannot send via WhatsApp Multi-Device bridge (wa-bridge on http://127.0.0.1:8769). Start the WHATSAPP app/bridge and ensure at least one account is logged in."
    })?;
    log::info!("Sent via wa-bridge account '{}' to {}", acc_id, phone);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pick_connected_bridge_account() {
        let j = r#"{"accounts":[{"acc_id":"acc2","connected":true},{"acc_id":"acc1","connected":true}]}"#;
        assert_eq!(pick_connected_bridge_account(j).as_deref(), Some("acc1"));
        let j2 = r#"{"accounts":[{"acc_id":"acc1","connected":false},{"acc_id":"acc3","connected":true}]}"#;
        assert_eq!(pick_connected_bridge_account(j2).as_deref(), Some("acc3"));
        let j3 = r#"{"accounts":[{"acc_id":"acc1","connected":false}]}"#;
        assert_eq!(pick_connected_bridge_account(j3), None);
    }

    #[test]
    fn test_percent_encode() {
        assert_eq!(
            percent_encode("Daily Attendance\n21-12-2026"),
            "Daily%20Attendance%0A21-12-2026"
        );
    }

    #[test]
    fn test_find_whatsapp_window_no_panic() {
        let _ = find_whatsapp_window();
    }

    #[test]
    fn test_pick_connected_bridge_account_prefers_acc1() {
        let json = r#"{"ok":true,"accounts":[
            {"acc_id":"acc2","connected":true},
            {"acc_id":"acc1","connected":true}
        ]}"#;
        assert_eq!(pick_connected_bridge_account(json).as_deref(), Some("acc1"));

        let fallback = r#"{"ok":true,"accounts":[
            {"acc_id":"acc1","connected":false},
            {"acc_id":"acc3","connected":true}
        ]}"#;
        assert_eq!(pick_connected_bridge_account(fallback).as_deref(), Some("acc3"));

        let none = r#"{"ok":true,"accounts":[{"acc_id":"acc1","connected":false}]}"#;
        assert_eq!(pick_connected_bridge_account(none), None);
    }
}
