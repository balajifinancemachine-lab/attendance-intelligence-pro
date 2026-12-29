use crate::config::AppConfig;
use crate::db::{get_saved_devices, open_db};
use crate::models::{SavedDevice, SyncSummary};
use crate::pg::sync_from_easytime_db;
use anyhow::{bail, Context, Result};
use chrono::{Local, NaiveDate, NaiveDateTime};
use rusqlite::params;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::process::Command;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub(crate) fn make_commkey(key: u32, session_id: u16, ticks: u8) -> [u8; 4] {
    let mut k: u32 = 0;
    for i in 0..32 {
        k = if (key & (1 << i)) != 0 {
            (k << 1) | 1
        } else {
            k << 1
        };
    }
    k = k.wrapping_add(session_id as u32);
    let mut b = k.to_le_bytes();
    b[0] ^= b'Z';
    b[1] ^= b'K';
    b[2] ^= b'S';
    b[3] ^= b'O';
    [b[2] ^ ticks, b[3] ^ ticks, ticks, b[1] ^ ticks]
}

pub(crate) fn create_zk_packet(cmd: u16, session_id: u16, reply_id: u16, data: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + data.len());
    buf.extend_from_slice(&cmd.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&session_id.to_le_bytes());
    buf.extend_from_slice(&reply_id.to_le_bytes());
    buf.extend_from_slice(data);

    let mut chk: u32 = 0;
    let mut i = 0;
    while i + 1 < buf.len() {
        chk += u16::from_le_bytes([buf[i], buf[i + 1]]) as u32;
        i += 2;
    }
    if i < buf.len() {
        chk += u16::from_le_bytes([buf[i], 0]) as u32;
    }
    chk = (chk & 0xFFFF) + (chk >> 16);
    chk = (!chk) & 0xFFFF;
    let chk_bytes = (chk as u16).to_le_bytes();
    buf[2] = chk_bytes[0];
    buf[3] = chk_bytes[1];

    let mut pkt = Vec::with_capacity(8 + buf.len());
    pkt.extend_from_slice(b"\x50\x50\x82\x7d");
    pkt.extend_from_slice(&(buf.len() as u32).to_le_bytes());
    pkt.extend_from_slice(&buf);
    pkt
}

fn recv_zk_packet(stream: &mut TcpStream) -> Result<(u16, u16, u16, Vec<u8>)> {
    let mut hdr = [0u8; 8];
    stream.read_exact(&mut hdr).context("read ZKTeco header")?;
    if &hdr[..4] != b"\x50\x50\x82\x7d" {
        bail!("Invalid ZKTeco packet header");
    }
    let length = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if !(8..=16 * 1024 * 1024).contains(&length) {
        bail!("Invalid ZKTeco packet length: {length}");
    }
    let mut data = vec![0u8; length];
    stream.read_exact(&mut data).context("read ZKTeco payload")?;
    let cmd = u16::from_le_bytes([data[0], data[1]]);
    let sess = u16::from_le_bytes([data[4], data[5]]);
    let rep = u16::from_le_bytes([data[6], data[7]]);
    Ok((cmd, sess, rep, data[8..].to_vec()))
}

pub(crate) fn decode_zk_time(val: u32) -> Option<NaiveDateTime> {
    if val == 0 {
        return None;
    }
    let raw_val = val;
    let mut v = val;
    let sec = v % 60;
    v /= 60;
    let minute = v % 60;
    v /= 60;
    let hour = v % 24;
    v /= 24;
    let day = (v % 31) + 1;
    v /= 31;
    let month = (v % 12) + 1;
    v /= 12;
    let year = (v as i32) + 2000;

    match NaiveDate::from_ymd_opt(year, month, day).and_then(|d| d.and_hms_opt(hour, minute, sec))
    {
        Some(dt) => Some(dt),
        None => {
            log::warn!("Skipping invalid ZKTeco timestamp value: {}", raw_val);
            None
        }
    }
}

