use crate::{
    api::Api,
    settings::{time, SavedSession, Settings},
};
use garlic_state::{self as files, StateError};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, sync::{Arc, Mutex}};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone)]
struct Lease {
    device_id: Uuid,
    generation: u64,
    token: String,
    expires_at: u64,
}
struct Entry {
    lease: Lease,
    session: SavedSession,
}
struct State {
    claims: BTreeMap<String, Arc<Mutex<()>>>,
    inherited: Lease,
    inherited_origin: Option<String>,
    known: BTreeMap<String, Lease>,
    entries: BTreeMap<String, Entry>,
}
pub struct Devices {
    api: Api,
    path: PathBuf,
    origins: PathBuf,
    state: Mutex<State>,
    signer: Option<InstallationSigner>,
    rotate: Option<InstallationRotator>,
}

pub type InstallationSigner = std::sync::Arc<dyn Fn() -> Result<String, StateError> + Send + Sync>;
pub(crate) type InstallationRotator = std::sync::Arc<dyn Fn() -> Result<(), StateError> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceAccessError {
    NotAuthorized,
    InUse,
    LimitReached,
    SubscriptionExpired,
}

impl std::fmt::Display for DeviceAccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAuthorized => "device_not_authorized",
            Self::InUse => "HTTP 409: device_in_use",
            Self::LimitReached => "device_limit_reached",
            Self::SubscriptionExpired => "subscription_expired",
        })
    }
}

impl std::error::Error for DeviceAccessError {}

impl DeviceAccessError {
    fn from_code(status: u16, code: &str) -> Option<Self> {
        match (status, code) {
            (403, "device_not_authorized") | (409, "invalid_device_binding") => Some(Self::NotAuthorized),
            (409, "device_in_use") => Some(Self::InUse),
            (409, "device_limit_reached") => Some(Self::LimitReached),
            (402, _) => Some(Self::SubscriptionExpired),
            _ => None,
        }
    }

    pub fn from_response(status: u16, body: &[u8]) -> Option<Self> {
        let payload = serde_json::from_slice::<serde_json::Value>(body).ok()?;
        let detail = &payload["error"];
        Self::from_code(status, detail.as_str().or_else(|| detail["code"].as_str())?)
    }
}

impl Devices {
    #[cfg(target_os="android")]
    pub(crate) fn seed_installation(settings: &Settings, device_id: Uuid) -> Result<(), StateError> {
        files::edit_or_create(&settings.side("device.json"),
            || Ok(Lease { device_id, generation: 0, token: String::new(), expires_at: 0 }),
            |lease| if lease.device_id == device_id { Ok(()) } else { Err("installation identity changed".into()) })
    }
    pub fn new(api: Api, settings: &Settings) -> Result<Self, StateError> {
        Self::with_signer(api, settings, None)
    }

