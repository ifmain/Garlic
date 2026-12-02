pub mod snapshot;
use age::x25519;
use bech32::{ToBase32, Variant};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde_json::Value;
use uuid::Uuid;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Use the standard Ed25519-to-X25519 conversion. Only verified installation
// keys in the active-device table become age recipients.
pub fn recipient(id: &str) -> Result<x25519::Recipient> {
    let bytes = decode_hex::<32>(id)?;
    let key = VerifyingKey::from_bytes(&bytes)?;
    if key.is_weak() {
        return Err("invalid installation public key".into());
    }
    let encoded = bech32::encode(
        "age",
        key.to_montgomery().to_bytes().to_base32(),
        Variant::Bech32,
    )?;
    encoded.parse().map_err(|_| "invalid age recipient".into())
}

pub fn installation_identity(signing: &SigningKey) -> Result<x25519::Identity> {
    let encoded = bech32::encode(
        "age-secret-key-",
        signing.to_scalar_bytes().to_base32(),
        Variant::Bech32,
    )?;
    encoded
        .parse()
        .map_err(|_| "invalid installation identity".into())
}

pub fn decode_hex<const N: usize>(text: &str) -> Result<[u8; N]> {
    if text.len() != 2 * N || !text.is_ascii() {
        return Err("invalid hex length".into());
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}

pub fn open_device(
    scope: Uuid,
    publisher: &VerifyingKey,
    key: &SigningKey,
    blob: &[u8],
) -> Result<Value> {
    let identity = installation_identity(key)?;
    let plaintext = snapshot::open(scope.as_bytes(), blob, publisher, &identity)?;
    let view: Value = serde_json::from_slice(&plaintext)?;
    let own_id = key
        .verifying_key()
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let group = Uuid::parse_str(view["id"].as_str().ok_or("missing subscription")?)?;
    let devices = view["devices"].as_array().ok_or("missing devices")?;
    if group != scope
        || !devices
            .iter()
            .any(|d| d["id"].as_str() == Some(own_id.as_str()))
    {
        return Err("installation is not active in this subscription".into());
    }
    Ok(view)
}
