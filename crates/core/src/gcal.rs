use crate::date::{Date, DAY};
use crate::ics::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const API_BASE: &str = "https://www.googleapis.com/calendar/v3";
pub const SCOPE: &str = "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.readonly";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthCreds {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarInfo {
    pub id: String,
    pub summary: String,
    pub primary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vault {
    pub client_id: String,
    pub client_secret: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
    pub account: String,
}

pub fn encode_vault(v: &Vault) -> Option<Vec<u8>> {
    serde_json::to_vec(v).ok()
}

pub fn decode_vault(bytes: &[u8]) -> Option<Vault> {
    serde_json::from_slice(bytes).ok()
}

pub fn encode_events(events: &[Event]) -> Option<Vec<u8>> {
    serde_json::to_vec_pretty(events).ok()
}

pub fn decode_events(bytes: &[u8]) -> Vec<Event> {
    serde_json::from_slice(bytes).unwrap_or_default()
}

pub fn parse_token_response(json: &str) -> Option<(String, Option<String>, i64)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let access = v.get("access_token")?.as_str()?.trim().to_string();
    if access.is_empty() {
        return None;
    }
    let refresh = v.get("refresh_token").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600).max(60);
    Some((access, refresh, expires_in))
}

pub fn parse_error_code(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    match v.get("error")? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Object(map) => map.get("message").and_then(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        _ => None,
    }
}

pub fn parse_event(json: &str, calendar_id: &str, to_local: &dyn Fn(i64) -> i64) -> Option<Event> {
    let v: Value = serde_json::from_str(json).ok()?;
    parse_event_value(&v, calendar_id, to_local)
}

pub fn serialize_create_body(title: &str, day: Date, minutes: Option<i64>, duration_minutes: u16, offset_minutes: i32) -> String {
    build_create_body(title, day, minutes, duration_minutes, offset_minutes).to_string()
}

pub fn parse_oauth_json(json: &str) -> Option<OAuthCreds> {
    let v: Value = serde_json::from_str(json.trim()).ok()?;
    let section = v.get("installed").or_else(|| v.get("web")).unwrap_or(&v);
    let client_id = section.get("client_id")?.as_str()?.trim().to_string();
    if client_id.is_empty() {
        return None;
    }
    let client_secret = section.get("client_secret").and_then(Value::as_str).unwrap_or("").trim().to_string();
    Some(OAuthCreds { client_id, client_secret })
}

pub fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'A' + (n - 10)) as char,
    }
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn auth_url(client_id: &str, redirect_uri: &str, challenge: &str, state: &str) -> String {
    let query = form_encode(&[
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ]);
    format!("{AUTH_ENDPOINT}?{query}")
}

pub fn parse_callback_query(request_line: &str) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let target = request_line.split_whitespace().nth(1)?;
    let (_, query) = target.split_once('?')?;
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let val = percent_decode(v);
        match k {
            "code" if !val.is_empty() => code = Some(val),
            "state" if !val.is_empty() => state = Some(val),
            "error" if !val.is_empty() => error = Some(val),
            _ => {}
        }
    }
    Some((code, state, error))
}

pub fn format_rfc3339(local_secs: i64, offset_minutes: i32) -> String {
    let d = Date::of(local_secs);
    let secs = local_secs.rem_euclid(DAY);
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    let sign = if offset_minutes >= 0 { '+' } else { '-' };
    let abs = offset_minutes.unsigned_abs();
    let oh = abs / 60;
    let om = abs % 60;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{oh:02}:{om:02}", d.y, d.m, d.d, h, m, s)
}

pub fn parse_rfc3339_utc(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't' | b' ') || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let date = Date::parse(&s[..10])?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    if hh >= 24 || mm >= 60 || ss >= 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let end = after_dot.find(|c: char| !c.is_ascii_digit()).unwrap_or(after_dot.len());
        rest = &after_dot[end..];
    }
    let offset_secs = if rest == "Z" || rest == "z" {
        0i64
    } else if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') && rest.as_bytes()[3] == b':' {
        let sign = if rest.as_bytes()[0] == b'+' { 1i64 } else { -1i64 };
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        if oh >= 24 || om >= 60 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };
    let naive = date.days() * DAY + hh * 3600 + mm * 60 + ss;
    Some(naive - offset_secs)
}

