use garlic_state::StateError;
use std::{net::SocketAddr, thread};
use tun2proxy::{ArgDns, Args, CancellationToken};

#[cfg(target_os = "android")]
pub mod android_meter;

fn options(proxy: SocketAddr) -> Result<Args, StateError> {
    if !proxy.ip().is_loopback() {
        return Err("expected local Garlic proxy".into());
    }
    let mut options = Args::default();
    options
        .proxy(format!("socks5://{proxy}").parse()?)
        .dns(ArgDns::Virtual);
    options.dns_addr = "1.1.1.1".parse()?;
    options.mtu = 1500;
    Ok(options)
}

pub struct Tunnel {
    cancel: CancellationToken,
    thread: Option<thread::JoinHandle<Result<(), StateError>>>,
}
impl Tunnel {
    fn start(
        f: impl FnOnce(CancellationToken) -> Result<(), StateError> + Send + 'static,
    ) -> Result<Self, StateError> {
        let cancel = CancellationToken::new();
        let runner = cancel.clone();
        let thread = thread::Builder::new()
            .name("garlic-tun".into())
            .spawn(move || f(runner))?;
        Ok(Self {
            cancel,
            thread: Some(thread),
        })
    }
    pub fn active(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
    pub fn shutdown(mut self) -> Result<(), StateError> {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| "TUN task terminated")??;
        }
        Ok(())
    }
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
fn runtime() -> Result<tokio::runtime::Runtime, StateError> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?)
}

#[cfg(all(test, windows))]
mod packet_tests;

#[cfg(windows)]
mod direct_proxy;
#[cfg(windows)]
mod app_owner;
#[cfg(windows)]
mod app_proxy;
#[cfg(windows)]
pub(crate) use app_proxy::Applications;

#[cfg(windows)]
mod windows_network;

#[cfg(windows)]
pub(crate) fn desktop_proxy_address(proxy_only: bool) -> SocketAddr {
    use garlic_client_logic::{WINDOWS_LOCAL_PROXY, WINDOWS_LOCAL_PROXY_ENV};
    if proxy_only && std::env::var_os(WINDOWS_LOCAL_PROXY_ENV).as_deref() == Some("1".as_ref()) {
        WINDOWS_LOCAL_PROXY.into()
    } else {
        ([127, 0, 0, 1], 0).into()
    }
}

