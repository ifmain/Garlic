use ed25519_dalek::{SigningKey, VerifyingKey, pkcs8::DecodePrivateKey};
use garlic_snapshot_wire as export;
use std::{
    error::Error,
    io::{self, Read, Write},
};
use uuid::Uuid;

// The local core supplies the DPAPI-unwrapped key and the downloaded ciphertext
// through an anonymous pipe. Only the authenticated device view is returned.
fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (scope, pin, status) = match args.as_slice() {
        [scope, pin] => (scope, pin, false),
        [scope, pin, kind] if kind == "node-status" => (scope, pin, true),
        _ => return Err("expected scope and publisher".into()),
    };
    let scope = Uuid::parse_str(scope)?;
    let publisher = VerifyingKey::from_bytes(&export::decode_hex(pin)?)?;
    let mut input = io::stdin().lock();
    let mut length = [0; 2];
    input.read_exact(&mut length)?;
    let n = usize::from(u16::from_be_bytes(length));
    if !(32..=512).contains(&n) {
        return Err("invalid installation key length".into());
    }
    let mut der = vec![0; n];
    input.read_exact(&mut der)?;
    let key = SigningKey::from_pkcs8_der(&der)?;
    let mut blob = Vec::new();
    input.take(9 * 1024 * 1024 + 1).read_to_end(&mut blob)?;
    let view = if status {
        export::open_node_status(scope, &publisher, &key, &blob)?
    } else {
        export::open_device(scope, &publisher, &key, &blob)?
    };
    io::stdout().write_all(&serde_json::to_vec(&view)?)?;
    Ok(())
}
