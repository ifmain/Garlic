use crate::settings::{self, windows, Settings};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use garlic_relay_data::subscription_pairing::{signing_message, BODY, LIFETIME_SECS, PREFIX};
use garlic_state::StateError;
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{json, Value};

pub(crate) fn generate(settings: &Settings) -> Result<Value, StateError> {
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
    body[32..44].copy_from_slice(b"GarlicOS:win");
    body[64..].copy_from_slice(&expires.to_be_bytes());
    let signature = key.sign(&signing_message(&body));
    let bytes = [body.as_slice(), signature.as_ref()].concat();
    let id: String = key.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Ok(json!({"id":id,"code":format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)), "expires_at":expires}))
}
