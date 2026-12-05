use super::*;
use crate::{api::Api, device::Devices, settings::Settings};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::sleep;

pub(crate) fn desktop(proxy_only: bool, entry_relay: bool, legacy_slots: bool) -> Result<Value, StateError> {
    let settings = Settings::locate()?;
    let mut cfg = settings.load_effective()?;
    let reserve = (legacy_slots && !entry_relay)
        .then(|| Arc::new(DesktopReserve::load(&settings, proxy_only)))
        .filter(|reserve| reserve.enabled());
    let (api, bypass) = Api::windows_routes(&mut cfg, reserve.is_some(), &settings, entry_relay)?;
    let sessions = settings.sessions()?;
    let devices = Arc::new(Devices::new(api.clone(), &settings)?);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    // The operator's CA file is global: a broken trust policy is fatal.
    let mut base_roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = std::env::var_os("GARLIC_CA_CERT") {
        for cert in CertificateDer::pem_file_iter(path)? {
            base_roots.add(cert?)?;
        }
    }
    let mut chosen = None;
    let mut ordinary_blocked = false;
    let mut access_denial = None;
    let takeover = std::env::var("GARLIC_TAKEOVER_DEVICE").as_deref() == Ok("1");
    if let Some(attempt) = std::env::var("GARLIC_RECONNECT_ATTEMPT").ok().and_then(|value| value.parse::<usize>().ok()) {
        let len = cfg.storage_urls.len();
        if len > 0 { cfg.storage_urls.rotate_left(attempt % len); }
    }
    for (i, origin) in cfg.storage_urls.iter().enumerate() {
        // A node must pass all checks on its own; never reuse another node's lease or CA.
        let try_origin = || -> Result<Arc<Endpoint>, StateError> {
            let session = sessions.entries.get(origin)
                .filter(|s| !s.token.is_empty() && s.expires_at > crate::settings::time())
                .ok_or("missing or expired TrustTunnel session")?;
            let started = std::time::Instant::now();
            let lease = api.call(origin, reqwest::Method::GET, "/v1/auth/info", Some(&session.token), None, None)
                .and_then(|info| devices.claim_for_route(origin, session, takeover, info["installation_leases"] == true));
            crate::journal::phase("device_access", started, &lease);
            let lease = lease?;
            let url = url::Url::parse(origin)?;
            let host = url.host_str().ok_or("missing TrustTunnel hostname")?;
            let mut roots = base_roots.clone();
            if let Some(der) = api.exchange_ca(origin)? {
                roots.add(CertificateDer::from(der))?;
            }
            let endpoint = Arc::new(Endpoint {
                http3: false,
                host: host.into(),
                addresses: api.exchange_peers(host, 9445)?,
                roots,
                creds: Credentials {
                    username: lease.unwrap_or_else(|| "garlic".into()),
                    password: session.token.clone(),
                },
                current: Mutex::new(None),
            });
            let started = std::time::Instant::now();
            let warmup: Result<_, StateError> = rt.block_on(async {
                // Bound the entire probe, including the HTTP/2 upgrade.
                tokio::time::timeout(Duration::from_secs(10), async {
                    let Session::H2(session) = endpoint.session().await? else {
                        unreachable!()
                    };
                    session.check().await?;
                    drop(session.open_udp().await?);
                    Ok::<_, StateError>(())
                })
                .await.unwrap_or_else(|error| Err(error.into()))
            });
            crate::journal::phase("transport_warmup", started, &warmup);
            warmup?;
            crate::journal::connection("route_selected", json!({"route":crate::journal::route(origin,if entry_relay {"through_ru"}else{"direct"}),"protocol":"TrustTunnel"}));
            Ok(endpoint)
        };
        match try_origin() {
            Ok(endpoint) => {
                chosen = Some((endpoint, i + 1 == cfg.storage_urls.len()));
                break;
            }
            Err(error) => {
                if error.is::<crate::DeviceAccessError>() {
                    return Err(error);
                }
                // Reachable denial, invalid trust, or indeterminate policy is
                // not authorization to go around that ordinary route.
                ordinary_blocked |= !garlic_trusttunnel::transport_unavailable(error.as_ref())
                    && !error.downcast_ref::<reqwest::Error>().is_some_and(|err| err.is_timeout());
                if matches!(crate::journal::failure_code(&error), "unauthorized" | "forbidden" | "subscription_expired" | "tls_certificate") {
                    access_denial = Some(error);
                }
            }
        }
    }
    let (routes, host, startup_route, egress) = if let Some((primary, no_unchecked_alternates)) = chosen {
        let host = primary.host.clone();
        if let Some(reserve) = reserve.filter(|_| no_unchecked_alternates && !ordinary_blocked) {
            (Routes::with_reserve(Some(primary), reserve.clone()), host, "trusttunnel", reserve.egress())
        } else {
            (Routes::ordinary_only(primary), host, "trusttunnel", None)
        }
    } else if let Some(reserve) = reserve.filter(|_| !ordinary_blocked) {
        let host = rt.block_on(reserve.startup_host())?;
        (Routes::with_reserve(None, reserve.clone()), host, "personal-https-reserve", reserve.egress())
    } else {
        if let Some(error) = access_denial { return Err(error); }
        if !cfg.storage_urls.iter().any(|origin| sessions.entries.get(origin)
            .is_some_and(|session| !session.token.is_empty() && session.expires_at > crate::settings::time()))
        {
            return Err("missing or expired TrustTunnel session".into());
        }
        return Err("no authenticated TrustTunnel route is available".into());
    };
    serve_desktop(rt, routes, host, startup_route, proxy_only, bypass, egress, Some(devices))
}

