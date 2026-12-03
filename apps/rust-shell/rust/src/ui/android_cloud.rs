use super::{android_identity, registry::Subscription};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use ed25519_dalek::VerifyingKey;
use reqwest::{Url, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use winit::platform::android::activity::AndroidApp;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Serialize, Deserialize)]
struct Grant {
    url: String,
    scope: String,
    publisher: String,
    expires_at: u64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    grant: Grant,
    #[serde(default)]
    node_status: Option<Grant>,
    issued_at: u64,
}

pub(super) struct Cloud<'a> {
    app: &'a AndroidApp,
    path: PathBuf,
    origin: &'a Url,
    token: &'a str,
    client: &'a Client,
}

impl<'a> Cloud<'a> {
    pub(super) fn new(
        app: &'a AndroidApp,
        dir: &Path,
        origin: &'a Url,
        token: &'a str,
        client: &'a Client,
    ) -> Self {
        Self {
            app,
            path: dir.join("subscription-download.sealed"),
            origin,
            token,
            client,
        }
    }

    fn cipher(&self) -> Result<ChaCha20Poly1305> {
        let key =
            android_identity::derive(self.app, b"Garlic Android snapshot grant encryption v1\0")?;
        Ok(ChaCha20Poly1305::new_from_slice(&key).map_err(|_| "invalid grant key")?)
    }
    fn aad(&self) -> Vec<u8> {
        [
            self.origin.as_str().as_bytes(),
            b"\0",
            self.token.as_bytes(),
        ]
        .concat()
    }
    fn fetch(&self, grant: &Grant, status: bool) -> Result<Value> {
        let url = Url::parse(&grant.url)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        if grant.expires_at <= now
            || url.scheme() != "https"
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("invalid snapshot grant".into());
        }
        let key = android_identity::signing_key(self.app)?;
        let publisher =
            VerifyingKey::from_bytes(&garlic_snapshot_wire::decode_hex(&grant.publisher)?)?;
        let scope = uuid::Uuid::parse_str(&grant.scope)?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|_| "snapshot fetch failed")?;
        if response.status() != reqwest::StatusCode::OK {
            return Err("snapshot unavailable".into());
        }
        let mut blob = Vec::new();
        response.take(9 * 1024 * 1024 + 1).read_to_end(&mut blob)?;
        if status { garlic_snapshot_wire::open_node_status(scope, &publisher, &key, &blob) } else { garlic_snapshot_wire::open_device(scope, &publisher, &key, &blob) }
    }
    pub(super) fn read(&self) -> Option<Subscription> {
        let mut data = Vec::new();
        std::fs::File::open(&self.path)
            .ok()?
            .take(65537)
            .read_to_end(&mut data)
            .ok()?;
        if !(28..=65536).contains(&data.len()) {
            return None;
        }
        let (iv, encrypted) = data.split_at(12);
        let plaintext = self
            .cipher()
            .ok()?
            .decrypt(
                iv.into(),
                Payload {
                    msg: encrypted,
                    aad: &self.aad(),
                },
            )
            .ok()?;
        let saved: Saved = serde_json::from_slice(&plaintext).ok()?;
        let mut view = self.fetch(&saved.grant, false).ok()?;
        if view["issued_at"].as_u64()? < saved.issued_at {
            return None;
        }
        if let Some(status_grant) = &saved.node_status {
            if status_grant.publisher != saved.grant.publisher || status_grant.scope == saved.grant.scope {
                return None;
            }
            let status = self.fetch(status_grant, true).ok()?;
            if status["issued_at"].as_u64()? >= view["issued_at"].as_u64()? {
                view["maintenance_nodes"] = status["maintenance_nodes"].clone();
            }
        }
        view["source"] = Value::from("object_storage");
        serde_json::from_value(view).ok()
    }
    pub(super) fn forget(&self) -> std::result::Result<(), &'static str> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("Не удалось обновить сохранённую ссылку."),
        }
    }
    pub(super) fn remember(&self, live: &Value) -> Result<()> {
        let grant: Grant = serde_json::from_value(live["snapshot_download"].clone())?;
        let view = self.fetch(&grant, false)?;
        let rows = |v: &Value| -> Option<Vec<(String, String)>> {
            let mut rows: Vec<_> = v["devices"]
                .as_array()?
                .iter()
                .map(|d| Some((d["id"].as_str()?.into(), d["name"].as_str()?.into())))
                .collect::<Option<_>>()?;
            rows.sort();
            Some(rows)
        };
        if view["id"] != live["id"]
            || view["device_limit"] != live["device_limit"]
            || view["display_name"] != live["display_name"]
            || rows(&view) != rows(live)
        {
            return Err("snapshot behind coordinator".into());
        }
        let node_status = serde_json::from_value(live["snapshot_download"]["node_status"].clone())?;
        let saved = Saved {
            node_status,
            grant,
            issued_at: view["issued_at"].as_u64().ok_or("missing timestamp")?,
        };
        let mut iv = [0; 12];
        getrandom::fill(&mut iv).map_err(|_| "random source unavailable")?;
        let sealed = self
            .cipher()?
            .encrypt(
                (&iv).into(),
                Payload {
                    msg: &serde_json::to_vec(&saved)?,
                    aad: &self.aad(),
                },
            )
            .map_err(|_| "grant encryption failed")?;
        let mut tmp =
            tempfile::NamedTempFile::new_in(self.path.parent().ok_or("unknown grant directory")?)?;
        tmp.write_all(&iv)?;
        tmp.write_all(&sealed)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)?;
        Ok(())
    }
}