pub fn parse_event_value(item: &Value, calendar_id: &str, to_local: &dyn Fn(i64) -> i64) -> Option<Event> {
    if item.get("status").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("cancelled")) {
        return None;
    }
    let start_obj = item.get("start")?;
    let end_obj = item.get("end");
    let (start, end, all_day) = if let Some(d) = start_obj.get("date").and_then(Value::as_str) {
        let sd = Date::parse(d)?;
        let ed = end_obj
            .and_then(|e| e.get("date"))
            .and_then(Value::as_str)
            .and_then(Date::parse)
            .unwrap_or_else(|| sd.add(1));
        (sd.days() * DAY, ed.days().max(sd.days() + 1) * DAY, true)
    } else {
        let dt = start_obj.get("dateTime").and_then(Value::as_str)?;
        let s_utc = parse_rfc3339_utc(dt)?;
        let e_utc = end_obj
            .and_then(|e| e.get("dateTime"))
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_utc)
            .unwrap_or(s_utc);
        (to_local(s_utc), to_local(e_utc.max(s_utc)), false)
    };
    let title = item
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(No title)")
        .to_string();
    let place = item.get("location").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let id = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    let link = item.get("htmlLink").and_then(Value::as_str).filter(|s| s.starts_with("https://")).map(String::from);
    Some(Event {
        title,
        place,
        start,
        end,
        all_day,
        id,
        calendar_id: Some(calendar_id.to_string()),
        link,
    })
}

pub fn parse_events(json: &str, calendar_id: &str, to_local: &dyn Fn(i64) -> i64) -> Option<Vec<Event>> {
    let v: Value = serde_json::from_str(json).ok()?;
    let items = v.get("items")?.as_array()?;
    let mut out: Vec<Event> = items.iter().filter_map(|item| parse_event_value(item, calendar_id, to_local)).collect();
    out.sort_by(|a, b| (a.start, &a.title).cmp(&(b.start, &b.title)));
    Some(out)
}

pub fn parse_calendar_list(json: &str) -> Vec<CalendarInfo> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let Some(items) = v.get("items").and_then(Value::as_array) else { return Vec::new() };
    let mut out: Vec<CalendarInfo> = items
        .iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let summary = item
                .get("summaryOverride")
                .or_else(|| item.get("summary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_string();
            let primary = item.get("primary").and_then(Value::as_bool).unwrap_or(false);
            Some(CalendarInfo { id: id.to_string(), summary, primary })
        })
        .collect();
    out.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.summary.to_lowercase().cmp(&b.summary.to_lowercase())));
    out
}

pub fn build_create_body(title: &str, day: Date, minutes: Option<i64>, duration_minutes: u16, offset_minutes: i32) -> Value {
    match minutes {
        Some(m) => {
            let start = day.at(m);
            let end = start + i64::from(duration_minutes.max(15)) * 60;
            json!({
                "summary": title,
                "start": { "dateTime": format_rfc3339(start, offset_minutes) },
                "end": { "dateTime": format_rfc3339(end, offset_minutes) },
            })
        }
        None => json!({
            "summary": title,
            "start": { "date": day.key() },
            "end": { "date": day.add(1).key() },
        }),
    }
}