    pub(crate) fn with_signer(api: Api, settings: &Settings, signer: Option<InstallationSigner>) -> Result<Self, StateError> {
        #[cfg(windows)]
        let signer = signer.or_else(|| {
            let settings = settings.clone();
            Some(std::sync::Arc::new(move || crate::subscription_pairing::lease_proof(&settings)))
        });
        #[cfg(windows)]
        let rotate: Option<InstallationRotator> = {
            let settings = settings.clone();
            Some(std::sync::Arc::new(move || crate::subscription_pairing::rotate_installation_key(&settings)))
        };
        #[cfg(not(windows))]
        let rotate: Option<InstallationRotator> = None;
        let path = settings.side("device.json");
        let saved = files::edit_or_create(
            &path,
            || {
                Ok(Lease {
                    device_id: Uuid::new_v4(),
                    generation: 0,
                    token: String::new(),
                    expires_at: 0,
                })
            },
            |l| {
                if l.device_id.is_nil() {
                    return Err("invalid stored device identifier".into());
                }
                Ok(l.clone())
            },
        )?;
        let origins = settings.side("device-origins.json");
        let known = files::edit_or_create(
            &origins,
            || Ok(BTreeMap::new()),
            |book: &mut BTreeMap<String, Lease>| {
                book.retain(|_, lease| {
                    lease.device_id == saved.device_id && lease.expires_at > time()
                });
                Ok(book.clone())
            },
        )?;
        // A legacy lease has no issuer field. Only import it for the single
        // authenticated origin when no per-origin lease history exists.
        let inherited_origin = if known.is_empty() && !saved.token.is_empty() && saved.expires_at > time() {
            let sessions = settings.sessions()?;
            if sessions.entries.len() == 1 {
                sessions.entries.into_keys().next()
            } else {
                None
            }
        } else {
            None
        };
        Ok(Self {
            api,
            path,
            origins,
            signer,
            rotate,
            state: Mutex::new(State {
                claims: BTreeMap::new(),
                inherited: saved,
                inherited_origin,
                known,
                entries: Default::default(),
            }),
        })
    }
    fn record(&self, url: &str, lease: &Lease, selected: bool) -> Result<(), StateError> {
        files::edit_or_create(
            &self.origins,
            || Ok(BTreeMap::new()),
            |book: &mut BTreeMap<String, Lease>| {
                book.retain(|_, old| old.device_id == lease.device_id && old.expires_at > time());
                let previous = book.get(url);
                if previous.is_none_or(|old| old.generation <= lease.generation) {
                    book.insert(url.to_owned(), lease.clone());
                }
                Ok(())
            },
        )?;
        files::edit_or_create(
            &self.path,
            || Ok(lease.clone()),
            |last: &mut Lease| {
                // Older programs expect the last selected lease in the original file.
                if last.device_id == lease.device_id && (selected || last.token == lease.token) {
                    *last = lease.clone();
                }
                Ok(())
            },
        )
    }
    fn renew(
        &self,
        url: &str,
        session: &SavedSession,
        lease: &mut Lease,
    ) -> Result<(), StateError> {
        self.api.call(
            url,
            Method::POST,
            "/v1/auth/device/renew",
            Some(&session.token),
            None,
            Some(&json!({"token":lease.token})),
        )?;
        lease.expires_at = time() + 60;
        Ok(())
    }
    pub fn claim(
        &self,
        url: &str,
        session: &SavedSession,
        takeover: bool,
    ) -> Result<Option<String>, StateError> {
        self.claim_for_route(url, session, takeover, false)
    }

