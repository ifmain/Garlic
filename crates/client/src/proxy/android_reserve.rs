//! Explicit Android reserve capability; only the exact approved service IPs can leave the VPN.
use super::{
    connector::{managed_https::{FixedDial, ManagedHttps}, monitor_slot, Stream},
    *,
};

pub const APPROVAL_FILE: &str = "android-https-reserve.approved.json";
const APPROVAL_LIMIT: usize = 24 * 1024;

pub type ProtectSocket = dyn Fn(std::os::fd::RawFd) -> bool + Send + Sync + 'static;

struct InstalledApproval {
    path: std::path::PathBuf,
    bytes: Vec<u8>,
    expires_at: u64,
    checked: std::sync::Mutex<Option<(Instant, bool)>>,
}

fn approval_path(app_files: &std::path::Path) -> Result<std::path::PathBuf, StateError> {
    if !app_files.is_absolute() {
        return Err("expected app-private Android reserve approval directory".into());
    }
    Ok(app_files.join(APPROVAL_FILE))
}

fn read_approval(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take((APPROVAL_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > APPROVAL_LIMIT {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "oversize Android reserve approval"));
    }
    Ok(bytes)
}

impl InstalledApproval {
    fn active(&self) -> bool {
        if time() >= self.expires_at { return false; }
        let mut cache = self.checked.lock().unwrap();
        if let Some((at, ok)) = *cache {
            if at.elapsed() < Duration::from_millis(200) { return ok; }
        }
        let ok = read_approval(&self.path).is_ok_and(|current| current == self.bytes);
        *cache = Some((Instant::now(), ok));
        ok
    }
}

/// A verified, non-persisted candidate for explicit user confirmation.
pub struct AndroidReserveApproval {
    bytes: Vec<u8>,
    ordinary_origin: String,
    reserve_origin: String,
    expires_at: u64,
}

struct Validated {
    ordinary_origin: String,
    reserve_origin: String,
    expires_at: u64,
    addresses: Vec<SocketAddr>,
    metadata: super::connector::managed_https::Metadata,
}

fn validate(bytes: &[u8], expected_primary: &str) -> Result<Validated, StateError> {
    use super::connector::managed_https::Metadata;
    let ordinary_origin = crate::settings::origin(expected_primary)?;
    if !ordinary_origin.starts_with("https://") {
        return Err("Android reserve requires an HTTPS primary".into());
    }
    let doc = release_cache::android_reserve::verify_installed(bytes, &ordinary_origin, time())?;
    let reserve_origin = crate::settings::origin(&doc.reserve_origin)?;
    if reserve_origin != doc.reserve_origin || reserve_origin == ordinary_origin {
        return Err("invalid Android reserve origin".into());
    }
    let url = url::Url::parse(&reserve_origin)?;
    if url.scheme() != "https" {
        return Err("Android reserve requires HTTPS".into());
    }
    if let Some(literal) = url.host_str().and_then(|s| s.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()) {
        if doc.addresses.as_slice() != [literal] {
            return Err("Android reserve address differs from literal origin".into());
        }
    }
    let port = url.port_or_known_default().filter(|&port| port != 0).ok_or("missing Android reserve port")?;
    let addresses = doc.addresses.into_iter().map(|ip| SocketAddr::new(ip, port)).collect();
    let metadata = Metadata { audience: doc.audience, ca_der: doc.ca_der, leaf_der: doc.leaf_der };
    Ok(Validated { ordinary_origin, reserve_origin, expires_at: doc.expires_at, addresses, metadata })
}

impl AndroidReserveApproval {
    pub fn preview(bytes: Vec<u8>, expected_primary: &str) -> Result<Self, StateError> {
        let doc = validate(&bytes, expected_primary)?;
        // Validate the TLS inputs without opening any socket or loading the
        // device signing identity. Only public certificate bytes are retained.
        use base64::engine::general_purpose::STANDARD;
        let leaf = rustls::pki_types::CertificateDer::from(STANDARD.decode(&doc.metadata.leaf_der)?);
        rustls::RootCertStore::empty().add(leaf)?;
        ManagedHttps::with_android_identity(&doc.reserve_origin, doc.metadata,
            crate::proxy::reserve_proof::AndroidReserveSigner::new(|_| Err("approval preview cannot sign".into())))?;
        Ok(Self { bytes, ordinary_origin: doc.ordinary_origin, reserve_origin: doc.reserve_origin, expires_at: doc.expires_at })
    }

    pub fn ordinary_origin(&self) -> &str { &self.ordinary_origin }
    pub fn reserve_origin(&self) -> &str { &self.reserve_origin }
    pub fn expires_at(&self) -> u64 { self.expires_at }

    /// Call only after the app has shown the signed endpoints and obtained
    /// explicit consent. Recheck primacy and expiry at the time of writing.
    pub fn install(self, app_files: &std::path::Path, current_primary: &str) -> Result<(), StateError> {
        validate(&self.bytes, current_primary)?;
        garlic_state::save_bytes(&approval_path(app_files)?, &self.bytes)
    }

    pub fn is_installed(app_files: &std::path::Path) -> bool {
        approval_path(app_files).is_ok_and(|path| path.is_file())
    }

