use ed25519_dalek::SigningKey;
use jni::{
    JNIEnv, JavaVM,
    objects::{JByteArray, JObject, JValue},
};
use std::sync::Mutex;
use winit::platform::android::activity::AndroidApp;
use zeroize::Zeroizing;

static INITIALIZE: Mutex<()> = Mutex::new(());

pub(super) fn signing_key(app: &AndroidApp) -> Result<SigningKey, &'static str> {
    let seed = derive(app, b"Garlic Android installation Ed25519 seed v1\0")?;
    Ok(SigningKey::from_bytes(
        seed.as_slice()
            .try_into()
            .map_err(|_| "Неверная длина ключа устройства.")?,
    ))
}

pub(super) fn derive(app: &AndroidApp, domain: &[u8]) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    // All QR and snapshot workers in this process share one installation.
    let _guard = INITIALIZE
        .lock()
        .map_err(|_| "Ключ устройства недоступен.")?;
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }
        .map_err(|_| "Android Keystore недоступен.")?;
    let mut env = vm
        .attach_current_thread()
        .map_err(|_| "Android Keystore недоступен.")?;
    let result = env.with_local_frame(32, |env| derive_seed(env, domain));
    if result.is_err() {
        let _ = env.exception_clear();
    }
    Ok(Zeroizing::new(
        result.map_err(|_| "Не удалось открыть ключ устройства.")?,
    ))
}

fn derive_seed(env: &mut JNIEnv, label: &[u8]) -> jni::errors::Result<Vec<u8>> {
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
    env.convert_byte_array(JByteArray::from(bytes))
}
