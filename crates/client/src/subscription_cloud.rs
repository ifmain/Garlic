use crate::settings::{self, windows, Settings};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use garlic_state::StateError;
use reqwest::blocking::Client;
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};

#[derive(Serialize, Deserialize)]
struct Grant {
    url: String,
    scope: String,
    publisher: String,
    expires_at: u64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    endpoint: String,
    session_digest: String,
    grant: Grant,
    #[serde(default)]
    node_status: Option<Grant>,
    issued_at: u64,
}

fn session_digest(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, token.as_bytes()).as_ref())
}

fn fetch(settings: &Settings, client: &Client, grant: &Grant, status: bool) -> Result<Value, StateError> {
    let url = url::Url::parse(&grant.url)?;
    if grant.expires_at <= settings::time()
        || url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("unavailable snapshot grant".into());
    }
    let protected: String = garlic_state::read(&settings.side("installation-key.json"))?;
    if !protected.starts_with("dpapi:") {
        return Err("unprotected installation key".into());
    }
    let der = URL_SAFE_NO_PAD.decode(windows::decode(&protected)?)?;
    let size: u16 = der.len().try_into()?;
    // The object store only receives its own signed URL. Never attach the Garlic token.
    let response = client
        .get(url)
        .send()
        .map_err(|_| "snapshot download failed")?;
    if response.status() != reqwest::StatusCode::OK {
        return Err("object unavailable".into());
    }
    let mut blob = Vec::new();
    const MAX: u64 = 9 * 1024 * 1024;
    response.take(MAX + 1).read_to_end(&mut blob)?;
    if blob.len() as u64 > MAX {
        return Err("snapshot too large".into());
    }
    let reader = std::env::current_exe()?.with_file_name("garlic-snapshot-reader.exe");
    let mut command = Command::new(reader);
    command.args([grant.scope.as_str(), grant.publisher.as_str()]);
    if status { command.arg("node-status"); }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing reader input")?;
    let sent = input
        .write_all(&size.to_be_bytes())
        .and_then(|_| input.write_all(&der))
        .and_then(|_| input.write_all(&blob));
    drop(input);
    let output = child.wait_with_output()?;
    sent?;
    if !output.status.success() {
        return Err("snapshot authentication failed".into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub(crate) fn read(
    settings: &Settings,
    client: &Client,
    endpoint: &str,
    token: &str,
) -> Option<Value> {
    let stored: String = garlic_state::read(&settings.side("subscription-download.json")).ok()?;
    if !stored.starts_with("dpapi:") {
        return None;
    }
    let saved: Saved = serde_json::from_str(&windows::decode(&stored).ok()?).ok()?;
    if saved.endpoint != endpoint || saved.session_digest != session_digest(token) {
        return None;
    }
    let mut view = fetch(settings, client, &saved.grant, false).ok()?;
    if view["issued_at"].as_u64()? < saved.issued_at {
        return None;
    }
    if let Some(status_grant) = &saved.node_status {
        if status_grant.publisher != saved.grant.publisher || status_grant.scope == saved.grant.scope {
            return None;
        }
        let status = fetch(settings, client, status_grant, true).ok()?;
        if status["issued_at"].as_u64()? >= view["issued_at"].as_u64()? {
            view["maintenance_nodes"] = status["maintenance_nodes"].clone();
        }
    }
    view["source"] = Value::from("object_storage");
    crate::maintenance::remember(settings, endpoint, &view).ok()?;
    Some(view)
}

fn device_rows(view: &Value) -> Option<Vec<(String, String)>> {
    let mut rows: Vec<_> = view["devices"]
        .as_array()?
        .iter()
        .map(|d| Some((d["id"].as_str()?.to_owned(), d["name"].as_str()?.to_owned())))
        .collect::<Option<_>>()?;
    rows.sort();
    Some(rows)
}

pub(crate) fn remember(
    settings: &Settings,
    client: &Client,
    endpoint: &str,
    token: &str,
    live: &Value,
) -> Result<(), StateError> {
    let grant: Grant = serde_json::from_value(live["snapshot_download"].clone())?;
    let view = fetch(settings, client, &grant, false)?;
    if view["id"] != live["id"]
        || view["device_limit"] != live["device_limit"]
        || view["display_name"] != live["display_name"]
        || device_rows(&view) != device_rows(live)
    {
        return Err("snapshot is behind coordinator".into());
    }
    let node_status = serde_json::from_value(live["snapshot_download"]["node_status"].clone())?;
    let saved = Saved {
        node_status,
        endpoint: endpoint.into(),
        session_digest: session_digest(token),
        grant,
        issued_at: view["issued_at"]
            .as_u64()
            .ok_or("snapshot missing timestamp")?,
    };
    let sealed = windows::encode(&serde_json::to_string(&saved)?)?;
    garlic_state::save(&settings.side("subscription-download.json"), &sealed)
}

pub(crate) fn forget(settings: &Settings) -> Result<(), StateError> {
    match std::fs::remove_file(settings.side("subscription-download.json")) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
