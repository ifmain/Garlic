use ed25519_dalek::{Signer, SigningKey};
use garlic_internal_network::{AndroidReserveSigner, SignedReserveProof};
use jni::{
    JNIEnv, JavaVM,
    objects::{JByteArray, JObject, JValue},
};
use std::sync::Mutex;
use winit::platform::android::activity::AndroidApp;
use zeroize::Zeroizing;

static INITIALIZE: Mutex<()> = Mutex::new(());
const INSTALLATION_SIGNING_LABEL: &[u8] = b"Garlic Android installation Ed25519 seed v1\0";

pub(super) fn model_name(app: &AndroidApp) -> String {
    fn read(app: &AndroidApp) -> Option<String> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.ok()?;
        let mut env = vm.attach_current_thread().ok()?;
        let result = env.with_local_frame(12, |env| -> jni::errors::Result<String> {
            let device_name = (|| -> jni::errors::Result<Option<String>> {
                let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
                let resolver = env.call_method(&activity, "getContentResolver", "()Landroid/content/ContentResolver;", &[])?.l()?;
                let key = env.new_string("device_name")?;
                let obj = env.call_static_method("android/provider/Settings$Global", "getString",
                    "(Landroid/content/ContentResolver;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&resolver), JValue::Object(&key)])?.l()?;
                if obj.is_null() { return Ok(None); }
                let name: String = env.get_string(&jni::objects::JString::from(obj))?.into();
                let name = name.trim();
                Ok((!name.is_empty() && !name.eq_ignore_ascii_case("unknown")
                    && name.len() <= 128 && !name.chars().any(char::is_control))
                    .then(|| name.to_owned()))
            })();
            match device_name {
                Ok(Some(name)) => return Ok(name),
                Err(_) => env.exception_clear()?,
                Ok(None) => {}
            }
            let field = |env: &mut JNIEnv, id| -> jni::errors::Result<String> {
                let obj = env.get_static_field("android/os/Build", id, "Ljava/lang/String;")?.l()?;
                let text = jni::objects::JString::from(obj);
                Ok(env.get_string(&text)?.into())
            };
            let model = field(env, "MODEL")?;
            let brand = field(env, "MANUFACTURER")?;
            let model = model.trim();
            let brand = brand.trim();
            Ok(if brand.is_empty() || brand.eq_ignore_ascii_case("unknown") || model.to_lowercase().starts_with(&brand.to_lowercase()) {
                model.to_owned()
            } else if model.is_empty() || model.eq_ignore_ascii_case("unknown") { brand.to_owned() }
            else { format!("{brand} {model}") })
        });
        if result.is_err() { let _ = env.exception_clear(); }
        result.ok().filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown") && s.len() <= 128 && !s.chars().any(char::is_control))
    }
    read(app).unwrap_or_else(|| "Android".into())
}

pub(super) fn signing_key(app: &AndroidApp) -> Result<SigningKey, &'static str> {
    signing_key_from_seed(derive(app, INSTALLATION_SIGNING_LABEL)?)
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
