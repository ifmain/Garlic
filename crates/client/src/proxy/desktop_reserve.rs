//! Only an approved, enabled personal HTTPS slot can serve as a TrustTunnel reserve.
use super::{
    connector::{managed_https::{FixedDial, ManagedHttps}, monitor_slot, SlotGate},
    *,
};

struct Candidate {
    host: String,
    address: String,
    gate: Arc<SlotGate>,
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
                (!addresses.is_empty()).then_some(Candidate { https, gate, host, address, addresses })
            })
            .collect();
        Self { candidates, physical: (!proxy_only).then(Default::default) }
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
        Self {
            candidates: vec![Candidate { host: "fixture-only".into(), address, gate, https, addresses: vec![local] }],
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
