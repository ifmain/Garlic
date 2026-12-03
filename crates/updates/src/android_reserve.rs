//! Distributor-approved, declarative Android HTTPS reserve handoff.
use super::publisher_key;
#[cfg(test)]
use super::Envelope;
use base64::{engine::general_purpose::STANDARD, Engine};
use garlic_state::StateError;
use ring::signature;
use serde::Deserialize;
use std::net::IpAddr;

const DOMAIN: &[u8] = b"Garlic Android HTTPS reserve profile v1\0";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedApproval {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidReserveProfile {
    version: u8,
    ordinary_origin: String,
    pub reserve_origin: String,
    pub audience: String,
    pub ca_der: String,
    pub leaf_der: String,
    pub addresses: Vec<IpAddr>,
    pub expires_at: u64,
}

fn usable(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip != ip.to_canonical() {
        return false;
    }
    match ip {
        IpAddr::V4(ip) => !ip.is_private() && !ip.is_link_local() && !ip.is_broadcast(),
        IpAddr::V6(ip) => !ip.is_unique_local() && !ip.is_unicast_link_local(),
    }
}

fn verify(bytes: &[u8], publisher: &[u8], ordinary: &str, now: u64) -> Result<AndroidReserveProfile, StateError> {
    if bytes.len() > 24 * 1024 {
        return Err("Android reserve approval exceeds size limit".into());
    }
    let env: SignedApproval = serde_json::from_slice(bytes)?;
    if env.payload.len() > 22_000 || env.signature.len() != 88 {
        return Err("invalid Android reserve approval envelope".into());
    }
    let raw = STANDARD.decode(env.payload)?;
    let sig = STANDARD.decode(env.signature)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, publisher)
        .verify(&[DOMAIN, raw.as_slice()].concat(), &sig)
        .map_err(|_| "invalid Android reserve publisher signature")?;
    let doc: AndroidReserveProfile = serde_json::from_slice(&raw)?;
    let unique = doc.addresses.iter().copied().collect::<std::collections::BTreeSet<_>>();
    if doc.version != 1 || doc.ordinary_origin != ordinary || doc.reserve_origin == ordinary
        || doc.expires_at <= now || doc.expires_at > now.saturating_add(7 * 24 * 3600)
        || !(1..=4).contains(&doc.addresses.len()) || unique.len() != doc.addresses.len()
        || !doc.addresses.iter().copied().all(usable)
    {
        return Err("Android reserve approval scope or lifetime invalid".into());
    }
    Ok(doc)
}

/// Local publisher overrides and profile-contained keys are never accepted.
pub fn verify_installed(bytes: &[u8], ordinary: &str, now: u64) -> Result<AndroidReserveProfile, StateError> {
    let pinned = match option_env!("GARLIC_RESERVE_PUBLISHER_KEY_B64") {
        Some(key) => STANDARD.decode(key)?.try_into().map_err(|_| "invalid reserve publisher key length")?,
        None => publisher_key().ok_or("no Android reserve publisher key configured")?,
    };
    verify(bytes, &pinned, ordinary, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{rand::SystemRandom, signature::{Ed25519KeyPair, KeyPair}};

    #[test]
    fn android_approval_binds_exact_route_and_rejects_untrusted_or_unsigned_input() {
        let seed = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let signer = Ed25519KeyPair::from_pkcs8(seed.as_ref()).unwrap();
        let ordinary = "https://ordinary.invalid";
        let mk = |host: &str, addr: &str, expires: u64| {
            let raw = serde_json::to_vec(&serde_json::json!({
                "version": 1, "ordinary_origin": ordinary, "reserve_origin": host,
                "audience": "fixture/http", "ca_der": "fixture", "leaf_der": "fixture",
                "addresses": [addr], "expires_at": expires,
            })).unwrap();
            serde_json::to_vec(&Envelope {
                payload: STANDARD.encode(&raw),
                signature: STANDARD.encode(signer.sign(&[DOMAIN, &raw].concat()).as_ref()),
            }).unwrap()
        };
        let public = signer.public_key().as_ref();
        let good = mk("https://reserve.invalid", "192.0.2.1", 1200);
        assert!(verify(&good, public, ordinary, 1100).is_ok());
        assert!(verify(&good, &[0; 32], ordinary, 1100).is_err());
        assert!(verify(&good, public, "https://different.invalid", 1100).is_err());
        assert!(verify(&good, public, ordinary, 1200).is_err());
        assert!(verify(&mk(ordinary, "192.0.2.1", 1200), public, ordinary, 1100).is_err());
        assert!(verify(&mk("https://reserve.invalid", "127.0.0.1", 1200), public, ordinary, 1100).is_err());
        assert!(verify(b"{}", public, ordinary, 1100).is_err());
        let mut extraneous: serde_json::Value = serde_json::from_slice(&good).unwrap();
        extraneous["private_key"] = "not part of the public envelope".into();
        assert!(verify(&serde_json::to_vec(&extraneous).unwrap(), public, ordinary, 1100).is_err());
        let mut changed: Envelope = serde_json::from_slice(&good).unwrap();
        let raw = String::from_utf8(STANDARD.decode(&changed.payload).unwrap()).unwrap();
        changed.payload = STANDARD.encode(raw.replace("fixture/http", "changed/http"));
        assert!(verify(&serde_json::to_vec(&changed).unwrap(), public, ordinary, 1100).is_err());
    }
}
