//! Only an approved, enabled personal HTTPS slot can serve as a TrustTunnel reserve.
use super::{
    connector::{managed_https::{FixedDial, ManagedHttps}, monitor_slot, SlotGate},
    *,
};

enum Permission {
    Slot(Arc<SlotGate>),
    #[cfg(windows)]
    Profile {
        settings: Settings,
        signed: Vec<u8>,
        expires_at: u64,
        peers: Vec<SocketAddr>,
        checked: Mutex<Option<(Instant, bool)>>,
    },
}

impl Permission {
    fn allows_https(&self, address: &str) -> bool {
        match self {
            Self::Slot(slot) => slot.allows_https(address),
            #[cfg(windows)]
            Self::Profile { settings, signed, expires_at, peers, checked } => {
                if time() >= *expires_at { return false; }
                let mut cache = checked.lock().unwrap();
                if let Some((at, ok)) = *cache {
                    if at.elapsed() < Duration::from_millis(200) { return ok; }
                }
                let allowed = super::reserve_profile::read_approval(&settings.side(PROFILE))
                    .is_ok_and(|bytes| bytes == *signed)
                    && crate::maintenance::cached(settings).is_ok_and(|nodes|
                        crate::maintenance::origin_available(address, &nodes) && peers.iter().all(|peer|
                            crate::maintenance::host_available(&peer.ip().to_string(), &nodes)));
                *cache = Some((Instant::now(), allowed));
                allowed
            }
        }
    }
}

#[cfg(windows)]
const PROFILE: &str = "https-reserve.approved.json";

struct Candidate {
    host: String,
    address: String,
    gate: Arc<Permission>,
    https: Arc<ManagedHttps>,
    addresses: Vec<SocketAddr>,
}

pub(crate) struct DesktopReserve {
    candidates: Vec<Candidate>,
    #[cfg(windows)]
    physical: Option<crate::tunnel::ReserveEgress>,
}

impl DesktopReserve {
    #[cfg(windows)]
    pub(crate) fn load(settings: &Settings, proxy_only: bool) -> Self {
        use std::net::ToSocketAddrs;
        let candidates = network_slots(settings)
            .into_iter()
            .flat_map(|slot| slot.peers)
            .filter(|peer| peer.enabled())
            .filter_map(|peer| Some((peer.https_config()?, peer.gate?, peer.host, peer.port, peer.address)))
            .take(4)
            .filter_map(|(https, gate, host, port, address)| {
                let addresses: Vec<_> = (host.as_str(), port)
                    .to_socket_addrs().ok()?
                    .filter(|addr| proxy_only || addr.is_ipv4() || addr.ip().is_loopback())
                    .take(4)
                    .collect();
                (!addresses.is_empty()).then_some(Candidate { https, gate: Arc::new(Permission::Slot(gate)), host, address, addresses })
            })
            .collect();
        Self { candidates, physical: (!proxy_only).then(Default::default) }
    }

    #[cfg(windows)]
    fn approved(settings: &Settings, bytes: &[u8]) -> Result<super::reserve_profile::Validated, StateError> {
        settings.load_effective()?.storage_urls.iter()
            .find_map(|origin| super::reserve_profile::validate(bytes, origin).ok())
            .ok_or_else(|| "Проверьте вход, подпись и срок действия профиля резерва.".into())
    }

    #[cfg(windows)]
    pub(crate) fn install(settings: &Settings, source: &std::path::Path) -> Result<Value, StateError> {
        let bytes = super::reserve_profile::read_approval(source)?;
        let doc = Self::approved(settings, &bytes)?;
        if !settings.sessions()?.entries.get(&doc.ordinary_origin)
            .is_some_and(|s| !s.token.is_empty() && s.expires_at > time()) {
            return Err("Для установки профиля войдите в его подписку.".into());
        }
        ManagedHttps::new(&doc.reserve_origin, doc.metadata, &settings.side("installation-key.json"))?;
        garlic_state::save_bytes(&settings.side(PROFILE), &bytes)?;
        Ok(serde_json::json!({"origin":doc.reserve_origin, "subscription_origin":doc.ordinary_origin, "expires_at":doc.expires_at}))
    }