#[cfg(windows)]
pub(crate) fn report_proxy_bind(error: &(dyn std::error::Error + 'static)) {
    if error.downcast_ref::<std::io::Error>().is_some_and(|error| error.kind() == std::io::ErrorKind::AddrInUse) {
        println!(r#"{{"state":"error","code":"proxy_port_in_use"}}"#);
    }
}

#[cfg(windows)]
pub fn run_vpn(
    settings: crate::settings::Settings,
    mut cfg: crate::settings::Config,
) -> Result<(), StateError> {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    };
    crate::proxy::apply_connections(&settings, &mut cfg)?;
    let (has_peers, extra)=crate::proxy::peer_bypass(&settings);
    let (api, mut bypass) = crate::api::Api::for_windows_vpn(&mut cfg,has_peers,&settings)?;
    bypass.extend(extra);
    let stop = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
    let (tx, rx) = mpsc::sync_channel(1);
    let proxy_stop = stop.clone();
    let proxy_ready = ready.clone();
    let proxy_cfg = cfg.clone();
    let proxy_task = thread::spawn(move || {
        crate::proxy::serve(
            &settings,
            &proxy_cfg,
            api,
            "127.0.0.1:1080".parse()?,
            proxy_stop,
            Some(tx),
            Some(proxy_ready),
        )
    });
    let result = (|| -> Result<(), StateError> {
        let proxy = rx.recv_timeout(std::time::Duration::from_secs(10))?;
        let tunnel = windows(proxy, bypass, ready)?;
        while tunnel.active() && !proxy_task.is_finished() && !stop.load(Ordering::Acquire) {
            thread::sleep(std::time::Duration::from_millis(100));
        }
        tunnel.shutdown()
    })();
    stop.store(true, Ordering::Release);
    proxy_task.join().map_err(|_| "proxy task terminated")??;
    result
}

#[cfg(windows)]
pub fn managed_garlic(
    settings: crate::settings::Settings, mut cfg: crate::settings::Config, system: bool, country: &str,
) -> Result<serde_json::Value, StateError> {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
    use std::io::BufRead;
    let sessions = settings.sessions()?;
    let (ingress, candidates): (bool, &[&str]) = match country {
        "ru" => (true, &["https://t1.cs2u.ru:8443", "https://t2.cs2u.ru:8443", "https://194.87.111.169:8443", "https://w3.cs2u.ru:8443"]),
        "de" => (false, &["https://s1.cs2u.ru:8443", "https://s2.cs2u.ru:8443"]),
        "nl" => (false, &["https://212.34.147.227:8443", "https://s3.cs2u.ru:8443"]),
        "auto" => (false, &[]),
        _ => return Err("unsupported route country".into()),
    };
    if country != "auto" {
        cfg.mode = if ingress { "ru" } else { "direct" }.into();
        cfg.storage_urls.clear();
        cfg.control_urls.clear();
        let urls = if ingress { &mut cfg.control_urls } else { &mut cfg.storage_urls };
        urls.extend(candidates.iter().filter(|url| sessions.entries.contains_key(**url)).map(|url| url.to_string()));
    }
    let urls = cfg.storage_urls.iter().filter(|_| cfg.mode != "ru").chain(cfg.control_urls.iter().filter(|_| cfg.mode != "direct"));
    let session = urls.into_iter().find_map(|url| sessions.entries.get(url).filter(|s| s.expires_at > crate::settings::time()))
        .ok_or("no current Garlic session on this route")?.clone();
    // An automatic profile may contain several unrelated subscriptions.
    // Restrict both lists to origins that already hold this exact credential.
    let same_account = |url: &String| sessions.entries.get(url).is_some_and(|s| s.token == session.token && s.expires_at > crate::settings::time());
    cfg.control_urls.retain(same_account);
    cfg.storage_urls.retain(same_account);
    let applications = Applications::load(!system)?;
    let started = std::time::Instant::now();
    let routing = crate::api::Api::for_windows_vpn(&mut cfg, false, &settings);
    crate::journal::phase("resolve_route", started, &routing);
    let (api, bypass) = routing?;
    let stop = Arc::new(AtomicBool::new(false));
    let input_stop = stop.clone();
    thread::spawn(move || {
        let _ = std::io::stdin().lock().read_line(&mut String::new());
        input_stop.store(true, Ordering::Release);
    });
    let signal = stop.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    let proxy_address = desktop_proxy_address(!system);
    let takeover = std::env::var("GARLIC_TAKEOVER_DEVICE").as_deref() == Ok("1");
    let worker = thread::spawn(move || crate::proxy::serve_inner(
        &settings, &cfg, api, proxy_address, signal, Some(tx), None, Some((session, Arc::default(), None)), takeover)
        .inspect_err(|error| report_proxy_bind(error.as_ref())));
    let result = (|| -> Result<(), StateError> {
        let proxy = rx.recv_timeout(std::time::Duration::from_secs(10))?;
        let capture = system || applications.enabled();
        let ready = Arc::new(AtomicBool::new(!capture));
        let adapter = if capture {
            Some(windows_with_apps(proxy, bypass, ready.clone(), None, applications)?)
        } else { None };
        let mut announced = false;
        while !stop.load(Ordering::Acquire) && !worker.is_finished() && adapter.as_ref().is_none_or(Tunnel::active) {
            if !announced && ready.load(Ordering::Acquire) {
                println!("{}", serde_json::json!({"state":"ready","host":match country {
                    "ru"=>"T1/T2", "de"=>"Германия", "nl"=>"Нидерланды", _=>"Автоматически"
                }, "proxy":proxy.to_string(),"protocol":"Garlic"}));
                announced = true;
            }
            thread::sleep(std::time::Duration::from_millis(100));
        }
        if let Some(adapter) = adapter { adapter.shutdown()?; }
        if !stop.load(Ordering::Acquire) { return Err("Garlic tunnel ended unexpectedly".into()); }
        Ok(())
    })();
    stop.store(true,Ordering::Release);
    worker.join().map_err(|_| "Garlic proxy thread terminated")??;
    result?;
    Ok(serde_json::json!({"state":"stopped"}))
}

#[cfg(target_os = "android")]
pub fn android(fd: i32, proxy: SocketAddr) -> Result<Tunnel, StateError> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    unsafe extern "C" {
        fn dup(fd: i32) -> i32;
    }
    let duplicate = unsafe { dup(fd) };
    if duplicate < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(duplicate) };
    let mut opts = options(proxy)?;
    opts.setup(false);
    let rt = runtime()?;
    let mut cfg = tun::Configuration::default();
    cfg.raw_fd(owned.as_raw_fd())
        .close_fd_on_drop(false)
        .mtu(1500);
    let device = {
        let _entered = rt.enter();
        tun::create_as_async(&cfg)?
    };
    Tunnel::start(move |cancel| {
        // Java retains its ParcelFileDescriptor. Our duplicate lives until the runner has stopped.
        let _fd = owned;
        rt.block_on(tun2proxy::run(android_meter::Meter(device), 1500, opts, cancel))
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

#[cfg(windows)]
pub(crate) type ReserveEgress = std::sync::Arc<std::sync::OnceLock<std::sync::Arc<direct_proxy::Egress>>>;

#[cfg(windows)]
pub(super) fn windows(
    proxy: SocketAddr,
    bypass: std::collections::BTreeSet<std::net::Ipv4Addr>,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Tunnel, StateError> {
    windows_with_reserve(proxy, bypass, ready, None)
}

#[cfg(windows)]
pub(super) fn windows_with_reserve(
    proxy: SocketAddr,
    bypass: std::collections::BTreeSet<std::net::Ipv4Addr>,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    reserve: Option<ReserveEgress>,
) -> Result<Tunnel, StateError> {
    windows_with_apps(proxy, bypass, ready, reserve, Applications::default())
}

#[cfg(windows)]
pub(super) fn windows_with_apps(
    proxy: SocketAddr,
    bypass: std::collections::BTreeSet<std::net::Ipv4Addr>,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    reserve: Option<ReserveEgress>,
    applications: Applications,
) -> Result<Tunnel, StateError> {
    let mut opts = options(proxy)?;
    opts.setup(false);
    let rt = runtime()?;
    Tunnel::start(move |token| {
        rt.block_on(async move {
            use std::sync::atomic::Ordering;
            let mut network = windows_network::Guard::lock()?;
            let mut cfg = tun::Configuration::default();
            cfg.tun_name("Garlic")
                .address(tproxy_config::TUN_IPV4)
                .netmask(tproxy_config::TUN_NETMASK)
                .mtu(1500)
                .up();
            let mut retries = 0;
            let dev = loop {
                match tun::create_as_async(&cfg) {
                    Ok(dev) => break dev,
                    Err(error) if retries < 2 && wintun_class_pending(&error) => {
                        retries += 1;
                        eprintln!("Waiting for Windows to finish configuring Wintun");
                        tokio::select! {
                            _ = token.cancelled() => return Ok(()),
                            _ = tokio::time::sleep(std::time::Duration::from_millis(1500)) => {}
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            };
            if token.is_cancelled() {
                return Ok(());
            }
            let split = applications.enabled();
            if split {
                app_owner::probe()?;
            }
            let egress = std::sync::Arc::new(network.enable(bypass, split)?);
            if split && !egress.has_direct_ipv4() {
                return Err("нет физического маршрута для прямых соединений".into());
            }
            let direct_proxy = direct_proxy::DirectProxy::bind(egress.clone()).await?;
            if let Some(reserve) = reserve {
                reserve.set(egress.clone()).map_err(|_| "reserve egress already initialized")?;
            }
            if token.is_cancelled() {
                return Ok(());
            }
            network.activate()?;
            ready.store(true, Ordering::Release);
            let result: Result<(), StateError> = tokio::select! {
                result = async move {
                    if split {
                        app_proxy::run(dev, proxy, egress, applications, token).await
                    } else {
                        tun2proxy::run(dev, 1500, opts, token).await
                            .map(|_| ()).map_err(|e| e.to_string().into())
                    }
                } => result,
                result = direct_proxy.serve() => result,
            };
            ready.store(false, Ordering::Release);
            network.disable()?;
            result
        })
    })
}

#[cfg(windows)]
fn wintun_class_pending(error: &tun::Error) -> bool {
    let tun::Error::WintunError(error) = error else {
        return false;
    };
    // The binding preserves the driver diagnostic as text. Match the PnP code,
    // since other reasons for an unavailable adapter should fail immediately.
    let detail = error.to_string().to_ascii_lowercase();
    detail.starts_with("wintuncreateadapter failed") && detail.contains("problem code: 0x38,")
}

#[cfg(all(test, windows))]
#[test]
fn recognizes_only_the_pending_wintun_class_configuration() {
    let pending = tun::Error::WintunError(
        "WintunCreateAdapter failed \"Failed to setup adapter (problem code: 0x38, ntstatus: 0x0)\""
            .into(),
    );
    assert!(wintun_class_pending(&pending));
    let unrelated = tun::Error::WintunError(
        "WintunCreateAdapter failed \"Failed to setup adapter (problem code: 0x384, ntstatus: 0x0)\""
            .into(),
    );
    assert!(!wintun_class_pending(&unrelated));
    assert!(!wintun_class_pending(&tun::Error::InvalidConfig));
}
