//! Device enrollment QR wire format. The nonce is freshly generated for each
//! display; only the installation key persists between pairing attempts.
pub const PREFIX: &str = "garlic:pair:v1:";
pub const DOMAIN: &[u8] = b"Garlic subscription pairing v1\0";
pub const BODY: usize = 72;
pub const LIFETIME_SECS: i64 = 120;

pub fn signing_message(body: &[u8; BODY]) -> Vec<u8> {
    [DOMAIN, body.as_slice()].concat()
}
