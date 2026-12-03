//! Managed HTTPS secrets never enter user settings or an installed WASM guest.
use super::*;
use rustls::pki_types::{CertificateDer, ServerName};
use serde::Deserialize;
use std::path::Path;
use tokio::sync::Mutex;

use super::super::reserve_proof::{valid_audience, DeviceIdentity, ReserveProofChallenge};
#[cfg(any(windows, test))]
use super::super::reserve_proof::SignedReserveProof;
#[cfg(any(target_os = "android", test))]
use super::super::reserve_proof::AndroidReserveSigner;

#[derive(Debug)]
struct IssuerDenied;

impl std::fmt::Display for IssuerDenied {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("reserve issuer denied device access")
    }
}

impl std::error::Error for IssuerDenied {}

const USERNAME: &str = "garlic-reserve";
const TOKEN_PREFIX: &str = "garlic-http1_";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::proxy) struct Metadata {
    pub(in crate::proxy) audience: String,
    /// Explicit trust anchor and pinned leaf, DER in standard base64.
    pub(in crate::proxy) ca_der: String,
    pub(in crate::proxy) leaf_der: String,
}

#[cfg(windows)]
struct WindowsIdentity(ring::signature::Ed25519KeyPair);
#[cfg(windows)]
impl DeviceIdentity for WindowsIdentity {
    fn sign_proof(&self, proof: ReserveProofChallenge<'_>) -> Result<SignedReserveProof, StateError> {
        use ring::signature::KeyPair;
        let installation_key = self.0.public_key().as_ref().try_into()?;
        let signature = self.0.sign(&proof.transcript(&installation_key)).as_ref().try_into()?;
        Ok(SignedReserveProof { installation_key, signature })
    }
}

fn load_identity(path: &Path) -> Result<Box<dyn DeviceIdentity>, StateError> {
    #[cfg(windows)]
    {
        // Same existing per-installation identity and current-user DPAPI
        // protection as subscription pairing. Never create a substitute key.
        use crate::settings::windows;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err("invalid protected installation key".into());
        }
        let protected: String = serde_json::from_slice(&bytes).map_err(|_| "invalid protected installation key")?;
        if !protected.starts_with("dpapi:") || protected.len() > 4096 {
            return Err("invalid protected installation key".into());
        }
        let decoded = windows::decode(&protected).map_err(|_| "protected installation key unavailable")?;
        let private = URL_SAFE_NO_PAD.decode(decoded).map_err(|_| "invalid protected installation key")?;
        let key = ring::signature::Ed25519KeyPair::from_pkcs8(&private)
            .map_err(|_| "invalid protected installation key")?;
        Ok(Box::new(WindowsIdentity(key)))
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("managed HTTPS installation signing unavailable on this platform".into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    audience: String,
    username: String,
    password: String,
    expires_at: u64,
}

#[derive(Default)]
struct Cache {
    current: Option<Arc<Grant>>,
    cool_until: Option<Instant>,
}

pub(in crate::proxy) struct ManagedHttps {
    audience: String,
    authority: String,
    name: ServerName<'static>,
    host: String,
    port: u16,
    leaf: CertificateDer<'static>,
    tls: tokio_rustls::TlsConnector,
    identity: Box<dyn DeviceIdentity>,
    cache: Mutex<Cache>,
}

/// A Windows desktop reserve is resolved before tunnel capture. After
/// startup its sockets are restricted to the prepared physical interface.
#[cfg(any(windows, target_os = "android", test))]
pub(in crate::proxy) struct FixedDial {
    pub addresses: Vec<SocketAddr>,
    #[cfg(windows)]
    pub physical: Option<crate::tunnel::ReserveEgress>,
    #[cfg(any(target_os = "android", all(test, unix)))]
    pub protect: Option<Arc<crate::proxy::ProtectSocket>>,
}

#[cfg(any(target_os = "android", all(test, unix)))]
async fn protected_socket(
    addresses: &[SocketAddr],
    protect: &crate::proxy::ProtectSocket,
) -> Result<Socket, StateError> {
    use std::os::fd::AsRawFd;
    for address in addresses {
        let socket = match address {
            SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4()?,
            SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6()?,
        };
        // Do not connect or resolve anything if the VPN service refuses
        // to protect this specific socket. No ordinary socket fallback.
        if !protect(socket.as_raw_fd()) {
            return Err("Android VPN refused to protect reserve socket".into());
        }
        if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(2), socket.connect(*address)).await {
            return Ok(stream);
        }
    }
    Err("protected Android reserve address unreachable".into())
}