    #[cfg(windows)]
    pub(crate) fn from_profile(settings: &Settings, proxy_only: bool) -> Result<Self, StateError> {
        let bytes = super::reserve_profile::read_approval(&settings.side(PROFILE))?;
        let doc = Self::approved(settings, &bytes)?;
        let https = Arc::new(ManagedHttps::new(&doc.reserve_origin, doc.metadata, &settings.side("installation-key.json"))?);
        let gate = Arc::new(Permission::Profile {
            settings: Settings { config: settings.config.clone() }, signed: bytes,
            expires_at: doc.expires_at, peers: doc.addresses.clone(), checked: Default::default(),
        });
        let candidate = Candidate { host: doc.reserve_origin.clone(), address: doc.reserve_origin,
            addresses: doc.addresses, https, gate };
        Ok(Self { candidates: vec![candidate], physical: (!proxy_only).then(Default::default) })
    }

    #[cfg(windows)]
    pub(crate) fn enabled(&self) -> bool {
        self.candidates.iter().any(|candidate| candidate.gate.allows_https(&candidate.address))
    }

    #[cfg(windows)]
    pub(crate) fn egress(&self) -> Option<crate::tunnel::ReserveEgress> {
        self.physical.clone()
    }

    #[cfg(test)]
    pub(super) fn fixture(https: Arc<ManagedHttps>, local: SocketAddr, address: String, gate: Arc<SlotGate>) -> Self {
        Self::fixture_routes(vec![(https, local, address)], gate)
    }

    #[cfg(test)]
    pub(super) fn fixture_routes(routes: Vec<(Arc<ManagedHttps>, SocketAddr, String)>, gate: Arc<SlotGate>) -> Self {
        Self {
            candidates: routes.into_iter().map(|(https, local, address)| Candidate {
                host: "fixture-only".into(), address, gate: Arc::new(Permission::Slot(gate.clone())), https, addresses: vec![local]
            }).collect(),
            #[cfg(windows)]
            physical: None,
        }
    }

    fn dial(&self, candidate: &Candidate, before_capture: bool) -> FixedDial {
        #[cfg(not(windows))]
        let _ = before_capture;
        FixedDial {
            addresses: candidate.addresses.clone(),
            #[cfg(windows)]
            physical: if before_capture { None } else { self.physical.clone() },
            #[cfg(all(test, unix))]
            protect: None,
        }
    }

    pub(crate) async fn startup_host(&self) -> Result<String, StateError> {
        tokio::time::timeout(Duration::from_secs(7), async {
            let c = self.candidates.iter().find(|c| c.gate.allows_https(&c.address))
                .ok_or("no enabled managed HTTPS reserve")?;
            // Test only authenticated grant issuance; do not contact a probe site.
            c.https.confirm(&self.dial(c, true)).await?;
            if !c.gate.allows_https(&c.address) { return Err("managed HTTPS slot disabled".into()); }
            Ok(c.host.clone())
        }).await?
    }

    pub(crate) async fn open(&self, dest: &str) -> Result<ReserveStream, StateError> {
        if !valid_connect_authority(dest) || dest.len() > 260 || dest.bytes().any(|c| c <= 32 || c == 127) {
            return Err("invalid CONNECT destination".into());
        }
        tokio::time::timeout(Duration::from_secs(7), async {
            let c = self.candidates.iter().find(|c| c.gate.allows_https(&c.address))
                .ok_or("no enabled managed HTTPS reserve")?;
            let remote = c.https.connect_fixed(&self.dial(c, false), dest).await?;
            if !c.gate.allows_https(&c.address) { return Err("managed HTTPS slot disabled".into()); }
            let gate = c.gate.clone();
            let address = c.address.clone();
            Ok(monitor_slot(move || gate.allows_https(&address), remote))
        }).await?
    }
}