fn decode_text(raw: &[u8]) -> String {
    let cleaned = match raw.iter().position(|&b| b == 0) {
        Some(idx) => &raw[..idx],
        None => raw,
    };
    match std::str::from_utf8(cleaned) {
        Ok(s) => s.trim().to_string(),
        Err(_) => cleaned.iter().map(|&b| b as char).collect::<String>().trim().to_string(),
    }
}

fn zk_connect_with_timeouts(
    ip: &str,
    port: u16,
    commkey: u32,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<(TcpStream, u16, u16)> {
    let addr: SocketAddr = format!("{ip}:{port}")
        .parse()
        .with_context(|| format!("Invalid address {ip}:{port}"))?;
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .with_context(|| format!("Connect failed to {ip}:{port}"))?;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(io_timeout))?;
    stream.set_write_timeout(Some(io_timeout))?;

    stream.write_all(&create_zk_packet(1000, 0, 0, &[]))?;
    let (mut cmd, mut sess, mut rep, _) = recv_zk_packet(&mut stream)?;
    if cmd == 2005 {
        rep = rep.wrapping_add(1);
        let key_bytes = make_commkey(commkey, sess, 50);
        stream.write_all(&create_zk_packet(1102, sess, rep, &key_bytes))?;
        let resp = recv_zk_packet(&mut stream)?;
        cmd = resp.0;
        sess = resp.1;
        rep = resp.2;
    }
    if cmd != 2000 {
        bail!("Auth failed on {ip}:{port} (code {cmd})");
    }
    Ok((stream, sess, rep))
}

fn zk_connect(ip: &str, port: u16, commkey: u32, timeout: Duration) -> Result<(TcpStream, u16, u16)> {
    zk_connect_with_timeouts(ip, port, commkey, timeout, timeout)
}

fn get_opt(stream: &mut TcpStream, sess: u16, rep: &mut u16, opt_name: &[u8]) -> Result<String> {
    *rep = rep.wrapping_add(1);
    stream.write_all(&create_zk_packet(11, sess, *rep, opt_name))?;
    let (rcmd, _, _, rpayload) = recv_zk_packet(stream)?;
    if rcmd == 2000 {
        if let Some(pos) = rpayload.iter().position(|&b| b == b'=') {
            return Ok(decode_text(&rpayload[pos + 1..]));
        }
    }
    Ok(String::new())
}

pub fn probe_zk_device(ip: &str, port: u16, commkey: u32) -> Result<SavedDevice> {
    // Single-socket handshake with short connect timeout avoids confusing single-session firmware
    // and cuts discovery latency in half compared to connect-drop-reconnect.
    let (mut stream, sess, mut rep) = zk_connect_with_timeouts(
        ip,
        port,
        commkey,
        Duration::from_millis(500),
        Duration::from_millis(2500),
    )?;
    let sn_raw = get_opt(&mut stream, sess, &mut rep, b"~SerialNumber\x00").unwrap_or_default();
    let sn = if sn_raw.is_empty() {
        format!("ZK-{ip}")
    } else {
        sn_raw
    };
    let name_raw = get_opt(&mut stream, sess, &mut rep, b"~DeviceName\x00").unwrap_or_default();
    let name = if name_raw.is_empty() {
        "ZKTeco Terminal".to_string()
    } else {
        name_raw
    };

    let mut user_count = 0i64;
    let mut log_count = 0i64;
    rep = rep.wrapping_add(1);
    stream.write_all(&create_zk_packet(50, sess, rep, &[]))?;
    if let Ok((rcmd, _, _, rpayload)) = recv_zk_packet(&mut stream) {
        if rcmd == 2000 && rpayload.len() >= 36 {
            user_count = u32::from_le_bytes([
                rpayload[16],
                rpayload[17],
                rpayload[18],
                rpayload[19],
            ]) as i64;
            log_count = u32::from_le_bytes([
                rpayload[32],
                rpayload[33],
                rpayload[34],
                rpayload[35],
            ]) as i64;
        }
    }
    let _ = stream.write_all(&create_zk_packet(1001, sess, rep.wrapping_add(1), &[]));

    Ok(SavedDevice {
        sn,
        ip: ip.to_string(),
        name,
        user_count,
        log_count,
        last_sync: "-".to_string(),
    })
}

fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // RFC1918 private LAN ranges only (skip loopback, APIPA 169.254.x.x, TUN/benchmark 198.18.x.x).
    (o[0] == 192 && o[1] == 168)
        || o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
}

fn is_usable_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] != 127
        && !(o[0] == 169 && o[1] == 254)
        && !(o[0] == 198 && (o[1] == 18 || o[1] == 19))
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_broadcast()
}

fn parse_ipv4_from_line(line: &str) -> Option<Ipv4Addr> {
    // Locale-independent IPv4 extraction from `ipconfig` / `arp -a` lines.
    for token in line.split(|c: char| !c.is_ascii_digit() && c != '.') {
        if token.len() < 7 {
            continue;
        }
        if let Ok(v4) = token.parse::<Ipv4Addr>() {
            if is_usable_ipv4(v4) {
                return Some(v4);
            }
        }
    }
    None
}

fn arp_neighbor_ips() -> Vec<String> {
    let mut out_ips = Vec::new();
    let mut seen = HashSet::new();
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = Command::new("arp")
            .arg("-a")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                if !line.to_ascii_lowercase().contains("dynamic") {
                    continue;
                }
                if let Some(v4) = parse_ipv4_from_line(line) {
                    if is_private_lan_ipv4(v4) {
                        let s = v4.to_string();
                        if seen.insert(s.clone()) {
                            out_ips.push(s);
                        }
                    }
                }
            }
        }
    }
    out_ips
}

fn local_subnets() -> Vec<[u8; 3]> {
    let mut ips: HashSet<Ipv4Addr> = HashSet::new();

    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(SocketAddr::V4(addr)) = sock.local_addr() {
                if is_usable_ipv4(*addr.ip()) {
                    ips.insert(*addr.ip());
                }
            }
        }
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = Command::new("ipconfig")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let lower = line.to_ascii_lowercase();
                if lower.contains("ipv4") || lower.contains("ip address") {
                    if let Some(colon_pos) = line.rfind(':') {
                        let candidate = line[colon_pos + 1..].trim();
                        if let Ok(IpAddr::V4(v4)) = candidate.parse::<IpAddr>() {
                            if is_usable_ipv4(v4) {
                                ips.insert(v4);
                            }
                        } else if let Some(v4) = parse_ipv4_from_line(&line[colon_pos + 1..]) {
                            ips.insert(v4);
                        }
                    }
                }
            }
        }
    }

    let mut ip_list: Vec<Ipv4Addr> = ips.into_iter().collect();
    // Prefer RFC1918 LANs (192.168.x.x first, then 172.16-31.x.x, then 10.x.x.x).
    let has_private = ip_list.iter().any(|ip| is_private_lan_ipv4(*ip));
    if has_private {
        ip_list.retain(|ip| is_private_lan_ipv4(*ip));
    }
    ip_list.sort_by_key(|ip| {
        let o = ip.octets();
        let prio = if o[0] == 192 && o[1] == 168 {
            0u8
        } else if o[0] == 172 && (16..=31).contains(&o[1]) {
            1u8
        } else if o[0] == 10 {
            2u8
        } else {
            3u8
        };
        (prio, o)
    });

    let mut seen = HashSet::new();
    let mut nets = Vec::new();
    for ip in ip_list {
        let o = ip.octets();
        let prefix = [o[0], o[1], o[2]];
        if seen.insert(prefix) {
            nets.push(prefix);
        }
    }
    nets
}

