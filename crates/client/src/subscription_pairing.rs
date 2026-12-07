use crate::settings::{self, windows, Settings};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use garlic_relay_data::subscription_pairing::{BODY, DOMAIN, LIFETIME_SECS, PREFIX};
use garlic_state::StateError;
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{json, Value};

pub(crate) fn generate(settings: &Settings) -> Result<Value, StateError> {
    signed_device(settings, PREFIX, DOMAIN)
}

pub(crate) fn lease_proof(settings: &Settings) -> Result<String, StateError> {
    let proof = signed_device(settings, "garlic:lease:v1:", b"Garlic subscription lease v1\0")?;
    Ok(format!("{}~{}", proof["code"].as_str().ok_or("missing device proof")?,
               proof["name"].as_str().ok_or("missing device name")?))
}

pub(crate) fn rotate_installation_key(settings: &Settings) -> Result<(), StateError> {
    let rng = SystemRandom::new();
    let key = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| "key generation failed")?;
    let protected = windows::encode(&URL_SAFE_NO_PAD.encode(key.as_ref()))?;
    garlic_state::save(&settings.side("installation-key.json"), &protected)?;
    Ok(())
}

fn signed_device(settings: &Settings, prefix: &str, domain: &[u8]) -> Result<Value, StateError> {
    let rng = SystemRandom::new();
    let protected = garlic_state::edit_or_create(
        &settings.side("installation-key.json"),
        || {
            let key = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| "key generation failed")?;
            windows::encode(&URL_SAFE_NO_PAD.encode(key.as_ref()))
        },
        |saved: &mut String| Ok(saved.clone()),
    )?;
    if !protected.starts_with("dpapi:") {
        return Err("unprotected installation key".into());
    }
    let private = URL_SAFE_NO_PAD.decode(windows::decode(&protected)?)?;
    let key = Ed25519KeyPair::from_pkcs8(&private).map_err(|_| "invalid installation key")?;
    let mut body = [0; BODY];
    body[..32].copy_from_slice(key.public_key().as_ref());
    rng.fill(&mut body[32..64])
        .map_err(|_| "secure random source unavailable")?;
    let expires = i64::try_from(settings::time())? + LIFETIME_SECS - 30;
    // Signed platform marker followed by 160 random nonce bits.
    let name = std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)).unwrap_or_else(|| "Windows".into());
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    digest.update(b"Garlic device name v1\0");
    digest.update(&body[..48]);
    digest.update(name.as_bytes());
    body[48..64].copy_from_slice(&digest.finish().as_ref()[..16]);
    body[64..].copy_from_slice(&expires.to_be_bytes());
    let signature = key.sign(&[domain, body.as_slice()].concat());
    let bytes = [body.as_slice(), signature.as_ref()].concat();
    let id: String = key.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Ok(json!({"name":name,"id":id,"code":format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes)), "expires_at":expires}))
}
