use anyhow::{bail, Context, Result};
use std::path::Path;
use std::time::Duration;

const WA_BRIDGE_ADDR: &str = "127.0.0.1:8769";

fn read_wa_bridge_token() -> Option<zeroize::Zeroizing<String>> {
    if let Ok(tok) = std::env::var("WA_BRIDGE_TOKEN") {
        let t = tok.trim().to_string();
        if !t.is_empty() {
            return Some(zeroize::Zeroizing::new(t));
        }
    }
    let candidates = [
        crate::config::base_dir()
            .parent()
            .map(|p| p.join("WHATSAPP").join("data").join(".bridge_token")),
        std::env::var_os("USERPROFILE").map(|u| {
            std::path::PathBuf::from(u)
                .join("Documents")
                .join("Apps")
                .join("WHATSAPP")
                .join("data")
                .join(".bridge_token")
        }),
    ];
    for cand in candidates.into_iter().flatten() {
        if let Ok(raw) = std::fs::read_to_string(&cand) {
            let t = raw.trim().to_string();
            if !t.is_empty() {
                return Some(zeroize::Zeroizing::new(t));
            }
        }
    }
    None
}

fn http_request_on_addr(
    addr_str: &str,
    method: &str,
    path: &str,
    json_body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String)> {
    let url = format!("http://{addr_str}{path}");
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(2)))
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build();
    let agent: ureq::Agent = config.into();
    let tok = read_wa_bridge_token();
    let resp = match (method.to_ascii_uppercase().as_str(), json_body) {
        ("POST", Some(body)) => {
            let mut req = agent.post(&url).header("Content-Type", "application/json");
            if let Some(t) = tok.as_deref() {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            req.send(body)
        }
        ("POST", None) => {
            let mut req = agent.post(&url);
            if let Some(t) = tok.as_deref() {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            req.send_empty()
        }
        _ => {
            let mut req = agent.get(&url);
            if let Some(t) = tok.as_deref() {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
            req.call()
        }
    };
    match resp {
        Ok(mut r) => {
            let code = r.status().as_u16();
            let text = r.body_mut().read_to_string().unwrap_or_default();
            Ok((code, text))
        }
        Err(e) => Err(anyhow::anyhow!(e))
            .with_context(|| format!("wa-bridge not reachable at http://{addr_str}")),
    }
}

fn http_request_local(
    method: &str,
    path: &str,
    json_body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, String)> {
    http_request_on_addr(WA_BRIDGE_ADDR, method, path, json_body, timeout)
}

pub fn check_wa_bridge_status() -> Result<String> {
    let (status, body) = http_request_local("GET", "/metrics", None, Duration::from_secs(5))?;
    if status != 200 {
        bail!("wa-bridge /metrics returned HTTP {status}");
    }
    let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let total = v
        .get("accounts")
        .and_then(|a| a.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let online = v
        .get("accounts")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|x| x.get("connected").and_then(|b| b.as_bool()).unwrap_or(false))
                .count()
        })
        .unwrap_or(0);
    match ordered_connected_bridge_accounts(&body).first() {
        Some(acc) => Ok(format!(
            "wa-bridge ONLINE ({online}/{total} accounts connected; active sender: {acc})."
        )),
        None => bail!(
            "wa-bridge reachable at http://{WA_BRIDGE_ADDR}, but {online}/{total} accounts connected. Add and link a WhatsApp account in WhatsApp Hub."
        ),
    }
}

fn ordered_connected_bridge_accounts(metrics_json: &str) -> Vec<String> {
    let scores = crate::db::wa_send_scores();
    ordered_connected_bridge_accounts_with_scores(metrics_json, &scores)
}

fn ordered_connected_bridge_accounts_with_scores(
    metrics_json: &str,
    scores: &std::collections::HashMap<String, (f64, i64)>,
) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(metrics_json) else {
        return Vec::new();
    };
    let Some(accounts) = v.get("accounts").and_then(|a| a.as_array()) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = accounts
        .iter()
        .filter_map(|acc| {
            let connected = acc
                .get("connected")
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            let id = acc
                .get("acc_id")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .trim();
            (connected && !id.is_empty()).then(|| id.to_string())
        })
        .collect();
    ids.sort_by(|a, b| {
        let sa = scores.get(a).copied();
        let sb = scores.get(b).copied();
        match (sa, sb) {
            (Some((va, _)), Some((vb, _))) => vb.total_cmp(&va).then_with(|| a.cmp(b)),
            (Some((va, _)), None) if va >= 0.8 => std::cmp::Ordering::Less,
            (None, Some((vb, _))) if vb >= 0.8 => std::cmp::Ordering::Greater,
            _ => {
                // Default tie-break prefers acc1, then lexicographical order.
                let ka = if a == "acc1" { 0 } else { 1 };
                let kb = if b == "acc1" { 0 } else { 1 };
                ka.cmp(&kb).then_with(|| a.cmp(b))
            }
        }
    });
    ids
}