enum Dial<'a> {
    AsConfigured,
    #[cfg(any(windows, target_os = "android", test))]
    Fixed(&'a FixedDial),
    #[cfg(not(any(windows, target_os = "android", test)))]
    _Unused(std::marker::PhantomData<&'a ()>),
}

impl ManagedHttps {
    pub(in crate::proxy) fn new(
        address: &str,
        metadata: Metadata,
        installation_key: &Path,
    ) -> Result<Self, StateError> {
        Self::with_identity(address, metadata, load_identity(installation_key)?)
    }

    /// Android callers must select approved slot metadata before binding this
    /// callback. There is no Android filesystem or password identity fallback.
    #[cfg(any(target_os = "android", test))]
    pub(in crate::proxy) fn with_android_identity(
        address: &str, metadata: Metadata, signer: AndroidReserveSigner,
    ) -> Result<Self, StateError> {
        Self::with_identity(address, metadata, Box::new(signer))
    }

    fn with_identity(address: &str, metadata: Metadata, identity: Box<dyn DeviceIdentity>) -> Result<Self, StateError> {
        if !valid_audience(&metadata.audience) {
            return Err("invalid managed HTTPS audience".into());
        }
        let url = url::Url::parse(address)?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
            || url.query().is_some() || url.fragment().is_some() || url.path() != "/"
        {
            return Err("invalid managed HTTPS origin".into());
        }
        let host = url.host_str().ok_or("managed HTTPS host missing")?
            .trim_matches(['[', ']']).to_owned();
        let port = url.port_or_known_default().filter(|p| *p != 0).ok_or("missing managed HTTPS port")?;
        let authority = url[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
        if metadata.ca_der.is_empty() || metadata.leaf_der.is_empty()
            || metadata.ca_der.len() > 8192 || metadata.leaf_der.len() > 8192
        {
            return Err("managed HTTPS pin or trust anchor missing or oversized".into());
        }
        let leaf = CertificateDer::from(STANDARD.decode(metadata.leaf_der)?);
        if leaf.is_empty() {
            return Err("managed HTTPS leaf pin is empty".into());
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(STANDARD.decode(metadata.ca_der)?))?;
        let mut cfg = rustls::ClientConfig::builder_with_provider(
            Arc::new(rustls::crypto::ring::default_provider()),
        ).with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            audience: metadata.audience,
            authority,
            name: ServerName::try_from(host.clone())?,
            host,
            port,
            leaf,
            tls: tokio_rustls::TlsConnector::from(Arc::new(cfg)),
            identity,
            cache: Default::default(),
        })
    }

    async fn pinned(&self, dial: &Dial<'_>) -> Result<Stream, StateError> {
        let socket = match dial {
            Dial::AsConfigured => Socket::connect((self.host.as_str(), self.port)).await?,
            #[cfg(any(windows, target_os = "android", test))]
            Dial::Fixed(dial) => {
                #[cfg(windows)]
                if let Some(cell) = &dial.physical {
                    // An unset endpoint after capture must never fall back
                    // to normal resolution or a regular socket.
                    let egress = cell.get().ok_or("reserve physical egress is not ready")?;
                    let mut connected = None;
                    for address in &dial.addresses {
                        let attempt = async {
                            if address.ip().is_loopback() {
                                Socket::connect(*address).await
                            } else {
                                egress.tcp(*address).await
                            }
                        };
                        if let Ok(Ok(socket)) = tokio::time::timeout(Duration::from_secs(1), attempt).await {
                            connected = Some(socket);
                            break;
                        }
                    }
                    connected.ok_or("managed HTTPS reserve physical path is unavailable")?
                } else {
                    Socket::connect(dial.addresses.as_slice()).await?
                }
                #[cfg(any(target_os = "android", all(test, unix)))]
                if let Some(protect) = &dial.protect {
                    protected_socket(&dial.addresses, protect.as_ref()).await?
                } else {
                    #[cfg(target_os = "android")]
                    return Err("Android reserve protection missing".into());
                    #[cfg(not(target_os = "android"))]
                    Socket::connect(dial.addresses.as_slice()).await?
                }
                #[cfg(not(any(windows, target_os = "android", all(test, unix))))]
                Socket::connect(dial.addresses.as_slice()).await?
            }
            #[cfg(not(any(windows, target_os = "android", test)))]
            Dial::_Unused(_) => unreachable!(),
        };
        socket.set_nodelay(true)?;
        let tls = self.tls.connect(self.name.clone(), socket).await?;
        let peer = tls.get_ref().1;
        if peer.alpn_protocol() != Some(b"http/1.1") ||
            peer.peer_certificates().and_then(|v| v.first()) != Some(&self.leaf)
        {
            return Err("managed HTTPS peer certificate or ALPN mismatch".into());
        }
        Ok(Box::new(tls))
    }

    async fn fetch(&self, dial: &Dial<'_>) -> Result<Grant, StateError> {
        let mut stream = self.pinned(dial).await?;
        let mut nonce = [0;32];
        rustls::crypto::ring::default_provider().secure_random.fill(&mut nonce)
            .map_err(|_| "secure random source unavailable")?;
        let expires = i64::try_from(crate::settings::time())?.checked_add(35)
            .ok_or("managed HTTPS clock invalid")?;
        let proof = self.identity.sign_proof(ReserveProofChallenge::new(nonce, expires, &self.audience)?)?;
        let proof = serde_json::to_vec(&serde_json::json!({
            "installation_key": URL_SAFE_NO_PAD.encode(proof.installation_key),
            "nonce": URL_SAFE_NO_PAD.encode(nonce),
            "expires_at": expires,
            "signature": URL_SAFE_NO_PAD.encode(proof.signature),
        }))?;
        let request = format!("POST /v1/reserve/http/issue HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            self.authority, proof.len());
        stream.write_all(request.as_bytes()).await?;
        stream.write_all(&proof).await?;
        let head = headers(&mut stream).await?;
        match status(&head) {
            Some(200) => {}
            Some(401 | 403) => return Err(IssuerDenied.into()),
            _ => return Err("managed HTTPS issuer did not grant access".into()),
        }
        let (mut length, mut no_store) = (None, false);
        for (name, value) in head.lines().skip(1).filter_map(|line| line.split_once(':')) {
            if name.eq_ignore_ascii_case("content-length") {
                if length.is_some() {
                    return Err("duplicate managed HTTPS response length".into());
                }
                length = value.trim().parse::<usize>().ok();
                if length.is_none() {
                    return Err("invalid managed HTTPS response length".into());
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                return Err("unexpected managed HTTPS response framing".into());
            } else if name.eq_ignore_ascii_case("cache-control") {
                no_store |= value.split(',').any(|flag| flag.trim().eq_ignore_ascii_case("no-store"));
            }
        }
        let n = length.filter(|n| (1..=1024).contains(n)).ok_or("managed HTTPS response length invalid")?;
        if !no_store {
            return Err("managed HTTPS issuer omitted no-store".into());
        }
        let mut body = vec![0; n];
        stream.read_exact(&mut body).await?;
        // Never propagate JSON parse errors that might contain a credential.
        let grant: Grant = serde_json::from_slice(&body).map_err(|_| "invalid managed HTTPS grant")?;
        let now = crate::settings::time();
        if grant.audience != self.audience || grant.username != USERNAME
            || !grant.password.strip_prefix(TOKEN_PREFIX).is_some_and(|token|
                token.len() == 43 && URL_SAFE_NO_PAD.decode(token).is_ok_and(|raw| raw.len() == 32))
            || grant.expires_at <= now.saturating_add(2) || grant.expires_at > now.saturating_add(125)
        {
            return Err("managed HTTPS grant scope or expiry mismatch".into());
        }
        Ok(grant)
    }

    async fn grant_via(&self, dial: &Dial<'_>, rejected: Option<&Arc<Grant>>) -> Result<Arc<Grant>, StateError> {
        let mut cache = self.cache.lock().await;
        if let Some(grant) = &cache.current {
            if rejected.is_none_or(|old| !Arc::ptr_eq(old, grant))
                && grant.expires_at > crate::settings::time().saturating_add(2)
            {
                return Ok(grant.clone());
            }
        }
        if cache.cool_until.is_some_and(|until| until > Instant::now()) {
            return Err("managed HTTPS issuer retry delayed".into());
        }
        cache.current = None;
        // Set before awaiting so cancellation of an outer connection cannot
        // bypass the reissue cooldown and cause a surge of token rotations.
        cache.cool_until = Some(Instant::now() + Duration::from_secs(3));
        match tokio::time::timeout(Duration::from_secs(3), self.fetch(dial)).await {
            Ok(Ok(grant)) => {
                let grant = Arc::new(grant);
                cache.current = Some(grant.clone());
                cache.cool_until = None;
                Ok(grant)
            }
            Ok(Err(error)) if error.is::<IssuerDenied>() =>
                Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, IssuerDenied).into()),
            Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "reserve issuer timed out").into()),
            Ok(Err(error)) => Err(error),
        }
    }

    async fn try_tunnel(&self, dial: &Dial<'_>, destination: &str, grant: &Grant) -> Result<Option<Stream>, StateError> {
        let mut stream = self.pinned(dial).await?;
        let credential = STANDARD.encode(format!("{}:{}", grant.username, grant.password));
        let request = format!("CONNECT {destination} HTTP/1.1\r\nHost: {destination}\r\nProxy-Authorization: Basic {credential}\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        match status(&headers(&mut stream).await?) {
            Some(200) => Ok(Some(stream)),
            Some(407) => Ok(None),
            _ => Err("managed HTTPS CONNECT refused".into()),
        }
    }

    pub(super) async fn connect(&self, destination: &str) -> Result<Stream, StateError> {
        self.connect_via(&Dial::AsConfigured, destination).await
    }

    #[cfg(test)]
    async fn grant(&self, rejected: Option<&Arc<Grant>>) -> Result<Arc<Grant>, StateError> {
        self.grant_via(&Dial::AsConfigured, rejected).await
    }

    #[cfg(any(windows, target_os = "android", test))]
    pub(in crate::proxy) async fn confirm(&self, dial: &FixedDial) -> Result<(), StateError> {
        drop(self.grant_via(&Dial::Fixed(dial), None).await?);
        Ok(())
    }

    #[cfg(any(windows, target_os = "android", test))]
    pub(in crate::proxy) async fn connect_fixed(&self, dial: &FixedDial, destination: &str) -> Result<Stream, StateError> {
        self.connect_via(&Dial::Fixed(dial), destination).await
    }

    async fn connect_via(&self, dial: &Dial<'_>, destination: &str) -> Result<Stream, StateError> {
        let grant = self.grant_via(dial, None).await?;
        if let Some(stream) = self.try_tunnel(dial, destination, &grant).await? {
            return Ok(stream);
        }
        let replacement = self.grant_via(dial, Some(&grant)).await?;
        if let Some(stream) = self.try_tunnel(dial, destination, &replacement).await? {
            return Ok(stream);
        }
        let mut cache = self.cache.lock().await;
        if cache.current.as_ref().is_some_and(|current| Arc::ptr_eq(current, &replacement)) {
            cache.current = None;
            cache.cool_until = Some(Instant::now() + Duration::from_secs(3));
        }
        Err("managed HTTPS CONNECT rejected refreshed grant".into())
    }
}