    pub(crate) fn claim_for_route(
        &self,
        url: &str,
        session: &SavedSession,
        takeover: bool,
        installation_leases: bool,
    ) -> Result<Option<String>, StateError> {
        let bound = installation_leases || session.token.starts_with("gs_") || session.token.starts_with("gp_");
        let suitable = |lease: &Lease| !bound || lease.token.starts_with("gd_");
        // Serialize claim/renew for this issuer only. A timeout on one node
        // must not hold the device cache lock needed by every other route.
        let gate = self.state.lock().unwrap().claims.entry(url.to_owned()).or_default().clone();
        let _claim = gate.lock().unwrap();
        let s = self.state.lock().unwrap();
        if let Some(e) = s.entries.get(url).filter(|e| {
            !takeover && e.session.token == session.token && e.lease.expires_at > time() + 10
                && suitable(&e.lease)
        }) {
            return Ok(Some(e.lease.token.clone()));
        }
        // Never send an unidentified legacy lease to multiple coordinators.
        let known = s.known.get(url);
        let inherited = Some(&s.inherited).filter(|lease| {
            s.inherited_origin.as_deref() == Some(url)
                && known.is_none_or(|old| old.token != lease.token)
        });
        let candidates: Vec<_> = known.into_iter().chain(inherited).filter(|lease| suitable(lease)).cloned().collect();
        let device_id = s.inherited.device_id;
        drop(s);
        let mut renewed = None;
        let mut rotated = false;
        if !takeover {
            for mut lease in candidates {
                if rotated {
                    break;
                }
                if lease.expires_at <= time() || lease.token.is_empty() {
                    continue;
                }
                match self.renew(url, session, &mut lease) {
                    Ok(()) => {
                        renewed = Some(lease);
                        break;
                    }
                    Err(error) if error.downcast_ref() == Some(&DeviceAccessError::NotAuthorized) => {
                        self.forget_rejected(url, &lease.token);
                        if rotated {
                            return Err(error);
                        }
                        rotated = true;
                        if let Some(rotate) = &self.rotate {
                            rotate()?;
                        }
                        continue;
                    }
                    Err(_) => {}
                }
            }
        }
        let lease = if let Some(lease) = renewed {
            lease
        } else {
            let mut request = json!({"device_id":device_id,"takeover":takeover});
            if bound {
                let signer = self.signer.as_ref().ok_or("the device signing key is unavailable")?;
                request["installation_proof"] = json!(signer()?);
            }
            let value = match self.api.call(
                url,
                Method::POST,
                "/v1/auth/device/claim",
                Some(&session.token),
                None,
                Some(&request),
            ) {
                Ok(value) => value,
                Err(error)
                    if !rotated
                        && error.downcast_ref::<DeviceAccessError>()
                            == Some(&DeviceAccessError::NotAuthorized) =>
                {
                    rotated = true;
                    if let Some(rotate) = &self.rotate {
                        rotate()?;
                    }
                    let mut retry = json!({"device_id": device_id, "takeover": takeover});
                    if bound {
                        let signer = self.signer.as_ref().ok_or("the device signing key is unavailable")?;
                        retry["installation_proof"] = json!(signer()?);
                    }
                    self.api.call(
                        url,
                        Method::POST,
                        "/v1/auth/device/claim",
                        Some(&session.token),
                        None,
                        Some(&retry),
                    )?
                }
                Err(error) => return Err(error),
            };
            if bound && !value["token"].as_str().is_some_and(|token| token.starts_with("gd_")) {
                return Err("the server did not issue an installation-bound lease".into());
            }
            serde_json::from_value::<Lease>(value)?
        };
        // Stock coordinators use this tuple for accounts exempt from device leases.
        if lease.device_id == device_id
            && lease.generation == 0
            && lease.expires_at == u64::MAX
            && lease.token.is_empty()
        {
            return Ok(None);
        }
        if lease.device_id != device_id
            || lease.token.is_empty()
            || lease.expires_at <= time()
        {
            return Err("invalid device claim response".into());
        }
        let mut s = self.state.lock().unwrap();
        self.record(url, &lease, true)?;
        let token = lease.token.clone();
        s.known.insert(url.to_owned(), lease.clone());
        s.entries.insert(
            url.into(),
            Entry {
                lease,
                session: session.clone(),
            },
        );
        Ok(Some(token))
    }
    pub fn forget_rejected(&self, url: &str, token: &str) {
        let mut s = self.state.lock().unwrap();
        if s.entries.get(url).is_some_and(|e| e.lease.token == token) {
            s.entries.remove(url);
        }
        if s.known.get(url).is_some_and(|l| l.token == token) {
            s.known.remove(url);
        }
    }
    pub fn maintain(&self) -> Option<DeviceAccessError> {
        let mut authorization = None;
        let due: Vec<_> = self.state.lock().unwrap().entries.iter()
            .filter(|(_, e)| e.lease.expires_at <= time() + 35)
            .map(|(url, e)| (url.clone(), e.session.clone(), e.lease.clone()))
            .collect();
        for (url, session, mut lease) in due {
            // A slow authority must not stall unrelated connections using cached leases.
            if let Err(error) = self.renew(&url, &session, &mut lease) {
                if let Some(reason) = error.downcast_ref::<DeviceAccessError>() {
                    if *reason == DeviceAccessError::NotAuthorized && self.rotate.is_some() {
                        if let Some(rotate) = &self.rotate {
                            let _ = rotate();
                        }
                    }
                    authorization = Some(*reason);
                    self.forget_rejected(&url, &lease.token);
                } else if error.to_string() == "HTTP 409: device_in_use" {
                    self.forget_rejected(&url, &lease.token);
                }
                continue;
            }
            let mut s = self.state.lock().unwrap();
            let Some(current) = s.entries.get_mut(&url) else { continue };
            if current.session.token != session.token || current.lease.token != lease.token
                || current.lease.expires_at > lease.expires_at { continue; }
            current.lease = lease.clone();
            let _ = self.record(&url, &lease, false);
            s.known.insert(url, lease);
        }
        authorization
    }
    pub fn release(&self) {
        let mut s = self.state.lock().unwrap();
        for (url, e) in std::mem::take(&mut s.entries) {
            let released = self.api.call(
                &url,
                Method::POST,
                "/v1/auth/device/release",
                Some(&e.session.token),
                None,
                Some(&json!({"token":e.lease.token})),
            );
            if released.is_ok() {
                let _ = files::edit_or_create(
                    &self.origins,
                    || Ok(BTreeMap::new()),
                    |book: &mut BTreeMap<String, Lease>| {
                        if book
                            .get(&url)
                            .is_some_and(|lease| lease.token == e.lease.token)
                        {
                            book.remove(&url);
                        }
                        Ok(())
                    },
                );
                s.known.remove(&url);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Config;
    use std::{io::{BufRead, BufReader, Write}, net::TcpListener, sync::mpsc, thread, time::Duration};

    #[test]
    fn device_denial_is_distinct_from_network_errors_and_occupied_slots() {
        let classify = DeviceAccessError::from_response;
        assert_eq!(classify(403, br#"{"error":"device_not_authorized"}"#), Some(DeviceAccessError::NotAuthorized));
        assert_eq!(classify(409, br#"{"error":{"code":"invalid_device_binding"}}"#), Some(DeviceAccessError::NotAuthorized));
        assert_eq!(classify(409, br#"{"error":"device_in_use"}"#), Some(DeviceAccessError::InUse));
        assert_eq!(classify(409, br#"{"error":"device_limit_reached"}"#), Some(DeviceAccessError::LimitReached));
        assert_eq!(classify(403, br#"{"error":"installation_proof_required"}"#), None);
        assert_eq!(classify(503, br#"{"error":"device_not_authorized"}"#), None);
        assert_eq!(classify(403, b"Forbidden"), None);
    }
    #[test]
    fn stalled_claim_does_not_hold_other_issuers_cache() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let settings = Settings { config: dir.join("client.json") };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let slow = format!("http://{}", listener.local_addr().unwrap());
        let fast = "http://127.0.0.1:1".to_owned();
        settings.save_key("fixture", vec![slow.clone(), fast.clone()]).unwrap();
        let session = settings.sessions().unwrap().entries[&fast].clone();
        let devices = Devices::new(Api::new(&Config::default(), &settings).unwrap(), &settings).unwrap();
        let device_id = devices.state.lock().unwrap().inherited.device_id;
        devices.state.lock().unwrap().entries.insert(fast.clone(), Entry {
            session: session.clone(),
            lease: Lease { device_id, generation: 1, token: "cached".into(), expires_at: time()+300 },
        });
        let (pending_tx,pending_rx) = mpsc::channel();
        let (finish_tx,finish_rx) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let (mut socket,_) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&socket).read_line(&mut line).unwrap();
                assert!(line.starts_with("POST /v1/auth/device/claim "));
                pending_tx.send(()).unwrap();
                finish_rx.recv_timeout(Duration::from_secs(3)).ok();
                let _ = socket.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n");
            });
            let slow_request = scope.spawn(|| devices.claim(&slow, &session, false));
            pending_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let (done_tx,done_rx) = mpsc::channel();
            let d = &devices;
            let s = &session;
            scope.spawn(move || done_tx.send(d.claim(&fast,s,false)).unwrap());
            let fast_result = done_rx.recv_timeout(Duration::from_secs(1));
            finish_tx.send(()).unwrap();
            assert_eq!(fast_result.unwrap().unwrap().as_deref(), Some("cached"));
            assert!(slow_request.join().unwrap().is_err());
        });
        std::fs::remove_dir_all(dir).unwrap();
    }
}
