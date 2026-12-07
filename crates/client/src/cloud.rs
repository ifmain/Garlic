//! Garlic cloud channel: DNS TXT passport -> Yandex Cloud Function -> YDB/Object Storage.
//!
//! Chains mirrored from the server (setup/garlic-auth/index.py):
//!   user key -> user container -> record key -> user line payload (decrypted locally)
//!   admin key -> admin container -> user keys -> user container -> user line
//!
//! The function never sees private keys: it returns ciphertexts and open technical
//! fields only. All private decryption happens here, on the client.

use crate::settings::{time, Settings};
use base64::{
    engine::general_purpose::{URL_SAFE as B64URL_PADDED, URL_SAFE_NO_PAD as B64URL},
    Engine as _,
};
use ed25519_dalek::{Signer, SigningKey};
use garlic_state::StateError;
use serde_json::{json, Value};
use std::{
    env,
    io::Read,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const PASSPORT_TTL: u64 = 600;
pub const MAX_BLOB: usize = 2 * 1024 * 1024;
pub const MAX_BODY: usize = 4 * 1024 * 1024;
pub const SIGN_WINDOW: u64 = 300;

/// DNS TXT passport for a server host: `api=<gateway host>` + `function=<function url>`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Passport {
    pub api: String,
    pub function: String,
}

fn host_of(endpoint: &str) -> Option<String> {
    let url = reqwest::Url::parse(endpoint).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn clean_host(value: &str) -> Option<String> {
    let value = value.trim().trim_matches('"');
    let value = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .unwrap_or(value);
    let value = value.trim_end_matches('/');
    if value.is_empty() || value.contains(char::is_whitespace) {
        None
    } else {
        Some(value.to_owned())
    }
}

fn parse_passport(value: &Value) -> Option<Passport> {
    Some(Passport {
        api: clean_host(value["api"].as_str()?)?,
        function: clean_host(value["function"].as_str()?)?,
    })
}

/// Outcome of probing a host's TXT passport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassportState {
    /// TXT answers carry `api=` + `function=`.
    Found(Passport),
    /// The host answers authoritatively but carries no passport
    /// (NOERROR/NODATA or NXDOMAIN): callers may fall back to the legacy channel.
    Absent,
    /// No transport produced an authoritative answer (network/DNS trouble).
    Failed,
}

fn passport_from_tokens<'a>(tokens: impl Iterator<Item = &'a str>) -> Option<Passport> {
    let mut api = None;
    let mut function = None;
    for token in tokens {
        let token = token.trim_matches('"');
        if let Some(rest) = token.strip_prefix("api=") {
            api = clean_host(rest);
        }
        if let Some(rest) = token.strip_prefix("function=") {
            function = clean_host(rest);
        }
    }
    Some(Passport {
        api: api?,
        function: function?,
    })
}

enum Probe {
    Found(Passport),
    Absent,
    Failed,
}

/// DNS-over-HTTPS TXT probe across public resolvers, 4s each.
fn doh_probe(host: &str) -> Probe {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
    else {
        return Probe::Failed;
    };
    for base in [
        "https://dns.google/resolve",
        "https://cloudflare-dns.com/dns-query",
        "https://dns.quad9.net/dns-query",
        "https://basic.dns.yandex.net/dns-query",
    ] {
        let url = format!("{base}?name={host}&type=TXT");
        let Ok(response) = client
            .get(&url)
            .header("accept", "application/dns-json")
            .send()
        else {
            continue;
        };
        let Ok(value) = response.json::<Value>() else {
            continue;
        };
        // Garbage JSON without a Status field is not an authoritative answer.
        let Some(status) = value["Status"].as_u64() else {
            continue;
        };
        let mut texts = Vec::new();
        if let Some(answer) = value["Answer"].as_array() {
            for row in answer {
                if let Some(data) = row["data"].as_str() {
                    texts.push(data.to_owned());
                }
            }
        }
        if texts.is_empty() {
            // NOERROR/NODATA or NXDOMAIN: authoritative, no passport.
            if status == 0 || status == 3 {
                return Probe::Absent;
            }
            continue;
        }
        if let Some(passport) = passport_from_tokens(
            texts.iter().map(String::as_str).flat_map(|text| text.split_whitespace()),
        ) {
            return Probe::Found(passport);
        }
    }
    Probe::Failed
}

fn dns_txt_query(host: &str) -> Vec<u8> {
    let mut query = Vec::with_capacity(64 + host.len());
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|stamp| (stamp.as_nanos() as u16) ^ 0x5A69)
        .unwrap_or(0x5A69);
    query.extend_from_slice(&id.to_be_bytes());
    query.extend_from_slice(&[0x01, 0x00]);
    for label in host.split('.') {
        let label = &label.as_bytes()[..label.len().min(63)];
        query.push(label.len() as u8);
        query.extend_from_slice(label);
    }
    query.push(0x00);
    query.extend_from_slice(&[0x00, 0x10, 0x00, 0x01]);
    query
}

