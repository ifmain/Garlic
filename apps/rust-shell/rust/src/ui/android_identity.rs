use ed25519_dalek::{Signer, SigningKey};
use garlic_internal_network::{AndroidReserveSigner, InstallationSigner, SignedReserveProof};
use jni::{
    JNIEnv, JavaVM,
    objects::{JByteArray, JObject, JValue},
};
use std::sync::Mutex;
use winit::platform::android::activity::AndroidApp;
use zeroize::Zeroizing;

static INITIALIZE: Mutex<()> = Mutex::new(());
const INSTALLATION_SIGNING_LABEL: &[u8] = b"Garlic Android installation Ed25519 seed v1\0";

fn system_property(name: &std::ffi::CStr) -> Option<String> {
    unsafe extern "C" {
        fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> std::ffi::c_int;
    }
    let mut buffer = [0u8; 92]; // Android NDK PROP_VALUE_MAX.
    let len = unsafe { __system_property_get(name.as_ptr(), buffer.as_mut_ptr().cast()) };
    let value = std::str::from_utf8(buffer.get(..usize::try_from(len).ok()?)?).ok()?.trim();
    readable_model(value).then(|| value.to_owned())
}

fn readable_model(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.eq_ignore_ascii_case("unknown")
        || name.chars().any(char::is_control) {
        return false;
    }
    let token = name.split_whitespace().next_back().unwrap_or_default();
    let digits = token.bytes().filter(u8::is_ascii_digit).count();
    let letters = token.bytes().filter(u8::is_ascii_alphabetic).count();
    !(token.len() >= 5 && digits >= 2 && letters > 0
        && token.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && (digits >= 3 || token.starts_with("SM-") || token.starts_with("XT")))
}

pub(super) fn model_name(app: &AndroidApp) -> String {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.ok();
    model_name_with_vm(vm.as_ref())
}

fn model_name_with_vm(vm: Option<&JavaVM>) -> String {
    let marketing = [
        c"ro.product.marketname",
        c"ro.product.vendor.marketname",
        c"ro.config.marketing_name",
        c"ro.product.odm.marketname",
    ].into_iter().find_map(system_property);
    if let Some(name) = marketing {
        return name;
    }
    let build = (|| {
        let mut env = vm?.attach_current_thread().ok()?;
        let result = env.with_local_frame(4, |env| -> jni::errors::Result<(String, String)> {
            let field = |env: &mut JNIEnv, id| -> jni::errors::Result<String> {
                let obj = env.get_static_field("android/os/Build", id, "Ljava/lang/String;")?.l()?;
                let text = jni::objects::JString::from(obj);
                Ok(env.get_string(&text)?.into())
            };
            Ok((field(env, "MANUFACTURER")?, field(env, "MODEL")?))
        });
        if result.is_err() { let _ = env.exception_clear(); }
        result.ok()
    })();
    let Some((brand, model)) = build else { return "Android".into() };
    let brand = brand.trim();
    let model = model.trim();
    if readable_model(model) {
        if !readable_model(brand) || model.to_lowercase().starts_with(&brand.to_lowercase()) {
            return model.into();
        }
        return format!("{brand} {model}");
    }
    if readable_model(brand) { brand.into() } else { "Android".into() }
}

pub(super) fn signing_key(app: &AndroidApp) -> Result<SigningKey, &'static str> {
    signing_key_from_seed(derive(app, INSTALLATION_SIGNING_LABEL)?)
}

pub(super) fn app_proof(app: &AndroidApp, prefix: &str, domain: &[u8]) -> Result<(String, u64), &'static str> {
    signed_device(&signing_key(app)?, &model_name(app), prefix, domain)
}

pub(super) fn signed_device(key: &SigningKey, name: &str, prefix: &str, domain: &[u8]) -> Result<(String, u64), &'static str> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use sha2::{Digest, Sha256};
    let expires_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "Проверьте время на устройстве.")?.as_secs() + 90;
    let mut body = [0; 72];
    body[..32].copy_from_slice(key.verifying_key().as_bytes());
    getrandom::fill(&mut body[32..64]).map_err(|_| "Не удалось создать код.")?;
    let digest = Sha256::new().chain_update(b"Garlic device name v1\0").chain_update(&body[..48])
        .chain_update(name.as_bytes()).finalize();
    body[48..64].copy_from_slice(&digest[..16]);
    body[64..].copy_from_slice(&expires_at.to_be_bytes());
    let signature = key.sign(&[domain, &body].concat());
    let encoded = URL_SAFE_NO_PAD.encode([body.as_slice(), &signature.to_bytes()].concat());
    Ok((format!("{prefix}{encoded}"), expires_at))
}

pub(crate) fn lease_signer(vm: JavaVM) -> InstallationSigner {
    std::sync::Arc::new(move || {
        let key = signing_key_from_seed(derive_with_vm(&vm, INSTALLATION_SIGNING_LABEL, true)?)?;
        let name = model_name_with_vm(Some(&vm));
        let (proof, _) = signed_device(&key, &name, "garlic:lease:v1:", b"Garlic subscription lease v1\0")?;
        Ok(format!("{proof}~{name}"))
    })
}

