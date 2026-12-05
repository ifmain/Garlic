use chrono::{DateTime, NaiveDate, Utc};
use std::{fs, io::Write, path::{Path, PathBuf}, sync::Mutex, time::{Instant, SystemTime}};
use serde_json::{json, Value};
use uuid::Uuid;

static LAST_ERROR: Mutex<Option<(&'static str, String, Instant)>> = Mutex::new(None);
static CONNECTION: Mutex<Option<ConnectionLog>> = Mutex::new(None);

struct ConnectionLog {
    file: PathBuf,
    run_id: Uuid,
    recent: Option<(&'static str, Value, Instant)>,
}

pub fn begin(file: PathBuf, version: &str, protocol: &str, scope: &str) {
    *CONNECTION.lock().unwrap() = Some(ConnectionLog { file, run_id: Uuid::new_v4(), recent: None });
    connection("proxy_starting", json!({"version":version,"core_version":env!("CARGO_PKG_VERSION"),"protocol":protocol,"scope":scope}));
}

pub fn finish(success: bool) {
    connection("proxy_stopped", json!({"success":success}));
    *CONNECTION.lock().unwrap() = None;
}

pub fn enabled() -> bool { CONNECTION.lock().unwrap().is_some() }

pub fn connection(event: &'static str, fields: Value) {
    let mut enabled = CONNECTION.lock().unwrap();
    let Some(log) = enabled.as_mut() else { return };
    if matches!(event, "flow_open_failed" | "flow_relay_failed") {
        if log.recent.as_ref().is_some_and(|(previous, detail, at)| {
            *previous == event && detail == &fields && at.elapsed().as_secs() < 2
        }) { return; }
        log.recent = Some((event, fields.clone(), Instant::now()));
    }
    let now: DateTime<Utc> = SystemTime::now().into();
    let record = json!({"event":event,"fields":fields,"run_id":log.run_id,
        "unix_ms":now.timestamp_millis(),"utc":now.to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
    let rotate = fs::metadata(&log.file).is_ok_and(|value| value.len() >= garlic_client_logic::diagnostics::MAX_BYTES - 1024);
    if let Ok(mut file) = fs::OpenOptions::new().create(true).write(true).append(!rotate).truncate(rotate).open(&log.file) {
        let line = format!("{record}\n");
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn phase<T>(stage: &'static str, started: Instant, result: &Result<T, garlic_state::StateError>) {
    connection("startup_phase", json!({"stage":stage,"duration_ms":started.elapsed().as_millis() as u64,
        "success":result.is_ok(),"code":result.as_ref().err().map(failure_code)}));
}

pub fn failure_code(error: &garlic_state::StateError) -> &'static str {
    let text = error.to_string();
    if let Some(device) = error.downcast_ref::<crate::DeviceAccessError>() {
        return match device {
            crate::DeviceAccessError::NotAuthorized => "device_not_authorized",
            crate::DeviceAccessError::InUse => "device_in_use",
            crate::DeviceAccessError::LimitReached => "device_limit_reached",
            crate::DeviceAccessError::SubscriptionExpired => "subscription_expired",
        };
    }
    if let Some(status) = error.downcast_ref::<reqwest::Error>().and_then(reqwest::Error::status) {
        return match status.as_u16() {
            401 => "unauthorized",
            402 => "subscription_expired",
            403 => "forbidden",
            409 => "conflict",
            429 => "rate_limited",
            500..=599 => "service_unavailable",
            _ => "http_error",
        };
    }
    if error.downcast_ref::<std::io::Error>().is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
        && text.contains("TrustTunnel authentication rejected") {
        // The exit uses HTTP 407 for both invalid leases and authority outages.
        // Only a new authenticated claim can distinguish the two.
        return "trust_access_recheck";
    }
    reason(&text)
}

pub fn route(origin: &str, via: &str) -> Value {
    let origin = url::Url::parse(origin).ok().filter(|url| url.scheme()=="https")
        .and_then(|url| Some(format!("https://{}:{}/",url.host_str()?,url.port_or_known_default()?)));
    json!({"origin":origin,"via":via})
}

pub fn reason(message: &str) -> &'static str {
    let text = message.to_ascii_lowercase();
    for (needle, label) in [
        ("device_not_authorized", "device_not_authorized"),
        ("device_limit_reached", "device_limit_reached"),
        ("device_in_use", "device_in_use"),
        ("trusttunnel health check failed", "tunnel_unresponsive"),
        ("unexpectedly stopped", "tunnel_stopped"),
        ("tunnel ended unexpectedly", "tunnel_stopped"),
        ("trusttunnel session ended", "tunnel_stopped"),
        ("missing or expired trusttunnel session", "missing_session"),
        ("no saved session", "missing_session"),
        ("no current garlic session", "missing_session"),
        ("no valid user session", "missing_session"),
        ("missing approved device reserve", "invalid_reserve"),
        ("reserve approval", "invalid_reserve"),
        ("unsupported trusttunnel entry route", "invalid_configuration"),
        ("unsupported route country", "invalid_configuration"),
        ("unsupported transport", "invalid_configuration"),
        ("402", "subscription_expired"),
        ("open_unavailable", "open_unavailable"), ("destination refused", "destination_connect_failed"),
        ("only one usage of each socket address", "proxy_port_in_use"), ("os error 10048", "proxy_port_in_use"),
        ("no authenticated trusttunnel route", "no_eligible_route"), ("under maintenance", "maintenance"),
        ("401", "unauthorized"), ("403", "forbidden"), ("409", "conflict"),
        ("429", "rate_limited"), ("503", "service_unavailable"), ("capacity", "capacity"),
        ("invaliddestination", "invalid_destination"), ("invalid_destination", "invalid_destination"), ("connectfailed", "destination_connect_failed"),
        ("deadline has elapsed", "timeout"), ("timeout", "timeout"), ("timed out", "timeout"), ("reset", "connection_reset"),
        ("eof", "unexpected_eof"), ("dns", "dns"), ("firewall", "firewall"),
        ("session", "session"), ("route", "routing"), ("certificate", "tls_certificate"),
        ("wintun", "wintun"), ("refused", "connection_refused"), ("permission", "permission"),
    ] { if text.contains(needle) { return label; } }
    "unclassified"
}

pub fn write(config: &Path, event: &'static str, detail: &str) {
    if let Ok(mut last) = LAST_ERROR.lock() {
        if event.ends_with("_error") {
            if last.as_ref().is_some_and(|(e, d, t)| *e == event && d == detail && t.elapsed().as_secs() < 1) { return; }
            *last = Some((event, detail.to_owned(), Instant::now()));
        }
        let Some(parent) = config.parent() else { return };
        let dir = parent.join("logs");
        let now: DateTime<Utc> = SystemTime::now().into();
        if fs::create_dir_all(&dir).is_err() { return; }
        let file = dir.join(format!("{}.log", now.date_naive()));
        if event == "proxy_start" || !file.exists() {
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|s| s.to_str()) != Some("log") { continue; }
                    if let Some(date) = path.file_stem().and_then(|s| s.to_str())
                        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()) {
                        if (now.date_naive() - date).num_days() >= 7 { let _ = fs::remove_file(path); }
                    }
                }
            }
        }
        if fs::metadata(&file).is_ok_and(|m| m.len() >= 8 * 1024 * 1024) { return; }
        if let Ok(mut out) = fs::OpenOptions::new().create(true).append(true).open(file) {
            let _ = writeln!(out, "{} {} {}", now.format("%FT%T%.3fZ"), event, detail);
        }
    }
}