    pub fn withdraw(app_files: &std::path::Path) -> Result<bool, StateError> {
        let path = approval_path(app_files)?;
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// Opaque, verified opt-in. Only a publisher-signed app-private approval can
/// construct it in production; no caller can substitute unsigned pin data.
pub struct AndroidHttpsReserve {
    #[cfg(target_os = "android")]
    ordinary: String,
    https: ManagedHttps,
    approval: Arc<InstalledApproval>,
    dial: FixedDial,
}

impl AndroidHttpsReserve {
    #[cfg(target_os = "android")]
    pub fn from_approved(
        app_files: &std::path::Path,
        ordinary_origin: &str,
        signer: crate::AndroidReserveSigner,
        protect: Arc<ProtectSocket>,
    ) -> Result<Option<Self>, StateError> {
        let path = approval_path(app_files)?;
        let bytes = match read_approval(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let doc = validate(&bytes, ordinary_origin)?;
        let https = ManagedHttps::with_android_identity(&doc.reserve_origin, doc.metadata, signer)?;
        Ok(Some(Self {
            ordinary: doc.ordinary_origin,
            https,
            approval: Arc::new(InstalledApproval { path, bytes, expires_at: doc.expires_at, checked: Default::default() }),
            dial: FixedDial { addresses: doc.addresses, protect: Some(protect) },
        }))
    }

    #[cfg(all(test, unix))]
    pub(super) fn fixture(
        https: ManagedHttps,
        address: SocketAddr,
        path: std::path::PathBuf,
        protect: Arc<ProtectSocket>,
    ) -> Result<Self, StateError> {
        let bytes = read_approval(&path)?;
        Ok(Self {
            https,
            approval: Arc::new(InstalledApproval {
                path, bytes, expires_at: time() + 60, checked: Default::default(),
            }),
            dial: FixedDial { addresses: vec![address], protect: Some(protect) },
        })
    }

    #[cfg(target_os = "android")]
    pub(crate) fn matches_origin(&self, origin: &str) -> bool { self.ordinary == origin }

    pub(crate) async fn confirm(&self) -> Result<(), StateError> {
        if !self.approval.active() { return Err("Android reserve approval inactive".into()); }
        self.https.confirm(&self.dial).await?;
        if !self.approval.active() { return Err("Android reserve approval inactive".into()); }
        Ok(())
    }

    pub(crate) async fn open(&self, dest: &str) -> Result<Stream, StateError> {
        if !valid_connect_authority(dest) || dest.len() > 260 || dest.bytes().any(|b| b <= 32 || b == 127)
            || !self.approval.active()
        {
            return Err("invalid destination or inactive Android reserve approval".into());
        }
        let remote = tokio::time::timeout(Duration::from_secs(7), self.https.connect_fixed(&self.dial, dest)).await??;
        if !self.approval.active() { return Err("Android reserve approval inactive".into()); }
        let approval = self.approval.clone();
        Ok(monitor_slot(move || approval.active(), remote))
    }
}

#[cfg(all(test, unix))]
pub(super) fn exercise_importer(ca: &[u8], leaf: &[u8]) -> Result<(), StateError> {
    use base64::engine::general_purpose::STANDARD;
    use russh::keys::{signature::Signer, ssh_key::{private::Ed25519Keypair, Signature}};
    let path = std::env::temp_dir().join(format!("garlic-android-import-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path)?;
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join(APPROVAL_FILE));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let _fixture = Fixture(path.clone());
    let primary = "https://primary.invalid";
    let reserve = "https://reserve.invalid:8443";
    let signed = |owner: u8, until: u64, origin: &str| -> Result<Vec<u8>, StateError> {
        let doc = serde_json::json!({
            "version": 1, "ordinary_origin": primary, "reserve_origin": origin,
            "audience":"fixture/http", "addresses":["192.0.2.5"], "expires_at":until,
            "ca_der":STANDARD.encode(ca), "leaf_der":STANDARD.encode(leaf),
        });
        let payload = serde_json::to_vec(&doc)?;
        let key = Ed25519Keypair::from_seed(&[owner;32]);
        let sig: Signature = key.try_sign(&[b"Garlic Android HTTPS reserve profile v1\0", payload.as_slice()].concat())
            .map_err(|_| "synthetic publisher signing failed")?;
        Ok(serde_json::to_vec(&serde_json::json!({
            "payload": STANDARD.encode(&payload), "signature": STANDARD.encode(sig.as_bytes()),
        }))?)
    };
    let future = time() + 300;
    let exact = signed(49, future, reserve)?;
    assert!(AndroidReserveApproval::preview(signed(50, future, reserve)?, primary).is_err());
    assert!(AndroidReserveApproval::preview(signed(49, time() - 1, reserve)?, primary).is_err());
    assert!(AndroidReserveApproval::preview(exact.clone(), "https://wrong.invalid").is_err());
    let mut extra: Value = serde_json::from_slice(&exact)?;
    extra["private_key"] = "synthetic unwanted field".into();
    assert!(AndroidReserveApproval::preview(serde_json::to_vec(&extra)?, primary).is_err());
    let staged = AndroidReserveApproval::preview(exact.clone(), &format!("{primary}/"))?;
    assert_eq!((staged.ordinary_origin(), staged.reserve_origin(), staged.expires_at()), (primary, reserve, future));
    assert!(!AndroidReserveApproval::is_installed(&path), "preview must not persist");
    assert!(staged.install(&path, "https://changed.invalid").is_err());
    assert!(!AndroidReserveApproval::is_installed(&path));
    AndroidReserveApproval::preview(exact.clone(), primary)?.install(&path, primary)?;
    assert_eq!(read_approval(&path.join(APPROVAL_FILE))?, exact);
    assert!(AndroidReserveApproval::is_installed(&path));
    let next = signed(49, future, "https://replacement.invalid:9444")?;
    AndroidReserveApproval::preview(next.clone(), primary)?.install(&path, primary)?;
    assert_eq!(read_approval(&path.join(APPROVAL_FILE))?, next, "replacement is byte-exact");
    assert!(AndroidReserveApproval::withdraw(&path)?);
    assert!(!AndroidReserveApproval::is_installed(&path));
    assert!(!AndroidReserveApproval::withdraw(&path)?);
    Ok(())
}
