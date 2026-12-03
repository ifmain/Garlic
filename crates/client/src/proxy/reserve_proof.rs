//! The HTTPS reserve signer capability is not a general signing oracle.
use garlic_state::StateError;

const DOMAIN: &[u8] = b"Garlic personal HTTPS reserve v1\0";

pub(super) fn valid_audience(audience: &str) -> bool {
    (1..=96).contains(&audience.len()) && audience.bytes().all(|b|
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'-' | b'_' | b'.'))
}

/// A bounded canonical challenge supplied only by the pinned HTTPS issuer client.
/// The app can neither construct a challenge with another protocol domain nor
/// provide arbitrary signing bytes in place of the challenge.
pub struct ReserveProofChallenge<'a> {
    nonce: [u8; 32],
    expires_at: i64,
    audience: &'a str,
}

impl<'a> ReserveProofChallenge<'a> {
    pub(super) fn new(nonce: [u8; 32], expires_at: i64, audience: &'a str) -> Result<Self, StateError> {
        if !valid_audience(audience) || expires_at <= 0 {
            return Err("invalid HTTPS reserve proof challenge".into());
        }
        Ok(Self { nonce, expires_at, audience })
    }

    pub fn transcript(&self, installation_key: &[u8; 32]) -> Vec<u8> {
        [DOMAIN, installation_key, &self.nonce, &self.expires_at.to_be_bytes(), self.audience.as_bytes()].concat()
    }
}

/// The only identity material crossing the app-to-core signing boundary.
pub struct SignedReserveProof {
    pub installation_key: [u8; 32],
    pub signature: [u8; 64],
}

pub(super) trait DeviceIdentity: Send + Sync {
    fn sign_proof(&self, proof: ReserveProofChallenge<'_>) -> Result<SignedReserveProof, StateError>;
}

#[cfg(any(target_os = "android", test))]
type Callback = dyn for<'a> Fn(ReserveProofChallenge<'a>) -> Result<SignedReserveProof, StateError> + Send + Sync;

/// Process-local Android app capability. It owns no key bytes and is never
/// exposed through JNI, serialization, a persisted file, or to a guest.
#[cfg(any(target_os = "android", test))]
pub struct AndroidReserveSigner(Box<Callback>);

#[cfg(any(target_os = "android", test))]
impl AndroidReserveSigner {
    pub fn new(callback: impl for<'a> Fn(ReserveProofChallenge<'a>) -> Result<SignedReserveProof, StateError> + Send + Sync + 'static) -> Self {
        Self(Box::new(callback))
    }
}

#[cfg(any(target_os = "android", test))]
impl DeviceIdentity for AndroidReserveSigner {
    fn sign_proof(&self, proof: ReserveProofChallenge<'_>) -> Result<SignedReserveProof, StateError> {
        self.0(proof)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_reserve_challenge_has_fixed_domain_and_bounds() -> Result<(), StateError> {
        let public = [4; 32];
        let nonce = [13; 32];
        let expires = 1_700_000_000i64;
        let signed = ReserveProofChallenge::new(nonce, expires, "fixture/test")?.transcript(&public);
        assert_eq!(signed, [DOMAIN, &public[..], &nonce[..], &expires.to_be_bytes()[..], b"fixture/test"].concat());
        assert!(ReserveProofChallenge::new(nonce, expires, "bad\ninput").is_err());
        assert!(ReserveProofChallenge::new(nonce, expires, &"a".repeat(97)).is_err());
        assert!(ReserveProofChallenge::new(nonce, 0, "fixture/test").is_err());
        Ok(())
    }
}