fn persist_discovered_devices(devices: &[SavedDevice]) -> Result<()> {
    if devices.is_empty() {
        return Ok(());
    }
    let mut conn = open_db()?;
    let tx = conn.transaction()?;
    for dev in devices {
        tx.execute(
            "INSERT INTO devices (sn, ip, name, user_count, log_count)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(sn) DO UPDATE SET
                 ip = excluded.ip, name = excluded.name,
                 user_count = excluded.user_count, log_count = excluded.log_count",
            params![dev.sn, dev.ip, dev.name, dev.user_count, dev.log_count],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn scan_lan_devices(port: u16, commkey: u32) -> Result<Vec<SavedDevice>> {
    scan_lan_devices_with_hint(port, commkey, "")
}

pub fn scan_lan_devices_with_hint(
    port: u16,
    commkey: u32,
    manual_ip: &str,
) -> Result<Vec<SavedDevice>> {
    let start = std::time::Instant::now();
    let mut priority_ips: Vec<String> = Vec::new();
    let mut seen_ips: HashSet<String> = HashSet::new();

    let push_ip = |ip: String, list: &mut Vec<String>, seen: &mut HashSet<String>| {
        let trimmed = ip.trim().to_string();
        if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
            list.push(trimmed);
        }
    };

    // 1. Saved devices from SQLite (highest priority).
    if let Ok(saved) = get_saved_devices() {
        for dev in saved {
            push_ip(dev.ip, &mut priority_ips, &mut seen_ips);
        }
    }
    // 2. Manual device IP hint from settings.
    if !manual_ip.trim().is_empty() {
        push_ip(manual_ip.to_string(), &mut priority_ips, &mut seen_ips);
    }
    // 3. Dynamic ARP cache neighbors on private LAN subnets.
    for ip in arp_neighbor_ips() {
        push_ip(ip, &mut priority_ips, &mut seen_ips);
    }

    let subnets = local_subnets();
    log::info!(
        "LAN scan starting: port={}, {} priority candidate(s), {} subnet(s): {:?}",
        port,
        priority_ips.len(),
        subnets.len(),
        subnets
    );

    let mut candidate_ips = priority_ips;
    for prefix in &subnets {
        for host in 1u8..=254u8 {
            let ip = format!("{}.{}.{}.{}", prefix[0], prefix[1], prefix[2], host);
            if seen_ips.insert(ip.clone()) {
                candidate_ips.push(ip);
            }
        }
    }

    use rayon::prelude::*;
    let worker_count = 32.min(candidate_ips.len().max(1));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(worker_count)
        .build()
        .context("build LAN scan thread pool")?;
    let found_vec: Vec<_> = pool.install(|| {
        candidate_ips
            .par_iter()
            .filter_map(|ip| match probe_zk_device(ip, port, commkey) {
                Ok(dev) => {
                    log::info!(
                        "Discovered ZKTeco device: {} ({}) at {} [{} users, {} logs]",
                        dev.name,
                        dev.sn,
                        dev.ip,
                        dev.user_count,
                        dev.log_count
                    );
                    Some(dev)
                }
                Err(_) => None,
            })
            .collect()
    });

    // Deduplicate by serial number (in case reachable over multiple routes/interfaces).
    let mut seen_sn = HashSet::new();
    let mut devices = Vec::new();
    for dev in found_vec {
        if seen_sn.insert(dev.sn.clone()) {
            devices.push(dev);
        }
    }

    persist_discovered_devices(&devices)?;
    log::info!(
        "LAN scan finished in {}ms: {} device(s) found across {} candidate IP(s).",
        start.elapsed().as_millis(),
        devices.len(),
        candidate_ips.len()
    );

    Ok(devices)
}

fn read_zk_bulk(
    stream: &mut TcpStream,
    sess: u16,
    rep: &mut u16,
    cmd: u16,
    payload: &[u8],
) -> Result<Vec<u8>> {
    *rep = rep.wrapping_add(1);
    stream.write_all(&create_zk_packet(cmd, sess, *rep, payload))?;
    let (rcmd, _, _, rp) = recv_zk_packet(stream)?;
    if rcmd == 1500 && rp.len() >= 4 {
        let sz = u32::from_le_bytes([rp[0], rp[1], rp[2], rp[3]]) as usize;
        if sz > 16 * 1024 * 1024 {
            bail!("ZKTeco bulk response too large: {sz} bytes");
        }
        let mut buf = Vec::with_capacity(sz.min(1024 * 1024));
        let mut completed = true;
        while buf.len() < sz {
            let (c, _, _, p) = recv_zk_packet(stream)?;
            if c == 1501 {
                if p.is_empty() || buf.len().saturating_add(p.len()) > 16 * 1024 * 1024 {
                    completed = false;
                    break;
                }
                buf.extend_from_slice(&p);
            } else {
                completed = false;
                break;
            }
        }
        if completed {
            let _ = recv_zk_packet(stream);
        } else {
            bail!(
                "Incomplete ZKTeco bulk read for cmd {cmd}: received {} of {sz} bytes",
                buf.len()
            );
        }
        return Ok(if buf.len() > 4 { buf[4..].to_vec() } else { Vec::new() });
    }
    if rcmd == 2000 && rp.len() > 4 {
        return Ok(rp[4..].to_vec());
    }
    bail!("Unexpected ZKTeco reply code {rcmd} (len={}) for cmd {cmd}", rp.len())
}

fn sync_device_detailed(
    ip: &str,
    port: u16,
    commkey: u32,
) -> Result<(String, usize, usize, usize)> {
    let (mut stream, sess, mut rep) = zk_connect(ip, port, commkey, Duration::from_secs(10))?;

    let sn_raw = get_opt(&mut stream, sess, &mut rep, b"~SerialNumber\x00").unwrap_or_default();
    let sn = if sn_raw.is_empty() {
        format!("ZK-{ip}")
    } else {
        sn_raw
    };
    let name_raw = get_opt(&mut stream, sess, &mut rep, b"~DeviceName\x00").unwrap_or_default();
    let name = if name_raw.is_empty() {
        "ZKTeco Terminal".to_string()
    } else {
        name_raw
    };

    let mut users: Vec<(String, String)> = Vec::new();
    let raw_u = read_zk_bulk(&mut stream, sess, &mut rep, 9, b"\x05")
        .with_context(|| format!("failed reading users from ZKTeco {ip}:{port}"))?;
    for chunk in raw_u.as_chunks::<72>().0 {
        // <HB8s24sIB8s24s: uname at 11..35, uid at 48..72
        let uname = decode_text(&chunk[11..35]);
        let pin = decode_text(&chunk[48..72]);
        if !pin.is_empty() {
            users.push((
                pin.clone(),
                if uname.is_empty() {
                    format!("Employee {pin}")
                } else {
                    uname
                },
            ));
        }
    }

    let mut records: Vec<(String, String)> = Vec::new();
    let raw_a = read_zk_bulk(&mut stream, sess, &mut rep, 13, &[])
        .with_context(|| format!("failed reading attendance logs from ZKTeco {ip}:{port}"))?;
    if !raw_a.is_empty() {
        if raw_a.len().is_multiple_of(40) {
            for chunk in raw_a.as_chunks::<40>().0 {
                let pin = decode_text(&chunk[2..26]);
                let ts = u32::from_le_bytes([chunk[27], chunk[28], chunk[29], chunk[30]]);
                if !pin.is_empty() {
                    if let Some(dt) = decode_zk_time(ts) {
                        records.push((pin, dt.format("%Y-%m-%d %H:%M:%S").to_string()));
                    }
                }
            }
        } else if raw_a.len().is_multiple_of(16) {
            for chunk in raw_a.as_chunks::<16>().0 {
                let uid = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let ts = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                if uid != 0 {
                    if let Some(dt) = decode_zk_time(ts) {
                        records.push((uid.to_string(), dt.format("%Y-%m-%d %H:%M:%S").to_string()));
                    }
                }
            }
        } else if raw_a.len().is_multiple_of(8) {
            for chunk in raw_a.as_chunks::<8>().0 {
                let uid = u16::from_le_bytes([chunk[0], chunk[1]]);
                let ts = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                if uid != 0 {
                    if let Some(dt) = decode_zk_time(ts) {
                        records.push((uid.to_string(), dt.format("%Y-%m-%d %H:%M:%S").to_string()));
                    }
                }
            }
        } else {
            anyhow::bail!(
                "Unexpected attendance payload length {} from ZKTeco {ip}:{port} (not divisible by 40, 16, or 8)",
                raw_a.len()
            );
        }
    }

    let _ = stream.write_all(&create_zk_packet(1001, sess, rep.wrapping_add(1), &[]));

    let now_str = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut conn = open_db()?;
    let tx = conn.transaction()?;

    if !users.is_empty() {
        let mut stmt = tx.prepare(
            "INSERT INTO employees (emp_code, name) VALUES (?1, ?2)
             ON CONFLICT(emp_code) DO UPDATE SET name = CASE
                 WHEN excluded.name != '' AND excluded.name NOT LIKE 'Employee %'
                      THEN excluded.name
                 WHEN employees.name = '' OR employees.name LIKE 'Employee %'
                      THEN excluded.name
                 ELSE employees.name
             END",
        )?;
        for (pin, uname) in &users {
            stmt.execute(params![pin, uname])?;
        }
    }

    let mut new_logs = 0usize;
    if !records.is_empty() {
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO transactions (emp_code, punch_time, terminal_sn, synced_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (pin, punch_str) in &records {
            new_logs += stmt.execute(params![pin, punch_str, sn, now_str])?;
        }
    }

    tx.execute(
        "INSERT INTO devices (sn, ip, name, user_count, log_count, last_sync)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(sn) DO UPDATE SET
             ip = excluded.ip, name = excluded.name,
             user_count = excluded.user_count, log_count = excluded.log_count,
             last_sync = excluded.last_sync",
        params![
            sn,
            ip,
            name,
            users.len() as i64,
            records.len() as i64,
            now_str
        ],
    )?;
    tx.commit()?;

    Ok((sn, users.len(), records.len(), new_logs))
}

pub fn sync_device(ip: &str, port: u16, commkey: u32) -> Result<(usize, usize)> {
    let (_sn, _users, total_logs, new_logs) = sync_device_detailed(ip, port, commkey)?;
    Ok((total_logs, new_logs))
}

pub fn sync_all_sources(cfg: &AppConfig) -> Result<SyncSummary> {
    let mut total_new = 0usize;
    let mut total_logs = 0usize;
    let mut synced_ok = 0usize;
    let mut errors = Vec::new();

    if cfg.source_mode != "portable" {
        let backoff_rem = if cfg.source_mode == "auto" {
            crate::db::source_backoff_remaining_secs("biotime_pg")
        } else {
            0
        };
        if backoff_rem > 0 {
            log::info!(
                "Skipping unreachable easyTimePro PostgreSQL (auto-backoff {}m left); using fast LAN sync.",
                backoff_rem.div_ceil(60)
            );
        } else {
            let t0 = std::time::Instant::now();
            match sync_from_easytime_db(cfg) {
                Ok((tx_cnt, new_cnt)) => {
                    crate::db::record_source_result(
                        "biotime_pg",
                        true,
                        t0.elapsed().as_secs_f64() * 1000.0,
                        "",
                    );
                    total_logs += tx_cnt;
                    total_new += new_cnt;
                    synced_ok += 1;
                }
                Err(exc) => {
                    let es = exc.to_string();
                    crate::db::record_source_result(
                        "biotime_pg",
                        false,
                        t0.elapsed().as_secs_f64() * 1000.0,
                        &es,
                    );
                    if cfg.source_mode == "biotime" {
                        let msg = format!("easyTimePro PostgreSQL: {es}");
                        log::error!("{msg}");
                        errors.push(msg);
                    } else {
                        log::info!(
                            "easyTimePro PostgreSQL not reachable ({}); using LAN sync.",
                            es
                        );
                    }
                }
            }
        }
    }

    if cfg.source_mode == "biotime" {
        return Ok(SyncSummary {
            synced_ok,
            total_logs,
            total_new,
            errors,
        });
    }

    let mut ips: Vec<String> = get_saved_devices()?
        .into_iter()
        .map(|d| d.ip)
        .collect();
    let manual_ip = cfg.manual_device_ip.trim().to_string();
    if !manual_ip.is_empty() && !ips.contains(&manual_ip) {
        ips.push(manual_ip.clone());
    }
    if ips.is_empty() {
        ips = scan_lan_devices_with_hint(cfg.zk_port, cfg.zk_commkey, &manual_ip)?
            .into_iter()
            .map(|d| d.ip)
            .collect();
    }

    let mut failed_saved = false;
    for ip in &ips {
        match sync_device_detailed(ip, cfg.zk_port, cfg.zk_commkey) {
            Ok((sn, u_cnt, l_cnt, n_cnt)) => {
                log::info!(
                    "Synced ZKTeco {} ({}): {} users, {} logs ({} new)",
                    ip,
                    sn,
                    u_cnt,
                    l_cnt,
                    n_cnt
                );
                total_logs += l_cnt;
                total_new += n_cnt;
                synced_ok += 1;
            }
            Err(exc) => {
                log::warn!("Device {} unreachable: {}", ip, exc);
                errors.push(format!("{ip}: {exc}"));
                if *ip != manual_ip {
                    failed_saved = true;
                }
            }
        }
    }

    if synced_ok == 0 && failed_saved {
        if let Ok(scanned) = scan_lan_devices_with_hint(cfg.zk_port, cfg.zk_commkey, &manual_ip) {
            for dev in scanned {
                if !ips.contains(&dev.ip) {
                    match sync_device_detailed(&dev.ip, cfg.zk_port, cfg.zk_commkey) {
                        Ok((_sn, _u_cnt, l_cnt, n_cnt)) => {
                            total_logs += l_cnt;
                            total_new += n_cnt;
                            synced_ok += 1;
                        }
                        Err(exc) => {
                            errors.push(format!("{}: {}", dev.ip, exc));
                        }
                    }
                }
            }
        }
    }

    Ok(SyncSummary {
        synced_ok,
        total_logs,
        total_new,
        errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    #[test]
    fn test_make_commkey_matches_zk_protocol() {
        // Key=0, session_id=1, ticks=50:
        // k = 0 + 1 = 1 -> le_bytes = [1, 0, 0, 0]
        // XOR "ZKSO" (0x5a, 0x4b, 0x53, 0x4f) -> [0x5b, 0x4b, 0x53, 0x4f]
        // swap 16-bit halves -> [0x53, 0x4f, 0x5b, 0x4b]
        // ticks=50 (0x32): [0x53^0x32, 0x4f^0x32, 0x32, 0x4b^0x32] = [0x61, 0x7d, 0x32, 0x79]
        assert_eq!(make_commkey(0, 1, 50), [0x61, 0x7d, 0x32, 0x79]);

        // Key=12345, session_id=0x1234, ticks=50
        // Verified against Python _make_commkey(12345, 0x1234, 50):
        // bit-reverse 12345 (0x00003039) = 0x9c0c0000
        // + 0x1234 = 0x9c0c1234 -> le_bytes = [0x34, 0x12, 0x0c, 0x9c]
        // XOR "ZKSO" = [0x6e, 0x59, 0x5f, 0xd3]
        // swap halves = [0x5f, 0xd3, 0x6e, 0x59]
        // ticks=0x32 -> [0x6d, 0xe1, 0x32, 0x6b]
        assert_eq!(make_commkey(12345, 0x1234, 50), [0x6d, 0xe1, 0x32, 0x6b]);
    }

    #[test]
    fn test_decode_zk_time_valid_and_invalid() {
        // Encode 2026-12-18 09:30:45:
        // ((26 * 12 + 11) * 31 + 17) * 86400 + 9 * 3600 + 30 * 60 + 45
        let val: u32 = (((26 * 12 + 11) * 31 + 17) * 86400) + (9 * 3600 + 30 * 60 + 45);
        let dt = decode_zk_time(val).expect("valid ZKTeco timestamp");
        assert_eq!(dt.date(), NaiveDate::from_ymd_opt(2026, 12, 18).unwrap());
        assert_eq!(dt.time().hour(), 9);
        assert_eq!(dt.time().minute(), 30);
        assert_eq!(dt.time().second(), 45);

        assert!(decode_zk_time(0).is_none());
        // Feb 31 is invalid -> None
        let feb31: u32 = ((26 * 12 + 1) * 31 + 30) * 86400;
        assert!(decode_zk_time(feb31).is_none());
    }
}
