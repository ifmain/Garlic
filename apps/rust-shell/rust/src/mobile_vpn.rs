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
    garlic_internal_network::android_meter::set_protocol("");
    STOP.store(false, Ordering::Release);
    READY.store(false, Ordering::Release);
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_trafficBytes(_: JNIEnv, _: JClass, down: jboolean) -> jni::sys::jlong {
    garlic_internal_network::android_meter::bytes(down != 0) as i64
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_protocol(env: JNIEnv, _: JClass) -> jni::sys::jstring {
    env.new_string(garlic_internal_network::android_meter::protocol()).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_ready(_: JNIEnv, _: JClass) -> jboolean {
    READY.load(Ordering::Acquire) as jboolean
}
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_garlic_mobile_GarlicVpn_updateProxyPort(_: JNIEnv, _: JClass) -> jint {
    if STOP.load(Ordering::Acquire) || !READY.load(Ordering::Acquire) { return 0; }
    i32::from(garlic_internal_network::android_meter::update_proxy_port())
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
    mode: JString,
    attempt: jint,
) -> jint {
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
        let maintenance: Vec<String> = match std::fs::read(files.join("node-maintenance.json")) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        let mode: String = env.get_string(&mode)?.into();
        let takeover = mode.starts_with("takeover-");
        let mode = mode.strip_prefix("takeover-").unwrap_or(&mode);
        let protocol = match mode {
            "garlic" | "garlic-ru" => "Garlic",
            "trust" | "trust-ru" => "TrustTunnel",
            "dev" => "Dev Connection",
            _ => "unknown",
        };
        garlic_internal_network::begin_connection_journal(
            files.join(garlic_client_logic::diagnostics::FILE), env!("CARGO_PKG_VERSION"), protocol, "system",
        );
        if attempt > 0 {
            garlic_internal_network::connection_event("reconnect_attempt", serde_json::json!({"attempt":attempt,"protocol":protocol}));
        }
        let vm = env.get_java_vm()?;
        let logger = env.new_global_ref(&service)?;
        let record = |message: &str| {
            if let Ok(mut env) = vm.attach_current_thread() {
                let logged: jni::errors::Result<()> = env.with_local_frame(4, |env| {
                    let text = env.new_string(message)?;
                    env.call_method(logger.as_obj(), "event", "(Ljava/lang/String;)V", &[JValue::Object(&text)])?.v()
                });
                if logged.is_err() { let _ = env.exception_clear(); }
            }
        };
        let origin = if matches!(mode, "garlic" | "garlic-ru" | "trust")
            && !(mode=="trust" && files.join(garlic_internal_network::ANDROID_RESERVE_APPROVAL_FILE).is_file()) {
            record("Проверка доступности координатора");
            crate::control_route::reachable(&origin, &ca, |url| garlic_internal_network::maintenance::origin_available(url,&maintenance)).unwrap_or(origin)
        } else { origin };
        if STOP.load(Ordering::Acquire) { return Ok(()); }
        let signer = crate::ui::android_identity::lease_signer(env.get_java_vm()?);
        if matches!(mode,"garlic"|"trust"|"garlic-ru") {
            let route=format!("{} · {}",if mode=="trust" {"TrustTunnel"} else {"Garlic"},origin);
            record(&route);
            let route=env.new_string(route)?;
            env.set_field(&service,"route","Ljava/lang/String;",JValue::Object(&route))?;
        }
        if mode == "garlic" || mode == "garlic-ru" {
            let ingress = mode == "garlic-ru";
            let mut origins = vec![origin.as_str()];
            if ingress {
                for candidate in ["https://t1.cs2u.ru:8443", "https://t2.cs2u.ru:8443"] {
                    if !origins.contains(&candidate) { origins.push(candidate); }
                }
            } else if origin == "https://s1.cs2u.ru:8443" {
                origins.push("https://s2.cs2u.ru:8443");
            }
            origins.retain(|url| garlic_internal_network::maintenance::origin_available(url, &maintenance));
            if origins.is_empty() { return Err("route under maintenance".into()); }
            record("Запуск транспорта Garlic");
            return garlic_internal_network::run_mobile_garlic(fd, files, &origins, ingress, &key, &id, &ca, &STOP, &READY, &record, signer, takeover).inspect_err(|_| record("Транспорт Garlic не завершил подключение или потерял канал"));
        }
        let ingress = mode == "trust-ru";
        let reserve_only = mode == "dev";
        if !ingress && !reserve_only && mode != "trust" { return Err("unsupported transport".into()); }
        let reserve = if !ingress && files.join(garlic_internal_network::ANDROID_RESERVE_APPROVAL_FILE).is_file() {
            let protect_vm = env.get_java_vm()?;
            let service = env.new_global_ref(&service)?;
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
            match garlic_internal_network::AndroidHttpsReserve::from_approved(files, &origin, signer, protect) {
                Ok(profile) => profile,
                Err(error) if reserve_only => {
                    record("Профиль резерва не прошёл проверку. Проверьте срок действия, подпись и сервер подписки.");
                    return Err(error);
                }
                Err(_) => None,
            }
        } else { None };
        let allow_retry = mode == "trust" && reserve.is_none();
        let initial = garlic_internal_network::run_mobile_route(
            fd, &origin, &key, &ca, &id, &STOP, &READY, reserve, ingress, reserve_only, &maintenance, &record,
            Some(signer.clone()), takeover,
        );
        let unreachable = initial.as_ref().err().is_some_and(|error| {
            garlic_internal_network::trusttunnel_transport_unavailable(error.as_ref())
                || error.downcast_ref::<reqwest::Error>().is_some_and(|error| {
                    (error.is_timeout() || error.is_connect())
                        && error.url().is_some_and(|u| u.path() == "/v1/auth/device/claim")
                })
        });
        if allow_retry && unreachable && !STOP.load(Ordering::Acquire) {
            if let Some(alternate)=crate::control_route::alternatives(&origin).iter()
                .find(|url| garlic_internal_network::maintenance::origin_available(url,&maintenance)) {
                record(&format!("Повтор подключения через {alternate}"));
                let route=env.new_string(format!("TrustTunnel · {alternate}"))?;
                env.set_field(&service,"route","Ljava/lang/String;",JValue::Object(&route))?;
                return garlic_internal_network::run_mobile_route(fd,alternate,&key,&ca,&id,&STOP,&READY,
                    None,false,false,&maintenance,&record,Some(signer),takeover);
            }
        }
        initial
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    let failure = if let Ok(Err(error)) = &result {
        let code = garlic_internal_network::connection_failure_code(error);
        garlic_internal_network::connection_event("proxy_error",
            serde_json::json!({"code":code}));
        Some(code)
    } else { None };
    garlic_internal_network::finish_connection_journal(matches!(&result, Ok(Ok(()))));
    READY.store(false, Ordering::Release);
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => match error.downcast_ref::<garlic_internal_network::DeviceAccessError>() {
            Some(garlic_internal_network::DeviceAccessError::NotAuthorized) => -2,
            Some(garlic_internal_network::DeviceAccessError::InUse) => -3,
            Some(garlic_internal_network::DeviceAccessError::LimitReached) => -4,
            Some(garlic_internal_network::DeviceAccessError::SubscriptionExpired) => -5,
            None if matches!(failure, Some("unauthorized" | "forbidden" | "missing_session")) => -2,
            None if failure.is_some_and(|code| !garlic_client_logic::reconnect_allowed(code)) => -5,
            None => -1,
        },
        _ => -1,
    }
}