fn is_non_retryable_bridge_error(cat: &str, err: &str) -> bool {
    let c = cat.trim().to_ascii_uppercase();
    if c == "INVALID_NUMBER" || c == "MEDIA_ERROR" || c == "BAD_REQUEST" {
        return true;
    }
    let e = err.to_ascii_lowercase();
    e.contains("not registered on whatsapp")
        || e.contains("outside allowed directories")
        || e.contains("invalid phone")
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
    let candidates = ordered_connected_bridge_accounts(&m_body);
    if candidates.is_empty() {
        bail!("wa-bridge is running, but no WhatsApp account is currently connected");
    }

    let send_one = |msg: &str, img: Option<&Path>| -> Result<String> {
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
        let mut last_err = String::new();
        for acc_id in &candidates {
            let route = format!("/accounts/{acc_id}/send");
            let t0 = std::time::Instant::now();
            let (code, resp) =
                http_request_local("POST", &route, Some(&body), Duration::from_secs(60))?;
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let parsed: serde_json::Value = serde_json::from_str(&resp).unwrap_or_default();
            let ok = parsed.get("ok").and_then(|b| b.as_bool()).unwrap_or(false);
            if code == 200 && ok {
                crate::db::record_wa_send_result(acc_id, true, ms, "");
                return Ok(acc_id.clone());
            }
            let cat = parsed
                .get("error_category")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let err = parsed
                .get("error")
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&resp);
            last_err = format!("wa-bridge ({acc_id}) send failed (HTTP {code}): {err}");
            if is_non_retryable_bridge_error(cat, err) {
                bail!("{last_err}");
            }
            crate::db::record_wa_send_result(acc_id, false, ms, err);
            log::warn!("{last_err}; trying next connected account if available");
        }
        bail!("{last_err}");
    };

    if attachment_paths.is_empty() {
        send_one(caption, None)
    } else {
        let mut used_acc = String::new();
        for (idx, &fpath) in attachment_paths.iter().enumerate() {
            let msg = if idx == 0 { caption } else { "" };
            used_acc = send_one(msg, Some(fpath))?;
        }
        Ok(used_acc)
    }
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
    let acc_id = send_via_wa_bridge(phone, caption, attachment_paths).with_context(|| {
        "Cannot send via WhatsApp Multi-Device bridge (wa-bridge on http://127.0.0.1:8769). Start the WHATSAPP app/bridge and ensure at least one account is logged in."
    })?;
    log::info!("Sent via wa-bridge account '{}' to {}", acc_id, phone);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn test_ordered_connected_bridge_accounts_and_error_classification() {
        let j = r#"{"accounts":[{"acc_id":"acc3","connected":true},{"acc_id":"acc2","connected":true},{"acc_id":"acc1","connected":true},{"acc_id":"acc4","connected":false}]}"#;
        let empty = std::collections::HashMap::new();
        assert_eq!(
            ordered_connected_bridge_accounts_with_scores(j, &empty),
            vec!["acc1", "acc2", "acc3"]
        );
        let mut scores = std::collections::HashMap::new();
        scores.insert("acc1".to_string(), (0.4, 5));
        scores.insert("acc3".to_string(), (0.95, 10));
        scores.insert("acc2".to_string(), (0.85, 8));
        assert_eq!(
            ordered_connected_bridge_accounts_with_scores(j, &scores),
            vec!["acc3", "acc2", "acc1"]
        );
        let j2 = r#"{"accounts":[{"acc_id":"acc1","connected":false},{"acc_id":"acc3","connected":true}]}"#;
        assert_eq!(ordered_connected_bridge_accounts(j2), vec!["acc3"]);
        let j3 = r#"{"accounts":[{"acc_id":"acc1","connected":false}]}"#;
        assert!(ordered_connected_bridge_accounts(j3).is_empty());
        assert!(is_non_retryable_bridge_error("MEDIA_ERROR", "anything"));
        assert!(is_non_retryable_bridge_error("", "Media path is outside allowed directories"));
        assert!(!is_non_retryable_bridge_error("QR_REQUIRED", "session logged out"));
    }

    #[test]
    fn test_http_request_on_addr_uses_http11_and_parses_json() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 2048];
            loop {
                let n = sock.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&chunk[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&data[..pos]);
                    let cl = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
                        })
                        .unwrap_or(0);
                    if data.len() >= pos + 4 + cl {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&data);
            assert!(
                req.starts_with("POST /accounts/acc1/send HTTP/1.1\r\n"),
                "expected HTTP/1.1 via ureq, got: {req}"
            );
            assert!(req.contains("AllStaff_Attendance_2026-11.pdf"));
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).unwrap();
        });
        let payload = r#"{"phone":"919876543210","message":"Nov","image_path":"AllStaff_Attendance_2026-11.pdf"}"#;
        let (code, body) =
            http_request_on_addr(&addr, "POST", "/accounts/acc1/send", Some(payload), Duration::from_secs(3))
                .unwrap();
        handle.join().unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, r#"{"ok":true}"#);
    }
}
