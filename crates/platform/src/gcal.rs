use crate::{util, web};
use smooth_core::date::Date;
use smooth_core::gcal::{self as core, CalendarInfo, Vault, API_BASE, TOKEN_ENDPOINT};
use smooth_core::ics::Event;
use smooth_core::store;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const LIMIT: usize = 4 << 20;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub has_creds: bool,
    pub connected: bool,
    pub account: String,
    pub client_id: String,
}

impl From<&Vault> for Status {
    fn from(v: &Vault) -> Self {
        Self {
            has_creds: !v.client_id.is_empty(),
            connected: !v.client_id.is_empty() && !v.refresh_token.is_empty(),
            account: v.account.clone(),
            client_id: v.client_id.clone(),
        }
    }
}

fn vault_path() -> PathBuf {
    util::data_dir().join("gcal.bin")
}

fn cache_path() -> PathBuf {
    util::data_dir().join("calendars").join("google.json")
}

fn load_vault() -> Vault {
    let Ok(cipher) = std::fs::read(vault_path()) else { return Vault::default() };
    let Some(plain) = util::unprotect(&cipher) else { return Vault::default() };
    core::decode_vault(&plain).unwrap_or_default()
}

fn save_vault(vault: &Vault) -> Result<(), String> {
    let plain = core::encode_vault(vault).ok_or_else(|| "Failed to encode credentials".to_string())?;
    let cipher = util::protect(&plain).ok_or_else(|| "Windows DPAPI encryption failed".to_string())?;
    store::write_atomic(&vault_path(), &cipher).map_err(|e| e.to_string())
}

pub fn status() -> Status {
    Status::from(&load_vault())
}

pub fn save_creds(client_id: &str, client_secret: &str) -> Result<Status, String> {
    let mut vault = load_vault();
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err("Client ID cannot be empty".into());
    }
    if vault.client_id != cid {
        vault.access_token.clear();
        vault.refresh_token.clear();
        vault.expires_at = 0;
        vault.account.clear();
    }
    vault.client_id = cid.to_string();
    let sec = client_secret.trim();
    if !sec.is_empty() {
        vault.client_secret = sec.to_string();
    }
    save_vault(&vault)?;
    Ok(Status::from(&vault))
}

pub fn import_creds_file(path: &Path) -> Result<Status, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let creds = core::parse_oauth_json(&text).ok_or_else(|| "Invalid Google OAuth JSON file".to_string())?;
    save_creds(&creds.client_id, &creds.client_secret)
}

pub fn disconnect() -> Result<Status, String> {
    let mut vault = load_vault();
    vault.access_token.clear();
    vault.refresh_token.clear();
    vault.expires_at = 0;
    vault.account.clear();
    save_vault(&vault)?;
    let _ = std::fs::remove_file(cache_path());
    Ok(Status::from(&vault))
}

pub fn load_cached_events() -> Vec<Event> {
    std::fs::read(cache_path()).map(|b| core::decode_events(&b)).unwrap_or_default()
}

pub fn save_cached_events(events: &[Event]) {
    if let Some(bytes) = core::encode_events(events) {
        let _ = store::write_atomic(&cache_path(), &bytes);
    }
}