pub fn merge_events(google: &[Event], ics: &[Event]) -> Vec<Event> {
    let mut out = google.to_vec();
    for ev in ics {
        let key_title = ev.title.to_lowercase();
        let dup = google.iter().any(|g| g.start == ev.start && g.title.to_lowercase() == key_title);
        if !dup {
            out.push(ev.clone());
        }
    }
    out.sort_by(|a, b| (a.start, &a.title).cmp(&(b.start, &b.title)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_installed_and_web_oauth_json() {
        let installed = r#"{"installed":{"client_id":"abc.apps.googleusercontent.com","client_secret":"sec123"}}"#;
        assert_eq!(parse_oauth_json(installed), Some(OAuthCreds { client_id: "abc.apps.googleusercontent.com".into(), client_secret: "sec123".into() }));
        let web = r#"{"web":{"client_id":" web-id ","client_secret":" web-sec "}}"#;
        assert_eq!(parse_oauth_json(web), Some(OAuthCreds { client_id: "web-id".into(), client_secret: "web-sec".into() }));
        assert_eq!(parse_oauth_json(r#"{"installed":{"client_id":""}}"#), None);
        assert_eq!(parse_oauth_json("not json"), None);
    }

    #[test]
    fn base64url_and_callback_query_parsing() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff, 0xfe]), "-__-");
        let req = "GET /callback?code=4%2Fabc+def&state=xyz_1 HTTP/1.1";
        assert_eq!(parse_callback_query(req), Some((Some("4/abc def".into()), Some("xyz_1".into()), None)));
        let err = "GET /callback?error=access_denied&state=xyz_1 HTTP/1.1";
        assert_eq!(parse_callback_query(err), Some((None, Some("xyz_1".into()), Some("access_denied".into()))));
    }

    #[test]
    fn rfc3339_round_trip_and_offsets() {
        let local = Date::new(2026, 12, 30).at(13 * 60 + 30);
        let formatted = format_rfc3339(local, 420);
        assert_eq!(formatted, "2026-12-30T13:30:00+07:00");
        let utc = parse_rfc3339_utc(&formatted).unwrap();
        assert_eq!(utc + 420 * 60, local);
        assert_eq!(parse_rfc3339_utc("2026-12-30T06:30:00.123Z"), Some(utc));
        assert_eq!(parse_rfc3339_utc("2026-12-30T01:30:00-05:00"), Some(utc));
        assert_eq!(parse_rfc3339_utc("invalid"), None);
    }

    #[test]
    fn parses_google_events_and_builds_create_payload() {
        let json = r#"{
            "items": [
                {
                    "id": "ev1",
                    "summary": "Standup",
                    "location": "Meet",
                    "htmlLink": "https://www.google.com/calendar/event?eid=1",
                    "start": { "dateTime": "2026-12-30T02:00:00Z" },
                    "end": { "dateTime": "2026-12-30T02:30:00Z" }
                },
                {
                    "id": "ev2",
                    "summary": "Holiday",
                    "start": { "date": "2026-12-31" },
                    "end": { "date": "2027-01-01" }
                },
                {
                    "id": "ev3",
                    "status": "cancelled",
                    "summary": "Gone",
                    "start": { "date": "2026-12-30" },
                    "end": { "date": "2026-12-31" }
                }
            ]
        }"#;
        let evs = parse_events(json, "primary", &|u| u + 7 * 3600).unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].title, "Standup");
        assert_eq!(evs[0].start, Date::new(2026, 12, 30).at(9 * 60));
        assert_eq!(evs[0].id.as_deref(), Some("ev1"));
        assert_eq!(evs[0].link.as_deref(), Some("https://www.google.com/calendar/event?eid=1"));
        assert!(evs[1].all_day);

        let body = build_create_body("Lunch", Date::new(2026, 12, 30), Some(13 * 60), 60, 420);
        assert_eq!(body["summary"], "Lunch");
        assert_eq!(body["start"]["dateTime"], "2026-12-30T13:00:00+07:00");
        assert_eq!(body["end"]["dateTime"], "2026-12-30T14:00:00+07:00");

        let allday = build_create_body("Trip", Date::new(2026, 12, 30), None, 60, 420);
        assert_eq!(allday["start"]["date"], "2026-12-30");
        assert_eq!(allday["end"]["date"], "2026-12-31");
    }

    #[test]
    fn merge_events_prefers_google_over_duplicate_ics() {
        let t = Date::new(2026, 12, 30).at(9 * 60);
        let g = Event { title: "Standup".into(), place: "Meet".into(), start: t, end: t + 1800, all_day: false, id: Some("ev1".into()), calendar_id: Some("primary".into()), link: None };
        let dup = Event { title: "standup".into(), place: String::new(), start: t, end: t + 1800, all_day: false, id: None, calendar_id: None, link: None };
        let other = Event { title: "ICS Only".into(), place: String::new(), start: t + 3600, end: t + 5400, all_day: false, id: None, calendar_id: None, link: None };
        let merged = merge_events(&[g], &[dup, other]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id.as_deref(), Some("ev1"));
        assert_eq!(merged[1].title, "ICS Only");
    }
}
