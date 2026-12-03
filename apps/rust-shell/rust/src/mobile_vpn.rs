use jni::{
    JNIEnv,
    objects::{JClass, JObject, JString, JValue},
    sys::{jboolean, jint},
};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
static STOP: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_halt(_: JNIEnv, _: JClass) {
    STOP.store(true, Ordering::Release);
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_reset(_: JNIEnv, _: JClass) {
    STOP.store(false, Ordering::Release);
    READY.store(false, Ordering::Release);
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_ready(_: JNIEnv, _: JClass) -> jboolean {
    READY.load(Ordering::Acquire) as jboolean
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_runTunnel(
    mut env: JNIEnv,
    service: JObject,
    fd: jint,
    origin: JString,
    key: JString,
    id: JString,
    dir: JString,
) -> jboolean {
    let run = || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let origin: String = env.get_string(&origin)?.into();
        let key: String = env.get_string(&key)?.into();
        let id: String = env.get_string(&id)?.into();
        let directory: String = env.get_string(&dir)?.into();
        let ca = match std::fs::read(std::path::Path::new(&directory).join("registry-ca.pem")) {
            Ok(pem) => pem,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                include_bytes!("../assets/garlic-ca.pem").to_vec()
            }
            Err(e) => return Err(e.into()),
        };
        let files = std::path::Path::new(&directory);
        let reserve = if files.join(garlic_internal_network::ANDROID_RESERVE_APPROVAL_FILE).is_file() {
            let protect_vm = env.get_java_vm()?;
            let service = env.new_global_ref(service)?;
            let protect: Arc<garlic_internal_network::ProtectSocket> = Arc::new(move |fd| {
                let Ok(mut env) = protect_vm.attach_current_thread() else { return false; };
                let ok = env.with_local_frame(16, |env| {
                    env.call_method(service.as_obj(), "protect", "(I)Z", &[JValue::Int(fd)])?.z()
                });
                if ok.is_err() { let _ = env.exception_clear(); }
                ok.unwrap_or(false)
            });
            let signer = crate::ui::android_identity::reserve_signer(env.get_java_vm()?);
            // Invalid, missing, expired or revoked opt-in leaves ordinary
            // networking alone. Never reread trust parameters from the guest.
            garlic_internal_network::AndroidHttpsReserve::from_approved(files, &origin, signer, protect)
                .unwrap_or(None)
        } else { None };
        garlic_internal_network::run_android_trusttunnel_with_reserve(
            fd, &origin, &key, &ca, &id, &STOP, &READY, reserve,
        )
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    READY.store(false, Ordering::Release);
    matches!(result, Ok(Ok(()))) as jboolean
}
