use super::*;

const APPROVAL_LIMIT: usize = 24 * 1024;

pub(super) fn read_approval(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take((APPROVAL_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > APPROVAL_LIMIT {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "oversize Android reserve approval"));
    }
    Ok(bytes)
}

pub(super) struct Validated {
    pub(super) ordinary_origin: String,
    pub(super) reserve_origin: String,
    pub(super) expires_at: u64,
    pub(super) addresses: Vec<SocketAddr>,
    pub(super) metadata: super::connector::managed_https::Metadata,
}

pub(super) fn validate(bytes: &[u8], expected_primary: &str) -> Result<Validated, StateError> {
    use super::connector::managed_https::Metadata;
    let ordinary_origin = crate::settings::origin(expected_primary)?;
    if !ordinary_origin.starts_with("https://") {
        return Err("device reserve requires an HTTPS primary".into());
    }
    let doc = release_cache::android_reserve::verify_installed(bytes, &ordinary_origin, time())?;
    let reserve_origin = crate::settings::origin(&doc.reserve_origin)?;
    if reserve_origin != doc.reserve_origin || reserve_origin == ordinary_origin {
        return Err("invalid device reserve origin".into());
    }
    let url = url::Url::parse(&reserve_origin)?;
    if url.scheme() != "https" {
        return Err("device reserve requires HTTPS".into());
    }
    if let Some(literal) = url.host_str().and_then(|s| s.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()) {
        if doc.addresses.as_slice() != [literal] {
            return Err("device reserve address differs from literal origin".into());
        }
    }
    let port = url.port_or_known_default().filter(|&port| port != 0).ok_or("missing device reserve port")?;
    let addresses = doc.addresses.into_iter().map(|ip| SocketAddr::new(ip, port)).collect();
    let metadata = Metadata { audience: doc.audience, ca_der: doc.ca_der, leaf_der: doc.leaf_der };
    Ok(Validated { ordinary_origin, reserve_origin, expires_at: doc.expires_at, addresses, metadata })
}