fn status(head: &str) -> Option<u16> {
    let mut line = head.lines().next()?.split_whitespace();
    if line.next()? != "HTTP/1.1" {
        return None;
    }
    line.next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{signature::Signer, ssh_key::{private::Ed25519Keypair, Signature}};

    // All tests use only this deliberately synthetic local fixture identity,
    // never an installed account or an external private key.
    fn fixture_signer() -> AndroidReserveSigner {
        AndroidReserveSigner::new(|challenge| {
            let fixture = Ed25519Keypair::from_seed(&[31; 32]);
            let installation_key = *fixture.public.as_ref();
            let signature: Signature = fixture.try_sign(&challenge.transcript(&installation_key))
                .map_err(|_| "fixture Ed25519 signing failed")?;
            Ok(SignedReserveProof { installation_key, signature: signature.as_bytes().try_into()? })
        })
    }

    #[tokio::test]
    #[ignore = "requires exact isolated HTTPS daemon fixture and ephemeral echo"]
    async fn managed_https_native_loopback() -> Result<(), StateError> {
        tokio::time::timeout(Duration::from_secs(20), async {
            let address = std::env::var("GARLIC_TEST_HTTPS_RESERVE_ORIGIN")?;
            let destination = std::env::var("GARLIC_TEST_HTTPS_RESERVE_ECHO")?;
            let ca = std::fs::read(std::env::var_os("GARLIC_TEST_HTTPS_RESERVE_CA").ok_or("fixture CA absent")?)?;
            let leaf = std::fs::read(std::env::var_os("GARLIC_TEST_HTTPS_RESERVE_LEAF").ok_or("fixture leaf absent")?)?;
            #[cfg(unix)]
            if std::env::var_os("GARLIC_TEST_ANDROID_IMPORT").is_some() {
                crate::proxy::android_reserve::exercise_importer(&ca, &leaf)?;
            }
            let url = url::Url::parse(&address)?;
            if !matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback()) {
                return Err("test daemon must be IPv4 loopback".into());
            }
            let socket: std::net::SocketAddr = destination.parse()?;
            if !socket.ip().is_loopback() {
                return Err("test destination must be loopback".into());
            }
            let make = |audience:&str, leaf:&[u8]| ManagedHttps::with_android_identity(
                &address, Metadata{
                    audience:audience.into(), ca_der:STANDARD.encode(&ca), leaf_der:STANDARD.encode(leaf),
                },
                fixture_signer(),
            );
            let wrong_pin = ManagedHttps::with_android_identity(&address,
                Metadata { audience: "loopback-test/http".into(), ca_der: STANDARD.encode(&ca), leaf_der: STANDARD.encode(&ca) },
                AndroidReserveSigner::new(|_| panic!("untrusted peer must never trigger app signing")),
            )?;
            assert!(wrong_pin.grant(None).await.is_err());
            let wrong_audience = make("loopback-other/http", &leaf)?;
            let refusal = wrong_audience.grant(None).await.err().expect("issuer must reject the proof");
            assert_eq!(refusal.downcast_ref::<std::io::Error>().map(|e| e.kind()),
                       Some(std::io::ErrorKind::PermissionDenied));
            let peer = make("loopback-test/http", &leaf)?;
            async fn echo(peer: &ManagedHttps, destination: &str) -> Result<(),StateError> {
                let mut stream = peer.connect(destination).await?;
                let bytes = b"native client HTTPS reserve echo";
                stream.write_all(bytes).await?;
                let mut echoed = vec![0; bytes.len()];
                stream.read_exact(&mut echoed).await?;
                assert_eq!(&echoed,bytes);
                Ok(())
            }
            echo(&peer,&destination).await?;
            let cached = peer.grant(None).await?;
            echo(&peer,&destination).await?;
            assert!(Arc::ptr_eq(&cached, &peer.grant(None).await?));
            let other = peer.fetch(&Dial::AsConfigured).await?; // separate valid proof rotates the server grant
            assert!(other.password != cached.password);
            echo(&peer,&destination).await?; // old cache gets 407, refreshes once, reconnects
            assert!(!Arc::ptr_eq(&cached, &peer.grant(None).await?));

            let gate_file = std::env::temp_dir().join(format!("garlic-https-slot-fixture-{}.json", uuid::Uuid::new_v4()));
            struct RemoveOnlyFixture(std::path::PathBuf);
            impl Drop for RemoveOnlyFixture {
                fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
            }
            let _cleanup = RemoveOnlyFixture(gate_file.clone());
            std::fs::write(&gate_file, serde_json::json!({
                "enabled": true, "connections":[{"kind":"https","address":address}]
            }).to_string())?;
            let daemon: SocketAddr = format!("127.0.0.1:{}",url.port_or_known_default().unwrap()).parse()?;
            #[cfg(windows)]
            {
                let settings = crate::settings::Settings { config: gate_file.with_extension("client") };
                let _status_cleanup = RemoveOnlyFixture(settings.side("node-maintenance.json"));
                let primary = "https://w3.cs2u.ru:8443";
                let alternate = "https://s3.cs2u.ru:8443";
                std::fs::write(&gate_file, serde_json::json!({"enabled":true, "connections":[
                    {"kind":"https","address":primary},{"kind":"https","address":alternate}
                ]}).to_string())?;
                let gate = Arc::new(SlotGate::new(gate_file.clone()).with_maintenance(&settings));
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let observed = listener.local_addr()?;
                let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let count = accepts.clone();
                let observer = tokio::spawn(async move {
                    while let Ok((mut input, _)) = listener.accept().await {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        tokio::spawn(async move {
                            let mut output = tokio::net::TcpStream::connect(daemon).await?;
                            tokio::io::copy_bidirectional(&mut input, &mut output).await
                        });
                    }
                });
                let routes = crate::proxy::DesktopReserve::fixture_routes(vec![
                    (Arc::new(make("loopback-test/http", &leaf)?), observed, primary.to_owned()),
                    (Arc::new(make("loopback-test/http", &leaf)?), daemon, alternate.to_owned())
                ], gate);
                for offline in [false, true, false] {
                    let nodes = if offline { vec!["t2"] } else { Vec::new() };
                    garlic_state::save(&settings.side("node-maintenance.json"), &nodes)?;
                    let before = accepts.load(std::sync::atomic::Ordering::SeqCst);
                    let mut stream = routes.open(&destination).await?;
                    stream.write_all(b"maintenance-cycle").await?;
                    let mut echoed = [0;17];
                    stream.read_exact(&mut echoed).await?;
                    assert_eq!(&echoed,b"maintenance-cycle");
                    assert_eq!(accepts.load(std::sync::atomic::Ordering::SeqCst) == before, offline);
                }
                observer.abort();
                std::fs::write(&gate_file, serde_json::json!({"enabled":true,"connections":[
                    {"kind":"https","address":address}
                ]}).to_string())?;
            }
            let reserve = Arc::new(crate::proxy::DesktopReserve::fixture(
                Arc::new(peer), daemon, address.clone(),
                Arc::new(SlotGate::new(gate_file.clone())),
            ));
            crate::trusttunnel::test_desktop_fallback(reserve, daemon, &ca, &destination, gate_file.clone()).await?;

            #[cfg(unix)]
            {
                use std::sync::atomic::{AtomicUsize, Ordering};
                let never = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                assert!(protected_socket(&[never.local_addr()?], &|_| false).await.is_err());
                assert!(tokio::time::timeout(Duration::from_millis(35), never.accept()).await.is_err(),
                    "refused Android protection must not connect");
                // The signature verifier has its own tests; this fixture
                // exercises the exact socket and authorization path in isolation.
                std::fs::write(&gate_file, b"synthetic already verified approval")?;
                let calls = Arc::new(AtomicUsize::new(0));
                let callback = calls.clone();
                let android = Arc::new(crate::proxy::AndroidHttpsReserve::fixture(
                    make("loopback-test/http", &leaf)?, daemon, gate_file.clone(),
                    Arc::new(move |_| { callback.fetch_add(1, Ordering::SeqCst); true }),
                )?);
                crate::trusttunnel::test_android_reserve(android, &destination, &gate_file).await?;
                assert!(calls.load(Ordering::SeqCst) >= 2, "issue and CONNECT sockets each require VPN protection");
            }
            Ok::<(),StateError>(())
        }).await?
    }

    #[cfg(windows)]
    #[test]
    fn managed_https_reads_existing_dpapi_identity() -> Result<(), StateError> {
        use ring::{rand::SystemRandom, signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519}};
        let path = std::env::temp_dir().join(format!("garlic-https-dpapi-test-{}.json", uuid::Uuid::new_v4()));
        struct OnlyFixture(std::path::PathBuf);
        impl Drop for OnlyFixture {
            fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
        }
        let _fixture = OnlyFixture(path.clone());
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "fixture key generation")?;
        let expected = Ed25519KeyPair::from_pkcs8(doc.as_ref()).map_err(|_| "fixture key load")?;
        let encoded = crate::settings::windows::encode(&URL_SAFE_NO_PAD.encode(doc.as_ref()))?;
        let file_contents = serde_json::to_vec(&encoded)?;
        std::fs::write(&path, &file_contents)?;
        let actual = load_identity(&path)?;
        let challenge = || ReserveProofChallenge::new([31; 32], 1_700_000_000, "fixture/dpapi");
        let proof = actual.sign_proof(challenge()?)?;
        assert_eq!(proof.installation_key.as_slice(), expected.public_key().as_ref());
        assert!(UnparsedPublicKey::new(&ED25519, proof.installation_key)
            .verify(&challenge()?.transcript(&proof.installation_key), &proof.signature).is_ok());
        assert_eq!(std::fs::read(&path)?, file_contents);
        std::fs::write(&path, br#""not-dpapi""#)?;
        assert!(load_identity(&path).is_err());
        Ok(())
    }

    #[test]
    fn managed_https_public_metadata_disallows_secrets() {
        assert!(serde_json::from_value::<Metadata>(serde_json::json!({
            "audience":"fixture","ca_der":"pin","leaf_der":"pin","password":"secret",
        })).is_err());
    }
}