pub fn connect(cancel: &AtomicBool) -> Result<(Status, Vec<CalendarInfo>), String> {
    let mut vault = load_vault();
    if vault.client_id.is_empty() {
        return Err("Import OAuth JSON or enter Client ID first".into());
    }
    let mut verifier_raw = [0u8; 32];
    let mut state_raw = [0u8; 16];
    if !util::random_bytes(&mut verifier_raw) || !util::random_bytes(&mut state_raw) {
        return Err("Failed to generate random PKCE bytes".into());
    }
    let verifier = core::base64url(&verifier_raw);
    let challenge = core::base64url(&util::sha256_bytes(verifier.as_bytes()).ok_or_else(|| "SHA-256 failed".to_string())?);
    let state = core::base64url(&state_raw);

    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let url = core::auth_url(&vault.client_id, &redirect_uri, &challenge, &state);
    crate::diag_log!("gcal", "starting oauth loopback on port {}", port);
    if !util::open(&url) {
        return Err("Could not open browser for Google sign-in".into());
    }

    let deadline = Instant::now() + Duration::from_secs(180);
    let code = loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Sign-in cancelled".into());
        }
        if Instant::now() >= deadline {
            return Err("Google sign-in timed out".into());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let line = req.lines().next().unwrap_or("");
                if line.contains("favicon.ico") {
                    let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                    continue;
                }
                let Some((code, got_state, error)) = core::parse_callback_query(line) else {
                    send_html(&mut stream, "400 Bad Request", "Missing OAuth response.");
                    continue;
                };
                if got_state.as_deref() != Some(state.as_str()) {
                    send_html(&mut stream, "400 Bad Request", "State mismatch. Please try again.");
                    return Err("OAuth state mismatch".into());
                }
                if let Some(err) = error {
                    send_html(&mut stream, "200 OK", "Google sign-in was cancelled. You can close this tab.");
                    return Err(format!("Google sign-in failed: {err}"));
                }
                if let Some(code) = code {
                    send_html(&mut stream, "200 OK", "Smooth Pro is connected to Google Calendar. You can close this tab.");
                    break code;
                }
                send_html(&mut stream, "400 Bad Request", "Missing authorization code.");
                return Err("Missing authorization code".into());
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.to_string()),
        }
    };

    let mut form = vec![
        ("client_id", vault.client_id.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if !vault.client_secret.is_empty() {
        form.push(("client_secret", vault.client_secret.as_str()));
    }
    let body = core::form_encode(&form);
    let resp = web::request("POST", TOKEN_ENDPOINT, &[("Content-Type", "application/x-www-form-urlencoded")], Some(body.as_bytes()), LIMIT).map_err(|e| e.message())?;
    let text = String::from_utf8_lossy(&resp.body);
    if resp.status != 200 {
        let detail = core::parse_error_code(&text).unwrap_or_else(|| format!("HTTP {}", resp.status));
        return Err(format!("Token exchange failed: {detail}"));
    }
    let (access, refresh, expires_in) = core::parse_token_response(&text).ok_or_else(|| "Invalid token response from Google".to_string())?;
    let Some(refresh) = refresh.or_else(|| (!vault.refresh_token.is_empty()).then(|| vault.refresh_token.clone())) else {
        return Err("Google did not return a refresh token".into());
    };
    vault.access_token = access.clone();
    vault.refresh_token = refresh;
    vault.expires_at = util::now() + expires_in;
    let calendars = list_calendars_with_token(&access).unwrap_or_default();
    vault.account = calendars
        .iter()
        .find(|c| c.primary)
        .or_else(|| calendars.first())
        .map(|c| if c.id.contains('@') { c.id.clone() } else { c.summary.clone() })
        .unwrap_or_else(|| "Google Calendar".into());
    save_vault(&vault)?;
    crate::diag_log!("gcal", "connected account={} calendars={}", vault.account, calendars.len());
    Ok((Status::from(&vault), calendars))
}

fn send_html(stream: &mut impl Write, status: &str, msg: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>Smooth Pro</title></head><body style='font-family:Segoe UI,sans-serif;background:#11131a;color:#eef1f6;display:flex;align-items:center;justify-content:center;height:100vh;margin:0'><div style='text-align:center'><h2>Smooth Pro</h2><p>{msg}</p></div></body></html>"
    );
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

fn access_token(force_refresh: bool) -> Result<String, String> {
    let mut vault = load_vault();
    if vault.client_id.is_empty() || vault.refresh_token.is_empty() {
        return Err("Google Calendar is not connected".into());
    }
    if !force_refresh && !vault.access_token.is_empty() && vault.expires_at > util::now() + 60 {
        return Ok(vault.access_token);
    }
    let mut form = vec![
        ("client_id", vault.client_id.as_str()),
        ("refresh_token", vault.refresh_token.as_str()),
        ("grant_type", "refresh_token"),
    ];
    if !vault.client_secret.is_empty() {
        form.push(("client_secret", vault.client_secret.as_str()));
    }
    let body = core::form_encode(&form);
    let resp = web::request("POST", TOKEN_ENDPOINT, &[("Content-Type", "application/x-www-form-urlencoded")], Some(body.as_bytes()), LIMIT).map_err(|e| e.message())?;
    let text = String::from_utf8_lossy(&resp.body);
    if resp.status != 200 {
        let detail = core::parse_error_code(&text).unwrap_or_else(|| format!("HTTP {}", resp.status));
        if detail == "invalid_grant" {
            return Err("Google session expired — reconnect in Settings".into());
        }
        return Err(format!("Token refresh failed: {detail}"));
    }
    let (access, new_refresh, expires_in) = core::parse_token_response(&text).ok_or_else(|| "Invalid refresh response".to_string())?;
    vault.access_token = access.clone();
    if let Some(r) = new_refresh {
        vault.refresh_token = r;
    }
    vault.expires_at = util::now() + expires_in;
    save_vault(&vault)?;
    Ok(access)
}

fn authed_request(method: &str, url: &str, body: Option<&[u8]>) -> Result<web::Response, String> {
    let mut token = access_token(false)?;
    for attempt in 0..2 {
        let auth = format!("Bearer {token}");
        let mut headers = vec![("Authorization", auth.as_str())];
        if body.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let resp = web::request(method, url, &headers, body, LIMIT).map_err(|e| e.message())?;
        if resp.status == 401 && attempt == 0 {
            token = access_token(true)?;
            continue;
        }
        return Ok(resp);
    }
    Err("Google Calendar authorization failed".into())
}

fn list_calendars_with_token(token: &str) -> Result<Vec<CalendarInfo>, String> {
    let auth = format!("Bearer {token}");
    let url = format!("{API_BASE}/users/me/calendarList");
    let resp = web::request("GET", &url, &[("Authorization", auth.as_str())], None, LIMIT).map_err(|e| e.message())?;
    if resp.status != 200 {
        return Err(format!("calendarList HTTP {}", resp.status));
    }
    Ok(core::parse_calendar_list(&String::from_utf8_lossy(&resp.body)))
}

fn normalize_cal_id(calendar_id: &str) -> &str {
    let trimmed = calendar_id.trim();
    if trimmed.is_empty() { "primary" } else { trimmed }
}

pub fn sync(calendar_id: &str) -> Result<(Vec<Event>, Vec<CalendarInfo>), String> {
    let cal_id = normalize_cal_id(calendar_id);
    let today = Date::of(util::local_now());
    let from_local = today.add(-30).at(0);
    let to_local = today.add(180).at(0);
    let time_min = core::format_rfc3339(from_local, util::tz_offset_minutes(from_local));
    let time_max = core::format_rfc3339(to_local, util::tz_offset_minutes(to_local));
    let query = core::form_encode(&[
        ("singleEvents", "true"),
        ("orderBy", "startTime"),
        ("maxResults", "250"),
        ("timeMin", &time_min),
        ("timeMax", &time_max),
    ]);
    let url = format!("{API_BASE}/calendars/{}/events?{query}", core::percent_encode(cal_id));
    let resp = authed_request("GET", &url, None)?;
    let text = String::from_utf8_lossy(&resp.body);
    if resp.status != 200 {
        let detail = core::parse_error_code(&text).unwrap_or_else(|| format!("HTTP {}", resp.status));
        return Err(format!("Sync failed: {detail}"));
    }
    let events = core::parse_events(&text, cal_id, &util::to_local).ok_or_else(|| "Invalid events response".to_string())?;
    save_cached_events(&events);
    let calendars = authed_request("GET", &format!("{API_BASE}/users/me/calendarList"), None)
        .ok()
        .filter(|r| r.status == 200)
        .map(|r| core::parse_calendar_list(&String::from_utf8_lossy(&r.body)))
        .unwrap_or_default();
    crate::diag_log!("gcal", "synced calendar={} events={} calendars={}", cal_id, events.len(), calendars.len());
    Ok((events, calendars))
}

pub fn create_event(calendar_id: &str, title: &str, day: Date, minutes: Option<i64>, duration_minutes: u16) -> Result<Event, String> {
    let cal_id = normalize_cal_id(calendar_id);
    let offset = util::tz_offset_minutes(day.at(minutes.unwrap_or(0)));
    let payload = core::serialize_create_body(title, day, minutes, duration_minutes, offset);
    let url = format!("{API_BASE}/calendars/{}/events", core::percent_encode(cal_id));
    let resp = authed_request("POST", &url, Some(payload.as_bytes()))?;
    let text = String::from_utf8_lossy(&resp.body);
    if resp.status != 200 && resp.status != 201 {
        let detail = core::parse_error_code(&text).unwrap_or_else(|| format!("HTTP {}", resp.status));
        return Err(format!("Create failed: {detail}"));
    }
    core::parse_event(&text, cal_id, &util::to_local).ok_or_else(|| "Invalid created event response".to_string())
}

pub fn delete_event(calendar_id: &str, event_id: &str) -> Result<(), String> {
    let cal_id = normalize_cal_id(calendar_id);
    let url = format!("{API_BASE}/calendars/{}/events/{}", core::percent_encode(cal_id), core::percent_encode(event_id));
    let resp = authed_request("DELETE", &url, None)?;
    if matches!(resp.status, 200 | 204 | 404) {
        return Ok(());
    }
    let detail = core::parse_error_code(&String::from_utf8_lossy(&resp.body)).unwrap_or_else(|| format!("HTTP {}", resp.status));
    Err(format!("Delete failed: {detail}"))
}