fn signing_key_from_seed(seed: Zeroizing<Vec<u8>>) -> Result<SigningKey, &'static str> {
    Ok(SigningKey::from_bytes(
        seed.as_slice()
            .try_into()
            .map_err(|_| "Неверная длина ключа устройства.")?,
    ))
}

/// App-side capability for a selected, approved managed HTTPS slot. It
/// uses the existing pairing alias only and never creates a new identity.
/// The core receives neither an export of the AndroidKeyStore key nor a
/// transient derived seed or Ed25519 private key.
pub(crate) fn reserve_signer(vm: JavaVM) -> AndroidReserveSigner {
    AndroidReserveSigner::new(move |challenge| {
        let key = signing_key_from_seed(derive_with_vm(&vm, INSTALLATION_SIGNING_LABEL, false)?)?;
        let installation_key = key.verifying_key().to_bytes();
        let signature = key.try_sign(&challenge.transcript(&installation_key))
            .map_err(|_| "Android HTTPS reserve signing failed")?.to_bytes();
        Ok(SignedReserveProof { installation_key, signature })
    })
}

pub(super) fn derive(app: &AndroidApp, domain: &[u8]) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }
        .map_err(|_| "Android Keystore недоступен.")?;
    derive_with_vm(&vm, domain, true)
}

fn derive_with_vm(vm: &JavaVM, domain: &[u8], create: bool) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    // QR, snapshot and reserve workers in this app share one installation.
    let _guard = INITIALIZE
        .lock()
        .map_err(|_| "Ключ устройства недоступен.")?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|_| "Android Keystore недоступен.")?;
    let result = env.with_local_frame(32, |env| derive_seed(env, domain, create));
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.map_err(|_| "Не удалось открыть ключ устройства.")
}

fn derive_seed(env: &mut JNIEnv, label: &[u8], create: bool) -> jni::errors::Result<Zeroizing<Vec<u8>>> {
    let provider = env.new_string("AndroidKeyStore")?;
    let alias = env.new_string("garlic-installation-v1")?;
    let algorithm = env.new_string("HmacSHA256")?;
    let store = env
        .call_static_method(
            "java/security/KeyStore",
            "getInstance",
            "(Ljava/lang/String;)Ljava/security/KeyStore;",
            &[JValue::Object(&provider)],
        )?
        .l()?;
    env.call_method(
        &store,
        "load",
        "(Ljava/security/KeyStore$LoadStoreParameter;)V",
        &[JValue::Object(&JObject::null())],
    )?;
    if !env
        .call_method(
            &store,
            "containsAlias",
            "(Ljava/lang/String;)Z",
            &[JValue::Object(&alias)],
        )?
        .z()?
    {
        if !create {
            return Err(jni::errors::Error::NullPtr("existing Android installation key"));
        }
        let generator = env
            .call_static_method(
                "javax/crypto/KeyGenerator",
                "getInstance",
                "(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
                &[JValue::Object(&algorithm), JValue::Object(&provider)],
            )?
            .l()?;
        let purpose = env
            .get_static_field(
                "android/security/keystore/KeyProperties",
                "PURPOSE_SIGN",
                "I",
            )?
            .i()?;
        let builder = env.new_object(
            "android/security/keystore/KeyGenParameterSpec$Builder",
            "(Ljava/lang/String;I)V",
            &[JValue::Object(&alias), JValue::Int(purpose)],
        )?;
        let spec = env
            .call_method(
                builder,
                "build",
                "()Landroid/security/keystore/KeyGenParameterSpec;",
                &[],
            )?
            .l()?;
        env.call_method(
            &generator,
            "init",
            "(Ljava/security/spec/AlgorithmParameterSpec;)V",
            &[JValue::Object(&spec)],
        )?;
        env.call_method(&generator, "generateKey", "()Ljavax/crypto/SecretKey;", &[])?;
    }
    let key = env
        .call_method(
            &store,
            "getKey",
            "(Ljava/lang/String;[C)Ljava/security/Key;",
            &[JValue::Object(&alias), JValue::Object(&JObject::null())],
        )?
        .l()?;
    let mac = env
        .call_static_method(
            "javax/crypto/Mac",
            "getInstance",
            "(Ljava/lang/String;)Ljavax/crypto/Mac;",
            &[JValue::Object(&algorithm)],
        )?
        .l()?;
    env.call_method(
        &mac,
        "init",
        "(Ljava/security/Key;)V",
        &[JValue::Object(&key)],
    )?;
    let domain = env.byte_array_from_slice(label)?;
    let bytes = env
        .call_method(&mac, "doFinal", "([B)[B", &[JValue::Object(&domain)])?
        .l()?;
    let bytes = JByteArray::from(bytes);
    let result = env.convert_byte_array(&bytes).map(Zeroizing::new);
    // The original Keystore HMAC key never leaves it. Wipe the derived
    // bytes in the Java array explicitly and zeroize the transient Rust copy.
    env.call_static_method(
        "java/util/Arrays", "fill", "([BB)V",
        &[JValue::Object(&bytes), JValue::Byte(0)],
    )?;
    result
}