pub(crate) fn dev(proxy_only: bool) -> Result<Value, StateError> {
    let reserve = Arc::new(DesktopReserve::from_profile(&Settings::locate()?, proxy_only)?);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let host = rt.block_on(reserve.startup_host())?;
    let egress = reserve.egress();
    serve_desktop(rt, Routes::with_reserve(None, reserve), host, "personal-https-reserve",
        proxy_only, Default::default(), egress, None)
}

fn serve_desktop(rt: tokio::runtime::Runtime, routes: Routes, host: String, startup_route: &str,
    proxy_only: bool, bypass: std::collections::BTreeSet<std::net::Ipv4Addr>,
    egress: Option<crate::tunnel::ReserveEgress>, devices: Option<Arc<Devices>>) -> Result<Value, StateError> {
    let stop = Arc::new(AtomicBool::new(false));
    let input_stop = stop.clone();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        input_stop.store(true, Ordering::Release);
    });
    rt.block_on(async {
        let listener = TcpListener::bind(crate::tunnel::desktop_proxy_address(proxy_only)).await
            .inspect_err(|error| crate::tunnel::report_proxy_bind(error))?;
        let addr=listener.local_addr()?;
        crate::journal::connection("proxy_ready", json!({"address":addr,"capacity":128}));
        let applications=crate::tunnel::Applications::load(proxy_only)?;
        let capture=!proxy_only || applications.enabled();
        let ready=Arc::new(AtomicBool::new(!capture));
        let adapter = if capture {
            Some(crate::tunnel::windows_with_apps(addr, bypass, ready.clone(), egress, applications)?)
        } else { None };
        let routes = Arc::new(routes);
        let task = tokio::spawn(serve_routes(listener, routes.clone()));
        let mut announced=false;
        let mut renewal=tokio::time::interval(Duration::from_secs(8));
        let mut samples=tokio::time::interval(Duration::from_secs(10));
        let mut health=tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(10), Duration::from_secs(10));
        let mut misses=0;
        let mut transport_error = None;
        let mut authorization = None;
        while !stop.load(Ordering::Acquire) && !task.is_finished() && adapter.as_ref().is_none_or(|a| a.active()) {
            if !announced && ready.load(Ordering::Acquire) {
                println!("{}",json!({"state":"ready","host":host,"proxy":addr,"route":startup_route}));
                announced=true;
            }
            tokio::select! {
                _=samples.tick(), if crate::journal::enabled()=>{
                    crate::journal::connection("snapshot", routes.metrics.snapshot(&routes.traffic));
                }
                _=health.tick()=>{
                    if let Err(error) = routes.check_ordinary(&mut misses).await {
                        transport_error = Some(error);
                        break;
                    }
                }
                _=renewal.tick(), if devices.is_some()=>{
                    if let Some(devices) = devices.clone() {
                        authorization = tokio::task::spawn_blocking(move || devices.maintain()).await?;
                        if authorization.is_some() { break; }
                    }
                }
                _=sleep(Duration::from_millis(100))=>{}
            }
        }
        task.abort();
        if let Some(adapter)=adapter {adapter.shutdown()?;}
        if let Some(error) = authorization { return Err(error.into()); }
        if let Some(error) = transport_error { return Err(error); }
        if !stop.load(Ordering::Acquire) {return Err("TrustTunnel unexpectedly stopped".into())}
        Ok(json!({"state":"stopped"}))
    })
}
