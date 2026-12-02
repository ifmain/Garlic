use age::{Decryptor, Encryptor, x25519};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::io::{self, Read, Write};

const DOMAIN: &[u8] = b"garlic-subscription-snapshot-v1\0";
const MAX_DATA: usize = 8 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Scope is an opaque subscription ID, or a separately allocated administrator scope.
pub fn seal(
    scope: &[u8; 16],
    data: &[u8],
    publisher: &SigningKey,
    recipients: &[x25519::Recipient],
) -> Result<Vec<u8>> {
    if data.len() > MAX_DATA {
        return Err(io::Error::other("snapshot too large").into());
    }
    let mut message = Vec::with_capacity(DOMAIN.len() + 16 + data.len());
    message.extend_from_slice(DOMAIN);
    message.extend_from_slice(scope);
    message.extend_from_slice(data);
    let signature = publisher.sign(&message);
    let mut ciphertext = Vec::new();
    let encryptor =
        Encryptor::with_recipients(recipients.iter().map(|r| r as &dyn age::Recipient))?;
    let mut stream = encryptor.wrap_output(&mut ciphertext)?;
    stream.write_all(&signature.to_bytes())?;
    stream.write_all(&message)?;
    stream.finish()?;
    Ok(ciphertext)
}

/// Caller supplies the expected scope and publisher from its trusted enrollment.
pub fn open(
    scope: &[u8; 16],
    ciphertext: &[u8],
    publisher: &VerifyingKey,
    identity: &x25519::Identity,
) -> Result<Vec<u8>> {
    if ciphertext.len() > MAX_DATA + 1024 * 1024 {
        return Err(io::Error::other("ciphertext too large").into());
    }
    let mut reader =
        Decryptor::new(ciphertext)?.decrypt(std::iter::once(identity as &dyn age::Identity))?;
    let mut signature = [0; 64];
    reader.read_exact(&mut signature)?;
    let mut message = Vec::new();
    let limit = MAX_DATA + DOMAIN.len() + 16;
    reader.take(limit as u64 + 1).read_to_end(&mut message)?;
    if message.len() > limit {
        return Err(io::Error::other("snapshot too large").into());
    }
    publisher.verify_strict(&message, &Signature::from_bytes(&signature))?;
    let data = message
        .strip_prefix(DOMAIN)
        .and_then(|m| m.strip_prefix(scope.as_slice()))
        .ok_or_else(|| io::Error::other("unexpected snapshot scope"))?;
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_recipients_can_open_only_the_expected_publishers_scope() {
        let admin = x25519::Identity::generate();
        let device = x25519::Identity::generate();
        let publisher = SigningKey::from_bytes(&[1; 32]);
        let scope = [2; 16];
        let file = seal(
            &scope,
            b"fixture",
            &publisher,
            &[admin.to_public(), device.to_public()],
        )
        .unwrap();
        for id in [&admin, &device] {
            assert_eq!(
                open(&scope, &file, &publisher.verifying_key(), id).unwrap(),
                b"fixture"
            );
        }
        assert!(
            open(
                &scope,
                &file,
                &publisher.verifying_key(),
                &x25519::Identity::generate()
            )
            .is_err()
        );
        assert!(open(&[3; 16], &file, &publisher.verifying_key(), &admin).is_err());
        assert!(
            open(
                &scope,
                &file,
                &SigningKey::from_bytes(&[4; 32]).verifying_key(),
                &admin
            )
            .is_err()
        );
        assert!(
            open(
                &scope,
                &file[..file.len() - 1],
                &publisher.verifying_key(),
                &admin
            )
            .is_err()
        );
    }
}
