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

/// Open the fleet-wide status object using the enrolled installation identity.
pub fn open_node_status(
    scope: Uuid,
    publisher: &VerifyingKey,
    key: &SigningKey,
    blob: &[u8],
) -> Result<Value> {
    let identity = installation_identity(key)?;
    let plaintext = snapshot::open(scope.as_bytes(), blob, publisher, &identity)?;
    let view: Value = serde_json::from_slice(&plaintext)?;
    let nodes = view["maintenance_nodes"]
        .as_array()
        .ok_or("missing node list")?;
    if view["kind"] != "node-status"
        || view["issued_at"].as_u64().is_none()
        || !nodes
            .iter()
            .all(|node| matches!(node.as_str(), Some("t1" | "t2" | "s1" | "s2" | "s3")))
    {
        return Err("invalid fleet status snapshot".into());
    }
    Ok(view)
}

#[cfg(test)]
mod status_tests {
    use super::*;
    #[test]
    fn encrypted_status_and_subscription_cannot_be_substituted() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let signer = SigningKey::from_bytes(&[2; 32]);
        let id = key
            .verifying_key()
            .to_bytes()
            .map(|b| format!("{b:02x}"))
            .concat();
        let recipient = recipient(&id).unwrap();
        let scope = Uuid::from_bytes([7; 16]);
        let seal = |view: Value| {
            snapshot::seal(
                scope.as_bytes(),
                &serde_json::to_vec(&view).unwrap(),
                &signer,
                std::slice::from_ref(&recipient),
            )
            .unwrap()
        };
        let status = seal(
            serde_json::json!({"kind":"node-status","issued_at":1,"maintenance_nodes":["s2"]}),
        );
        let read = |blob: &[u8]| open_node_status(scope, &signer.verifying_key(), &key, blob);
        assert_eq!(read(&status).unwrap()["maintenance_nodes"][0], "s2");
        assert!(open_device(scope, &signer.verifying_key(), &key, &status).is_err());
        assert!(
            read(&seal(
                serde_json::json!({"id": scope.to_string(),"devices":[{"id":id}]})
            ))
            .is_err()
        );
        assert!(
            open_node_status(
                scope,
                &signer.verifying_key(),
                &SigningKey::from_bytes(&[3; 32]),
                &status
            )
            .is_err()
        );
    }
}