fn parse_txt_response(data: &[u8]) -> Option<Probe> {
    if data.len() < 12 {
        return None;
    }
    let rcode = data[3] & 0x0F;
    if rcode == 3 {
        return Some(Probe::Absent);
    }
    if rcode != 0 {
        return Some(Probe::Failed);
    }
    let ancount = u16::from_be_bytes([data[6], data[7]]) as usize;
    let mut pos = 12usize;
    loop {
        if pos >= data.len() {
            return None;
        }
        let len = data[pos] as usize;
        if len == 0 {
            pos += 1;
            break;
        }
        if len & 0xC0 != 0 {
            pos += 2;
            break;
        }
        pos += 1 + len;
        if pos > data.len() {
            return None;
        }
    }
    if pos + 4 > data.len() {
        return None;
    }
    pos += 4;
    let mut texts: Vec<String> = Vec::new();
    for _ in 0..ancount {
        loop {
            if pos >= data.len() {
                return None;
            }
            let byte = data[pos];
            if byte & 0xC0 == 0xC0 {
                pos += 2;
                break;
            }
            if byte == 0 {
                pos += 1;
                break;
            }
            pos += 1 + byte as usize;
            if pos > data.len() {
                return None;
            }
        }
        if pos + 10 > data.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let rdlength = u16::from_be_bytes([data[pos + 8], data[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlength > data.len() {
            return None;
        }
        let rdata = &data[pos..pos + rdlength];
        pos += rdlength;
        if rtype != 16 {
            continue;
        }
        let mut chunk = Vec::new();
        let mut off = 0usize;
        while off < rdata.len() {
            let len = rdata[off] as usize;
            off += 1;
            if off + len > rdata.len() {
                break;
            }
            chunk.extend_from_slice(&rdata[off..off + len]);
            off += len;
        }
        if let Ok(text) = String::from_utf8(chunk) {
            texts.push(text);
        }
    }
    if texts.is_empty() {
        return Some(Probe::Absent);
    }
    match passport_from_tokens(
        texts.iter().map(String::as_str).flat_map(|text| text.split_whitespace()),
    ) {
        Some(passport) => Some(Probe::Found(passport)),
        None => Some(Probe::Failed),
    }
}

/// Raw UDP DNS TXT probe (8.8.8.8, 1.1.1.1, 77.88.8.8; 1.5s each) for
/// networks where DNS-over-HTTPS is blocked.
fn udp_txt_probe(host: &str) -> Probe {
    use std::net::UdpSocket;
    let mut absent = false;
    for server in ["8.8.8.8:53", "1.1.1.1:53", "77.88.8.8:53"] {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        let _ = socket.set_read_timeout(Some(Duration::from_millis(1500)));
        let _ = socket.set_write_timeout(Some(Duration::from_millis(1500)));
        if socket.send_to(&dns_txt_query(host), server).is_err() {
            continue;
        }
        let mut buf = [0u8; 2048];
        let Ok((len, _)) = socket.recv_from(&mut buf) else {
            continue;
        };
        match parse_txt_response(&buf[..len]) {
            Some(Probe::Found(passport)) => return Probe::Found(passport),
            Some(Probe::Absent) => absent = true,
            _ => continue,
        }
    }
    if absent {
        Probe::Absent
    } else {
        Probe::Failed
    }
}

/// Look up the cloud passport for the endpoint host.
///
/// Order: GARLIC_PASSPORT_* environment overrides, cached TXT answers (TTL 600),
/// DNS-over-HTTPS (Google, Cloudflare, Quad9, Yandex), then raw UDP DNS
/// TXT. An expired cached answer is still honoured when every probe fails.
pub fn passport_lookup(settings: &Settings, endpoint: &str) -> Option<Passport> {
    match passport_state(settings, endpoint) {
        PassportState::Found(passport) => Some(passport),
        PassportState::Absent | PassportState::Failed => None,
    }
}

/// Probe the passport for `endpoint` and classify the outcome so callers can
/// tell "host has no passport" (authoritative absence) from "couldn't check"
/// (transport failure) instead of collapsing both into `None`.
pub fn passport_state(settings: &Settings, endpoint: &str) -> PassportState {
    if let (Ok(api), Ok(function)) = (
        env::var("GARLIC_PASSPORT_API"),
        env::var("GARLIC_PASSPORT_FUNCTION"),
    ) {
        if let (Some(api), Some(function)) = (clean_host(&api), clean_host(&function)) {
            return PassportState::Found(Passport { api, function });
        }
    }
    let Some(host) = host_of(endpoint) else {
        return PassportState::Failed;
    };
    let cache = format!("cloud-passport-{}.json", host.replace('.', "_"));
    let cached_passport = garlic_state::read::<Value>(&settings.side(&cache))
        .ok()
        .and_then(|cached| {
            let at = cached["at"].as_u64().unwrap_or_default();
            parse_passport(&cached["passport"]).map(|passport| (passport, at))
        });
    if let Some((passport, at)) = &cached_passport {
        if at.saturating_add(PASSPORT_TTL) > time() {
            return PassportState::Found(passport.clone());
        }
    }
    let mut absent = false;
    match doh_probe(&host) {
        Probe::Found(passport) => {
            let _ = settings.cache(&cache, &json!({"passport": passport, "at": time()}));
            return PassportState::Found(passport);
        }
        Probe::Absent => absent = true,
        Probe::Failed => {}
    }
    match udp_txt_probe(&host) {
        Probe::Found(passport) => {
            let _ = settings.cache(&cache, &json!({"passport": passport, "at": time()}));
            return PassportState::Found(passport);
        }
        Probe::Absent => absent = true,
        Probe::Failed => {}
    }
    if absent {
        PassportState::Absent
    } else if let Some((passport, _)) = cached_passport {
        // Stale but valid answer: DNS trouble on this network must not push
        // a cloud login into the legacy channel.
        PassportState::Found(passport)
    } else {
        PassportState::Failed
    }
}

enum CloudError {
    Transport(String),
    Http(u16, String),
}

impl CloudError {
    fn transport_only(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl From<CloudError> for StateError {
    fn from(error: CloudError) -> Self {
        match error {
            CloudError::Transport(reason) => format!("cloud: {reason}").into(),
            CloudError::Http(status, detail) => format!("cloud: HTTP {status}: {detail}").into(),
        }
    }
}

/// Authenticated client of the Garlic cloud function.
pub struct Cloud {
    passport: Passport,
    client: reqwest::blocking::Client,
}

impl Cloud {
    pub fn open(settings: &Settings, endpoint: &str) -> Option<Self> {
        let passport = passport_lookup(settings, endpoint)?;
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .ok()?;
        Some(Self { passport, client })
    }

    pub fn passport(&self) -> &Passport {
        &self.passport
    }

    fn urls(&self, path: &str) -> [String; 2] {
        let function = self
            .passport
            .function
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        [
            format!("https://{}{}", self.passport.api, path),
            format!("https://{function}"),
        ]
    }

    /// POST `{"path": path, ...body}` to the API gateway; on a transport failure
    /// retry once through the direct function URL.
    pub fn call(&self, path: &str, body: &Value) -> Result<Value, StateError> {
        let mut payload = body.as_object().cloned().unwrap_or_default();
        payload.insert("path".to_owned(), json!(path));
        let bytes = serde_json::to_vec(&payload)?;
        if bytes.len() > MAX_BODY {
            return Err("Запрос слишком большой".into());
        }
        let urls = self.urls(path);
        let mut first = self.post(&urls[0], &bytes);
        if let Err(error) = &first {
            if error.transport_only() {
                first = self.post(&urls[1], &bytes);
            }
        }
        match first {
            Ok(value) => Ok(value),
            Err(error) => Err(error.into()),
        }
    }

    fn post(&self, url: &str, body: &[u8]) -> Result<Value, CloudError> {
        let response = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .body(body.to_vec())
            .send()
            .map_err(|error| CloudError::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        response
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| CloudError::Transport(error.to_string()))?;
        if bytes.len() > MAX_BODY {
            return Err(CloudError::Transport(
                "response exceeded size limit".to_owned(),
            ));
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| CloudError::Transport("malformed response".to_owned()))?;
        if !(200..300).contains(&status) {
            let detail = value["error"]
                .as_str()
                .unwrap_or("request declined")
                .chars()
                .take(150)
                .collect::<String>();
            return Err(CloudError::Http(status, detail));
        }
        Ok(value)
    }

    /// Anonymous fetch of a container object (the bucket allows public reads).
    pub fn fetch_blob(&self, url: &str) -> Result<Vec<u8>, StateError> {
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()
            .map_err(|error| format!("cloud storage: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("cloud storage: HTTP {}", response.status().as_u16()).into());
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_BLOB as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cloud storage: {error}"))?;
        if bytes.len() > MAX_BLOB {
            return Err("cloud storage: object exceeded size limit".into());
        }
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// Crypto helpers (mirror setup/garlic-auth/index.py exactly).
// ---------------------------------------------------------------------------

pub fn b64url_encode(bytes: &[u8]) -> String {
    B64URL.encode(bytes)
}

pub fn b64url_decode(value: &str) -> Result<Vec<u8>, StateError> {
    let padded = value.to_owned() + &"=".repeat((4 - value.len() % 4) % 4);
    // The NO_PAD engine rejects padding characters, so decode with the
    // padded URL-safe engine; encoding stays NO_PAD to mirror the server.
    Ok(B64URL_PADDED.decode(padded)?)
}

fn hkdf_extract_expand(salt: &[u8], info: &[u8], ikm: &[u8]) -> Result<[u8; 32], StateError> {
    let mut okm = [0u8; 32];
    let hkdf = hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), ikm);
    hkdf.expand(info, &mut okm).map_err(|_| "HKDF expand failed")?;
    Ok(okm)
}

pub fn user_container_key(user_key: &str, user_id: &str) -> Result<[u8; 32], StateError> {
    hkdf_extract_expand(
        format!("garlic/user/v1/{user_id}").as_bytes(),
        b"container",
        user_key.as_bytes(),
    )
}

pub fn admin_container_key(admin_key: &str) -> Result<[u8; 32], StateError> {
    hkdf_extract_expand(b"garlic/admin/v1", b"admin-container", admin_key.as_bytes())
}

fn random_bytes(len: usize) -> Result<Vec<u8>, StateError> {
    let mut bytes = vec![0u8; len];
    getrandom::fill(&mut bytes).map_err(|_| "random source unavailable")?;
    Ok(bytes)
}

fn aes_cipher(key: &[u8; 32]) -> Result<aes_gcm::Aes256Gcm, StateError> {
    use aes_gcm::aead::KeyInit;
    aes_gcm::Aes256Gcm::new_from_slice(key).map_err(|_| "invalid cipher key".into())
}

fn aes_nonce(bytes: &[u8]) -> Result<aes_gcm::aead::Nonce<aes_gcm::Aes256Gcm>, StateError> {
    if bytes.len() != 12 {
        return Err("invalid nonce length".into());
    }
    Ok(
        <aes_gcm::aead::Nonce<aes_gcm::Aes256Gcm> as TryFrom<&[u8]>>::try_from(bytes)?,
    )
}

/// Open a container blob: b64url(raw bytes) where raw = ASCII `nonce.ct` (AES-GCM, postfix tag).
pub fn open_container(container_key: &[u8; 32], blob_b64: &str) -> Result<Value, StateError> {
    let raw = b64url_decode(blob_b64)?;
    let text = String::from_utf8(raw)?;
    open_container_text(container_key, &text)
}

/// Open a container from its raw ASCII `nonce.ct` text form (bucket object body).
pub fn open_container_text(container_key: &[u8; 32], text: &str) -> Result<Value, StateError> {
    use aes_gcm::aead::Aead;
    let (nonce_b64, ct_b64) = text
        .split_once('.')
        .ok_or("malformed container blob")?;
    let nonce = aes_nonce(&b64url_decode(nonce_b64)?)?;
    let cipher = aes_cipher(container_key)?;
    let plaintext = cipher
        .decrypt(&nonce, b64url_decode(ct_b64)?.as_slice())
        .map_err(|_| "container не расшифровывается".to_owned())?;
    Ok(serde_json::from_slice(&plaintext)?)
}

/// Seal a container plaintext into the b64url(raw `nonce.ct`) blob form.
pub fn seal_container(container_key: &[u8; 32], plaintext: &[u8]) -> Result<String, StateError> {
    use aes_gcm::aead::Aead;
    let nonce_bytes = random_bytes(12)?;
    let cipher = aes_cipher(container_key)?;
    let ciphertext = cipher
        .encrypt(&aes_nonce(&nonce_bytes)?, plaintext)
        .map_err(|_| "container seal failed".to_owned())?;
    let raw = format!("{}.{}", b64url_encode(&nonce_bytes), b64url_encode(&ciphertext));
    Ok(b64url_encode(raw.as_bytes()))
}

/// Open a YDB payload `{ct, nonce}` with a 32-byte record key.
pub fn open_payload(
    record_key: &[u8; 32],
    payload: &Value,
) -> Result<Value, StateError> {
    use aes_gcm::aead::Aead;
    let nonce = payload["nonce"]
        .as_str()
        .ok_or("payload nonce отсутствует")?;
    let ct = payload["ct"].as_str().ok_or("payload ct отсутствует")?;
    let cipher = aes_cipher(record_key)?;
    let plaintext = cipher
        .decrypt(
            &aes_nonce(&b64url_decode(nonce)?)?,
            b64url_decode(ct)?.as_slice(),
        )
        .map_err(|_| "запись пользователя не расшифровывается".to_owned())?;
    Ok(serde_json::from_slice(&plaintext)?)
}

/// Seal a payload into the `{ct, nonce}` form.
pub fn seal_payload(
    record_key: &[u8; 32],
    plaintext: &[u8],
) -> Result<Value, StateError> {
    use aes_gcm::aead::Aead;
    let nonce_bytes = random_bytes(12)?;
    let cipher = aes_cipher(record_key)?;
    let ciphertext = cipher
        .encrypt(&aes_nonce(&nonce_bytes)?, plaintext)
        .map_err(|_| "payload seal failed".to_owned())?;
    Ok(json!({"nonce": b64url_encode(&nonce_bytes), "ct": b64url_encode(&ciphertext)}))
}

pub fn device_canonical(user_id: &str, device_id: &str, ts: u64) -> Vec<u8> {
    serde_json::to_vec(&json!(["garlic/device/v1", user_id, device_id, ts]))
        .unwrap_or_default()
}

pub fn enroll_canonical(user_id: &str, ts: u64) -> Vec<u8> {
    serde_json::to_vec(&json!(["garlic/enroll/v1", user_id, ts])).unwrap_or_default()
}

/// Extract the user UUID from a `gu_<32 hex>_<secret>` key.
pub fn user_id_from_key(key: &str) -> Option<String> {
    let rest = key.strip_prefix("gu_")?;
    let (user, _) = rest.split_once('_')?;
    if user.len() != 32 || !user.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!(
        "{}-{}-{}-{}-{}",
        &user[0..8],
        &user[8..12],
        &user[12..16],
        &user[16..20],
        &user[20..32]
    ))
}

/// Stable per-installation Ed25519 identity used for device signatures.
pub struct DeviceIdentity {
    signing: SigningKey,
    pub device_id: String,
}

impl DeviceIdentity {
    /// Load `cloud-device.json`, creating the seed on first use.
    /// On Windows the seed is sealed with DPAPI like session tokens.
    pub fn load_or_create(settings: &Settings) -> Result<Self, StateError> {
        let path = settings.side("cloud-device.json");
        let stored: Option<Value> = garlic_state::read(&path).ok();
        let seed = match stored.as_ref().and_then(|value| value["seed"].as_str()) {
            Some(sealed) => {
                #[cfg(windows)]
                let seed = crate::settings::windows::decode(sealed)?;
                #[cfg(not(windows))]
                let seed = sealed.to_owned();
                seed
            }
            None => {
                let raw = random_bytes(32)?;
                let encoded = b64url_encode(&raw);
                #[cfg(windows)]
                let sealed = crate::settings::windows::encode(&encoded)?;
                #[cfg(not(windows))]
                let sealed = encoded.clone();
                garlic_state::save(
                    &path,
                    &json!({"device_version": 1, "seed": sealed}),
                )?;
                encoded
            }
        };
        let secret: [u8; 32] = b64url_decode(&seed)?
            .as_slice()
            .try_into()
            .map_err(|_| "cloud device seed повреждён")?;
        let signing = SigningKey::from_bytes(&secret);
        let device_id = b64url_encode(&signing.verifying_key().to_bytes()).to_lowercase();
        Ok(Self { signing, device_id })
    }

    pub fn public_key(&self) -> String {
        b64url_encode(&self.signing.verifying_key().to_bytes())
    }

    pub fn sign(&self, message: &[u8]) -> String {
        b64url_encode(&self.signing.sign(message).to_bytes())
    }

    /// Replace the stored installation seed with a fresh one and return the new
    /// identity. Used when the server rejects the old device (revoked or owned
    /// by another user): the installation re-registers itself as a new device,
    /// the way pre-cloud clients always did.
    pub fn rotate(settings: &Settings) -> Result<Self, StateError> {
        let raw = random_bytes(32)?;
        let encoded = b64url_encode(&raw);
        #[cfg(windows)]
        let sealed = crate::settings::windows::encode(&encoded)?;
        #[cfg(not(windows))]
        let sealed = encoded.clone();
        garlic_state::save(
            &settings.side("cloud-device.json"),
            &json!({"device_version": 1, "seed": sealed}),
        )?;
        let secret: [u8; 32] = raw
            .as_slice()
            .try_into()
            .map_err(|_| "cloud device seed повреждён")?;
        let signing = SigningKey::from_bytes(&secret);
        let device_id = b64url_encode(&signing.verifying_key().to_bytes()).to_lowercase();
        Ok(Self { signing, device_id })
    }
}

// ---------------------------------------------------------------------------
// High-level flows: user login, subscription view.
// ---------------------------------------------------------------------------

pub struct CloudProfile {
    pub session_id: String,
    pub expires_at: u64,
    pub user: Value,
    pub devices: Vec<Value>,
    pub subscription: Option<Value>,
    pub record: Option<Value>,
    pub container_object: Option<String>,
    pub device_id: String,
}

/// Log in with a \`gu_\` key: bootstrap the device, open the user container and
/// decrypt the YDB record locally. The function never sees the private key.
pub fn user_login(
    cloud: &Cloud,
    settings: &Settings,
    key: &str,
) -> Result<CloudProfile, StateError> {
    let user_id = user_id_from_key(key).ok_or("ключ пользователя повреждён")?;
    let mut identity = DeviceIdentity::load_or_create(settings)?;
    let profile = match login_with_identity(cloud, &user_id, key, &identity) {
        Ok(profile) => profile,
        Err(error) if device_must_re_register(&error) => {
            // The stored installation identity was revoked (or bound to another
            // user). Re-register as a new device, like pre-cloud clients did.
            let fresh = DeviceIdentity::rotate(settings)?;
            identity = fresh;
            login_with_identity(cloud, &user_id, key, &identity)?
        }
        Err(error) => return Err(error),
    };
    let session_id = profile["session_id"]
        .as_str()
        .ok_or("cloud: session_id отсутствует")?
        .to_owned();
    let expires_at = profile["expires_at"].as_u64().unwrap_or_default();
    let user = profile["user"].clone();
    let devices = profile["devices"].as_array().cloned().unwrap_or_default();
    let subscription = match profile["subscription"].clone() {
        Value::Null => None,
        value => Some(value),
    };
    let mut record = None;
    let mut container_object = None;
    let container = &profile["container"];
    if let (Some(url), Some(object)) = (container["url"].as_str(), container["object"].as_str()) {
        container_object = Some(object.to_owned());
        let text = String::from_utf8(cloud.fetch_blob(url)?)?;
        let opened = open_container_text(&user_container_key(key, &user_id)?, &text)?;
        let record_key: [u8; 32] = b64url_decode(
            opened["record_key"]
                .as_str()
                .ok_or("cloud: record_key отсутствует")?,
        )?
        .as_slice()
        .try_into()
        .map_err(|_| "cloud: record_key повреждён")?;
        let payload = &profile["payload"];
        if !payload.is_null() {
            record = Some(open_payload(&record_key, payload)?);
        }
    }
    Ok(CloudProfile {
        session_id,
        expires_at,
        user,
        devices,
        subscription,
        record,
        container_object,
        device_id: identity.device_id,
    })
}

fn device_must_re_register(error: &StateError) -> bool {
    let text = error.to_string();
    text.contains("Устройство отозвано") || text.contains("Устройство принадлежит другому пользователю")
}

fn login_with_identity(
    cloud: &Cloud,
    user_id: &str,
    key: &str,
    identity: &DeviceIdentity,
) -> Result<Value, StateError> {
    let ts = time();
    let signature = identity.sign(&device_canonical(user_id, &identity.device_id, ts));
    let body = json!({
        "key": key,
        "device_id": identity.device_id,
        "public_key": identity.public_key(),
        "signature": signature,
        "ts": ts,
    });
    cloud.call("/auth/login", &body)
}

/// Build the shell \`Subscription\` view from a cloud profile.
pub fn subscription_view(profile: &CloudProfile, endpoint: &str) -> Value {
    let record = profile.record.clone().unwrap_or(Value::Null);
    let user = &profile.user;
    let display_name = record["username"]
        .as_str()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            record["aliases"]
                .as_array()
                .and_then(|aliases| aliases.first())
                .and_then(|name| name.as_str())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or("Пользователь")
        .to_owned();
    let device_names = record["device_names"].clone();
    let devices: Vec<Value> = profile
        .devices
        .iter()
        .filter_map(|device| {
            let id = device["device_id"].as_str()?;
            let name = device_names[id]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or("Устройство");
            Some(json!({"id": id, "name": name}))
        })
        .collect();
    let subscription = profile.subscription.clone().unwrap_or(Value::Null);
    let mut view = json!({
        "session_id": profile.session_id,
        "current_device_id": profile.device_id,
        "display_name": display_name,
        "device_session": Value::Null,
        "manage_servers": user["role"].as_str() == Some("admin"),
        "management_origin": endpoint,
        "source": "cloud",
        "devices": devices,
    });
    let target = if subscription.is_null() { user } else { &subscription };
    for field in ["device_limit", "premium_gb", "subscription_id", "expires_at", "member_user_ids"] {
        let value = &target[field];
        if !value.is_null() {
            view[field] = value.clone();
        }
    }
    let unlimited = subscription["unlimited"]
        .as_bool()
        .or_else(|| {
            user["subscription_kind"]
                .as_str()
                .map(|kind| kind == "unlimited")
        })
        .unwrap_or(true);
    view["unlimited"] = json!(unlimited);
    if let Some(expires) = user["subscription_expires_at"]
        .as_u64()
        .or_else(|| subscription["expires_at"].as_u64())
    {
        view["subscription_expires_at"] = json!(expires);
        view["subscription_expires_utc"] = json!(rfc3339_utc(expires));
    }
    for field in [
        "subscription_name",
        "subscription_url",
        "subscription_view",
        "subscription_display",
        "client_usage",
        "note",
    ] {
        let value = &record[field];
        if !value.is_null() {
            view[field] = value.clone();
        }
    }
    view
}

// ---------------------------------------------------------------------------
// Device operations (Ed25519-signed).
// ---------------------------------------------------------------------------

pub fn device_enroll(
    cloud: &Cloud,
    settings: &Settings,
    session_id: &str,
    user_id: &str,
) -> Result<Value, StateError> {
    let identity = DeviceIdentity::load_or_create(settings)?;
    let ts = time();
    cloud.call(
        "/device/enroll",
        &json!({
            "session_id": session_id,
            "public_key": identity.public_key(),
            "ts": ts,
            "signature": identity.sign(&enroll_canonical(user_id, ts)),
        }),
    )
}

pub fn device_add(
    cloud: &Cloud,
    settings: &Settings,
    user_id: &str,
    device_id: &str,
) -> Result<Value, StateError> {
    let identity = DeviceIdentity::load_or_create(settings)?;
    let ts = time();
    cloud.call(
        "/device/add",
        &json!({
            "user_id": user_id,
            "device_id": device_id,
            "ts": ts,
            "signature": identity.sign(&device_canonical(user_id, device_id, ts)),
        }),
    )
}

pub fn device_revoke(
    cloud: &Cloud,
    settings: &Settings,
    user_id: &str,
    device_id: &str,
    public_key: Option<&str>,
) -> Result<Value, StateError> {
    let identity = DeviceIdentity::load_or_create(settings)?;
    let ts = time();
    let mut body = json!({
        "user_id": user_id,
        "device_id": device_id,
        "ts": ts,
    });
    if public_key.is_some() {
        body["signature"] = json!(identity.sign(&device_canonical(user_id, device_id, ts)));
    }
    cloud.call("/device/revoke", &body)
}

pub fn device_list(cloud: &Cloud, session_id: &str) -> Result<Value, StateError> {
    cloud.call("/device/list", &json!({"session_id": session_id}))
}

// ---------------------------------------------------------------------------
// Admin key persistence (DPAPI-sealed on Windows).
// ---------------------------------------------------------------------------

fn admin_key_path(settings: &Settings) -> std::path::PathBuf {
    settings.side("cloud-admin.json")
}

pub fn save_admin_key(settings: &Settings, key: &str) -> Result<(), StateError> {
    #[cfg(windows)]
    let sealed = crate::settings::windows::encode(key)?;
    #[cfg(not(windows))]
    let sealed = key.to_owned();
    garlic_state::save(&admin_key_path(settings), &json!({"sealed": sealed}))
}

pub fn load_admin_key(settings: &Settings) -> Option<String> {
    let stored = garlic_state::read::<Value>(&admin_key_path(settings)).ok()?;
    let sealed = stored["sealed"].as_str()?;
    #[cfg(windows)]
    let key = crate::settings::windows::decode(sealed).ok()?;
    #[cfg(not(windows))]
    let key = sealed.to_owned();
    Some(key)
}

pub fn drop_admin_key(settings: &Settings) {
    let _ = std::fs::remove_file(admin_key_path(settings));
}

// ---------------------------------------------------------------------------
// Admin session: admin container -> user keys -> records.
// ---------------------------------------------------------------------------

pub struct AdminSession {
    cloud: Cloud,
    admin_key: String,
    session_id: String,
    users: Option<std::collections::BTreeMap<String, Value>>,
}

impl AdminSession {
    pub fn open(settings: &Settings, endpoint: &str, admin_key: &str) -> Result<Self, StateError> {
        let cloud = Cloud::open(settings, endpoint).ok_or("cloud passport недоступен")?;
        let login = cloud.call("/admin/login", &json!({"key": admin_key}))?;
        let session_id = login["session_id"]
            .as_str()
            .ok_or("cloud: admin session_id отсутствует")?
            .to_owned();
        Ok(Self {
            cloud,
            admin_key: admin_key.to_owned(),
            session_id,
            users: None,
        })
    }

    pub fn cloud(&self) -> &Cloud {
        &self.cloud
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    fn key_map(&mut self) -> Result<&std::collections::BTreeMap<String, Value>, StateError> {
        if self.users.is_none() {
            let result = self.cloud.call("/admin/container", &json!({"session_id": self.session_id}))?;
            let blob = result["blob"]
                .as_str()
                .ok_or("cloud: admin container blob отсутствует")?;
            let opened = open_container(&admin_container_key(&self.admin_key)?, blob)?;
            let users = opened["users"]
                .as_object()
                .ok_or("cloud: admin container users отсутствуют")?;
            let mut map = std::collections::BTreeMap::new();
            for (uid, entry) in users {
                map.insert(uid.clone(), entry.clone());
            }
            self.users = Some(map);
        }
        Ok(self.users.as_ref().unwrap())
    }

    pub fn record_key(&mut self, user_id: &str) -> Result<Option<[u8; 32]>, StateError> {
        let entry = self.key_map()?.get(user_id).cloned();
        match entry {
            Some(entry) => {
                let Some(value) = entry["record_key"].as_str() else {
                    return Ok(None);
                };
                let bytes = b64url_decode(value)?;
                let key: [u8; 32] = bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| "cloud: record_key повреждён")?;
                Ok(Some(key))
            }
            None => Ok(None),
        }
    }

    pub fn read_record(&mut self, user_id: &str) -> Result<Option<Value>, StateError> {
        let result = self.cloud.call(
            "/admin/users/read",
            &json!({"session_id": self.session_id, "user_id": user_id}),
        )?;
        let Some(payload) = result["payload"].as_object() else {
            return Ok(None);
        };
        let Some(record_key) = self.record_key(user_id)? else {
            return Ok(None);
        };
        Ok(Some(open_payload(&record_key, &Value::Object(payload.clone()))?))
    }

    pub fn read_user(&mut self, user_id: &str) -> Result<Value, StateError> {
        let result = self.cloud.call(
            "/admin/users/read",
            &json!({"session_id": self.session_id, "user_id": user_id}),
        )?;
        let record = match self.record_key(user_id)? {
            Some(record_key) => result["payload"]
                .is_object()
                .then(|| open_payload(&record_key, &result["payload"]).ok())
                .flatten(),
            None => None,
        };
        Ok(json!({
            "user": result["user"].clone(),
            "record": record.unwrap_or(Value::Null),
            "container": result["container"].clone(),
            "keys": result["keys"].clone(),
        }))
    }

    pub fn list_users(&mut self) -> Result<Vec<Value>, StateError> {
        let result = self.cloud.call(
            "/admin/users/list",
            &json!({"session_id": self.session_id}),
        )?;
        Ok(result["users"].as_array().cloned().unwrap_or_default())
    }

    /// Account rows for the users page: open fields merged with decrypted records.
    pub fn accounts(&mut self) -> Result<Vec<Value>, StateError> {
        let mut rows = Vec::new();
        for user in self.list_users()? {
            let user_id = user["user_id"].as_str().unwrap_or_default();
            let record = self.read_record(user_id).unwrap_or(None);
            rows.push(account_row(&user, record.as_ref()));
        }
        Ok(rows)
    }

    pub fn create_user(&mut self, username: &str, role: &str) -> Result<(String, String), StateError> {
        let user_id = uuid::Uuid::new_v4().to_string();
        let gu_key = new_gu_key(&user_id);
        let record_key_bytes = random_bytes(32)?;
        let record_key: [u8; 32] = record_key_bytes
            .as_slice()
            .try_into()
            .map_err(|_| "random source")?;
        let record = json!({
            "username": username,
            "aliases": [],
            "note": "",
            "subscription_name": "",
            "subscription_url": "",
            "subscription_view": "",
            "subscription_display": "",
            "client_usage": null,
            "legacy_online": [],
            "devices_detail": [],
            "active_devices": 0,
            "device_names": {},
            "access_key_expires_utc": null,
            "access_key_verified_utc": null,
        });
        let record_bytes = serde_json::to_vec(&record)?;
        let payload = seal_payload(&record_key, &record_bytes)?;
        let container_key = user_container_key(&gu_key, &user_id)?;
        let container_plaintext = json!({
            "v": 1,
            "uid": user_id,
            "record_key": b64url_encode(&record_key_bytes),
        });
        let container_bytes = serde_json::to_vec(&container_plaintext)?;
        let container_blob = seal_container(&container_key, &container_bytes)?;
        let subscription_id = uuid::Uuid::new_v4().to_string();
        let body = json!({
            "session_id": self.session_id,
            "user": {
                "user": {
                    "user_id": user_id,
                    "role": role,
                    "enabled": true,
                    "status": "active",
                    "subscription_kind": "unlimited",
                    "device_limit": 5,
                },
                "payload": payload,
                "keys": [{"key": gu_key, "kind": "user", "label": "created"}],
                "subscription": {
                    "subscription_id": subscription_id,
                    "device_limit": 5,
                    "premium_gb": 0,
                    "unlimited": true,
                    "member_user_ids": [],
                },
                "container_blob": container_blob,
            },
        });
        self.cloud.call("/admin/users/create", &body)?;
        self.users = None;
        Ok((user_id, gu_key))
    }

    pub fn issue_key(&self, user_id: &str, key: &str, label: &str) -> Result<Value, StateError> {
        self.cloud.call(
            "/admin/users/issue_key",
            &json!({"session_id": self.session_id, "user_id": user_id, "key": key, "label": label}),
        )
    }

    pub fn revoke_key(&self, key: &str) -> Result<Value, StateError> {
        self.cloud.call(
            "/admin/users/revoke_key",
            &json!({"session_id": self.session_id, "key": key}),
        )
    }

    pub fn delete_user(&self, user_id: &str) -> Result<Value, StateError> {
        self.cloud.call(
            "/admin/users/delete",
            &json!({"session_id": self.session_id, "user_id": user_id}),
        )
    }

    pub fn update_user(&self, user_id: &str, patch: &Value) -> Result<Value, StateError> {
        self.cloud.call(
            "/admin/users/update",
            &json!({"session_id": self.session_id, "user_id": user_id, "patch": patch}),
        )
    }

    pub fn revoke_device(&self, device_id: &str) -> Result<Value, StateError> {
        self.cloud.call(
            "/admin/devices/revoke",
            &json!({"session_id": self.session_id, "device_id": device_id}),
        )
    }
}

// ---------------------------------------------------------------------------
// Key / time helpers.
// ---------------------------------------------------------------------------

pub fn new_gu_key(user_id: &str) -> String {
    let hex: String = user_id.chars().filter(|c| *c != '-').collect();
    let secret = random_bytes(24).unwrap_or_else(|_| vec![0u8; 24]);
    format!("gu_{hex}_{}", b64url_encode(&secret))
}

pub fn rfc3339_utc(unix: u64) -> String {
    chrono::DateTime::from_timestamp(unix as i64, 0)
        .map(|at| at.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

/// Parse the old server's subscription expiry vocabulary: "unlimited", unix u64, RFC3339.
pub fn parse_expiry(value: &str) -> Result<Option<u64>, StateError> {
    let value = value.trim();
    if value == "unlimited" || value.is_empty() {
        return Ok(None);
    }
    if let Ok(secs) = value.parse::<u64>() {
        return Ok(Some(secs));
    }
    let parsed = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|_| "некорректный срок подписки")?;
    Ok(Some(parsed.timestamp().max(0) as u64))
}

/// Merge open user fields with a decrypted record into a users-page row.
pub fn account_row(open: &Value, record: Option<&Value>) -> Value {
    let mut row = open.clone();
    if let Some(record) = record {
        for field in [
            "username",
            "subscription_name",
            "subscription_display",
            "subscription_url",
            "subscription_view",
            "client_usage",
            "legacy_online",
            "note",
        ] {
            let value = &record[field];
            if !value.is_null() {
                row[field] = value.clone();
            }
        }
        let device_names = &record["device_names"];
        let devices: Vec<Value> = open["devices"]
            .as_array()
            .map(|devices| {
                devices
                    .iter()
                    .filter_map(|device| {
                        let id = device["device_id"].as_str()?;
                        let name = device_names[id]
                            .as_str()
                            .unwrap_or("Устройство");
                        Some(json!({"id": id, "name": name}))
                    })
                    .collect()
            })
            .unwrap_or_default();
        row["devices"] = json!(devices);
        if open["subscription_kind"].as_str() == Some("expires_at") {
            if let Some(expires) = open["subscription_expires_at"].as_u64() {
                row["subscription_expires_utc"] = json!(rfc3339_utc(expires));
            }
        }
    }
    row
}

// ---------------------------------------------------------------------------
// Mobile (Android) entry points: the shell has no Api struct here, so these
// helpers log in with a \`gu_\` key and build the same \`Subscription\` view the
// shell expects. Every failure is an \`Err\` the shell may fall back from.
// ---------------------------------------------------------------------------

/// Same store \`save_mobile_session\` writes: \`<files>/garlic/client.json\`.
pub fn mobile_settings(files: &std::path::Path) -> Settings {
    Settings { config: files.join("garlic").join("client.json") }
}

pub fn mobile_subscription(
    files: &std::path::Path,
    origin: &str,
    key: &str,
) -> Result<Value, StateError> {
    let settings = mobile_settings(files);
    let cloud = Cloud::open(&settings, origin).ok_or("cloud passport недоступен")?;
    let profile = user_login(&cloud, &settings, key)?;
    Ok(subscription_view(&profile, origin))
}

pub fn mobile_device_revoke(
    files: &std::path::Path,
    origin: &str,
    key: &str,
    device_id: &str,
) -> Result<Value, StateError> {
    let settings = mobile_settings(files);
    let cloud = Cloud::open(&settings, origin).ok_or("cloud passport недоступен")?;
    let profile = user_login(&cloud, &settings, key)?;
    let user_id = profile.user["user_id"]
        .as_str()
        .ok_or("cloud: user_id отсутствует")?;
    device_revoke(&cloud, &settings, user_id, device_id, profile.user["public_key"].as_str())
}

/// Account management over the cloud channel: user login first (the user may
/// only manage their own devices), then admin operations when an admin key is
/// stored. Mirrors \`cloud_server_management\` in api.rs.
pub fn mobile_management(
    files: &std::path::Path,
    origin: &str,
    key: &str,
    action: &crate::maintenance::InfraOperation,
) -> Result<Value, StateError> {
    let settings = mobile_settings(files);
    let cloud = Cloud::open(&settings, origin).ok_or("cloud passport недоступен")?;
    let profile = user_login(&cloud, &settings, key)?;
    let mut view = subscription_view(&profile, origin);
    view["manage_servers"] = json!(profile.user["role"].as_str() == Some("admin"));
    view["management_origin"] = json!(origin);
    let Some(admin_key) = load_admin_key(&settings) else {
        view["inventory"] = json!({"admin_key": false});
        return Ok(view);
    };
    let mut admin = AdminSession::open(&settings, origin, &admin_key)?;
    let inventory = match action {
        crate::maintenance::InfraOperation::AdminKey { key } => {
            admin.cloud().call("/admin/login", &json!({"key": key}))?;
            save_admin_key(&settings, key)?;
            admin = AdminSession::open(&settings, origin, key)?;
            json!({"account_change": {"action": "admin_key", "users": admin.accounts()?}})
        }
        crate::maintenance::InfraOperation::Inspect => json!({"services": []}),
        crate::maintenance::InfraOperation::Accounts => json!({"accounts": admin.accounts()?}),
        crate::maintenance::InfraOperation::AccountCreate { username } => {
            let (user_id, gu_key) = admin.create_user(username, "client")?;
            let row = admin
                .read_user(&user_id)
                .ok()
                .map(|read| account_row(&read["user"], Some(&read["record"])))
                .unwrap_or_else(|| json!({"user_id": user_id, "username": username}));
            json!({"account_change": {
                "action": "create",
                "username": username,
                "user": row,
                "token": gu_key,
            }})
        }
        crate::maintenance::InfraOperation::AccountRemove { username } => {
            let user_id = crate::api::find_user_by_username(&mut admin, username)?
                .ok_or("пользователь не найден")?;
            admin.delete_user(&user_id)?;
            json!({"account_change": {"action": "remove", "username": username}})
        }
        crate::maintenance::InfraOperation::AccountIssueKey { username } => {
            let user_id = crate::api::find_user_by_username(&mut admin, username)?
                .ok_or("пользователь не найден")?;
            let key = new_gu_key(&user_id);
            admin.issue_key(&user_id, &key, "issued")?;
            json!({"account_change": {"action": "issue_key", "username": username, "token": key}})
        }
        crate::maintenance::InfraOperation::AccountEnabled { username, enabled } => {
            let user_id = crate::api::find_user_by_username(&mut admin, username)?
                .ok_or("пользователь не найден")?;
            admin.update_user(&user_id, &json!({"enabled": enabled}))?;
            json!({"account_change": {
                "action": if *enabled { "enable" } else { "disable" },
                "username": username,
            }})
        }
        crate::maintenance::InfraOperation::AccountSubscription { username, subscription } => {
            let user_id = crate::api::find_user_by_username(&mut admin, username)?
                .ok_or("пользователь не найден")?;
            let expires = parse_expiry(subscription)?;
            let patch = match expires {
                Some(unix) => json!({
                    "subscription_kind": "expires_at",
                    "subscription_expires_at": unix,
                }),
                None => json!({"subscription_kind": "unlimited"}),
            };
            admin.update_user(&user_id, &patch)?;
            json!({"account_change": {"action": "subscription", "username": username}})
        }
        crate::maintenance::InfraOperation::SubscriptionExpiry { id, expires } => {
            let user_id = crate::api::find_subscription(&mut admin, id)?
                .ok_or("подписка не найдена")?;
            let unix = parse_expiry(expires)?.ok_or("срок подписки не задан")?;
            admin.update_user(&user_id, &json!({
                "subscription_kind": "expires_at",
                "subscription_expires_at": unix,
            }))?;
            json!({"account_change": {"action": "group_expiry", "username": id}})
        }
        crate::maintenance::InfraOperation::SubscriptionEnabled { id, enabled } => {
            let user_id = crate::api::find_subscription(&mut admin, id)?
                .ok_or("подписка не найдена")?;
            admin.update_user(&user_id, &json!({"enabled": enabled}))?;
            json!({"account_change": {
                "action": if *enabled { "group_enable" } else { "group_disable" },
                "username": id,
            }})
        }
        crate::maintenance::InfraOperation::SubscriptionPremium { id, quota_gb } => {
            let user_id = crate::api::find_subscription(&mut admin, id)?
                .ok_or("подписка не найдена")?;
            admin.update_user(&user_id, &json!({"premium_gb": quota_gb}))?;
            json!({"account_change": {"action": "premium", "username": id}})
        }
        crate::maintenance::InfraOperation::SubscriptionKey { id } => {
            let user_id = crate::api::find_subscription(&mut admin, id)?
                .ok_or("подписка не найдена")?;
            let key = new_gu_key(&user_id);
            admin.issue_key(&user_id, &key, "group")?;
            json!({"account_change": {"action": "group_key", "username": id, "token": key}})
        }
        other => {
            let _ = other;
            return Err("cloud: infra-операция недоступна в облачном контуре".into());
        }
    };
    let mut inventory = inventory;
    if let Some(object) = inventory.as_object_mut() {
        object.insert("admin_key".to_owned(), json!(true));
    }
    view["inventory"] = inventory;
    Ok(view)
}
