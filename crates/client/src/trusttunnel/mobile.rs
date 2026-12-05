use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

async fn check_device_reply(mut reply: reqwest::Response) -> Result<reqwest::Response, StateError> {
    let Err(http_error) = reply.error_for_status_ref() else { return Ok(reply); };
    let status = reply.status().as_u16();
    if matches!(status, 403 | 409) {
        let mut body = Vec::new();
        while let Ok(Some(chunk)) = reply.chunk().await {
            if body.len() + chunk.len() > 4096 { break; }
            body.extend_from_slice(&chunk);
            if let Some(error) = crate::DeviceAccessError::from_response(status, &body) {
                return Err(error.into());
            }
        }
    }
    Err(http_error.into())
}
async fn confirm_reserve(reserve: &AndroidHttpsReserve, event: &(dyn Fn(&str) + Sync)) -> Result<(), StateError> {
    reserve.confirm().await.inspect_err(|error| {
        let message = match error.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
            Some(std::io::ErrorKind::PermissionDenied) => "Резерв HTTPS отказал устройству в доступе",
            Some(std::io::ErrorKind::TimedOut) => "Резерв HTTPS не ответил вовремя",
            Some(std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset) =>
                "Резерв HTTPS закрыл соединение до завершения авторизации",
            Some(std::io::ErrorKind::InvalidData) => "Ошибка проверки TLS резервного сервера",
            _ => match error.to_string().as_str() {
                "managed HTTPS grant scope or expiry mismatch" => "Срок или параметры ответа резерва не прошли проверку",
                "Android reserve approval inactive" => "Локальное разрешение резерва больше не действует",
                "protected Android reserve address unreachable" => "Резервный HTTPS-сервер недоступен",
                "managed HTTPS peer certificate or ALPN mismatch" => "Сертификат или протокол резерва не соответствует профилю",
                "managed HTTPS issuer did not grant access" => "Сервер выдачи доступа вернул неожиданный статус",
                _ => "Не удалось подтвердить доступ к резерву HTTPS",
            },
        };
        event(message);
    })
}

pub fn run(
    fd: i32,
    origin: &str,
    key: &str,
    pem: &[u8],
    device: &str,
    stop: &AtomicBool,
    ready: &AtomicBool,
) -> Result<(), StateError> {
    run_with_reserve(fd, origin, key, pem, device, stop, ready, None)
}

pub fn run_with_reserve(
    fd: i32,
    origin: &str,
    key: &str,
    pem: &[u8],
    device: &str,
    stop: &AtomicBool,
    ready: &AtomicBool,
    reserve: Option<AndroidHttpsReserve>,
) -> Result<(), StateError> {
    run_routed(fd, origin, key, pem, device, stop, ready, reserve, false)
}

pub fn run_routed(
    fd: i32, origin: &str, key: &str, pem: &[u8], device: &str,
    stop: &AtomicBool, ready: &AtomicBool, reserve: Option<AndroidHttpsReserve>, ingress: bool,
) -> Result<(), StateError> {
    run_routed_with_events(fd,origin,key,pem,device,stop,ready,reserve,ingress,&[],&|_| {})
}

pub fn run_routed_with_events(
    fd: i32, origin: &str, key: &str, pem: &[u8], device: &str,
    stop: &AtomicBool, ready: &AtomicBool, reserve: Option<AndroidHttpsReserve>, ingress: bool,
    maintenance: &[String],
    event: &(dyn Fn(&str) + Sync),
) -> Result<(), StateError> {
    run_mobile_route(fd, origin, key, pem, device, stop, ready, reserve, ingress, false, maintenance, event, None, false)
}

pub fn run_mobile_route(
    fd: i32, origin: &str, key: &str, pem: &[u8], device: &str,
    stop: &AtomicBool, ready: &AtomicBool, reserve: Option<AndroidHttpsReserve>,
    ingress: bool, reserve_only: bool, maintenance: &[String], event: &(dyn Fn(&str) + Sync),
    signer: Option<crate::device::InstallationSigner>,
    takeover: bool,
) -> Result<(), StateError> {
    let ordinary_origin = crate::settings::origin(origin)?;
    if !reserve_only && !crate::maintenance::origin_available(&ordinary_origin, maintenance) {
        event("Выходной узел на обслуживании");
        return Err("exit node under maintenance".into());
    }
    let reserve = reserve.filter(|choice| choice.matches_origin(&ordinary_origin));
    let mut url = url::Url::parse(&ordinary_origin)?;
    if ingress {
        if ordinary_origin != "https://s1.cs2u.ru:8443" || reserve.is_some() {
            return Err("unsupported TrustTunnel entry route".into());
        }
        url.set_port(Some(9446)).map_err(|_| "invalid control port")?;
    }
    let host = url.host_str().ok_or("missing server host")?.to_owned();
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10));
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in CertificateDer::pem_slice_iter(pem) {
        let cert = cert?;
        builder = builder.add_root_certificate(reqwest::Certificate::from_der(&cert)?);
        roots.add(cert)?;
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let addresses = if ingress {
            let mut peers = Vec::new();
            for entry in ["t1.cs2u.ru", "t2.cs2u.ru"] {
                if !crate::maintenance::host_available(entry, maintenance) { continue; }
                if let Ok(Ok(found)) = tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host((entry, 9445))).await {
                    peers.extend(found);
                }
            }
            if peers.is_empty() { return Err("Garlic entry nodes unavailable".into()); }
            let control: Vec<_> = peers.iter().map(|peer| std::net::SocketAddr::new(peer.ip(), 9446)).collect();
            builder = builder.resolve_to_addrs(&host, &control);
            Some(peers)
        } else { None };
        let client=builder.build()?;
        let release_url = url.join("/v1/auth/device/release")?;
        let mut claimed = None;
        let result = async {
        let mut stage = "Авторизация устройства";
        let mut stage_code = "device_access";
        let mut started = std::time::Instant::now();
        let ordinary = async {
            event(stage);
            let bound = if key.starts_with("gs_") || key.starts_with("gp_") {
                true
            } else if signer.is_some() {
                let info = client.get(url.join("/v1/auth/info")?).bearer_auth(key)
                    .send().await?.error_for_status()?.json::<Value>().await?;
                info["installation_leases"] == true
            } else {
                false
            };
            let mut request = json!({"device_id":device,"takeover":takeover});
            if bound {
                let signer = signer.as_ref().ok_or("the device signing key is unavailable")?;
                request["installation_proof"] = json!(signer()?);
            }
            let reply = client.post(url.join("/v1/auth/device/claim")?).bearer_auth(key)
                .json(&request).send().await?;
            let lease = check_device_reply(reply).await?.json::<Value>().await?;
            let token=lease["token"].as_str().ok_or("invalid device lease")?.to_owned();
            if bound && !token.starts_with("gd_") {
                return Err("the server did not issue an installation-bound lease".into());
            }
            claimed = Some(token.clone());
            crate::journal::phase(stage_code, started, &Ok(()));
            event(&format!("Авторизация подтверждена за {} мс", started.elapsed().as_millis()));
            started = std::time::Instant::now();
            stage = "Поиск адреса выходного узла";
            stage_code = "resolve_exit";
            let addresses = match addresses {
                Some(peers) => peers,
                None => tokio::time::timeout(Duration::from_secs(4), tokio::net::lookup_host((host.as_str(), 9445))).await??.collect(),
            };
            let endpoint=Arc::new(Endpoint{
                http3:false,host,addresses,roots,
                creds:Credentials{username:if token.is_empty(){"garlic".into()}else{token.clone()},password:key.into()},
                current:Mutex::new(None)
            });
            event(&format!("Адреса выходного узла получены за {} мс", started.elapsed().as_millis()));
            crate::journal::phase(stage_code, started, &Ok(()));
            started = std::time::Instant::now();
            stage = "Подключение TrustTunnel по HTTP/2";
            stage_code = "transport_warmup";
            event(stage);
            let Session::H2(session)=endpoint.session().await? else {unreachable!()};
            stage = "Проверка канала TrustTunnel";
            session.check().await?;
            stage = "Открытие UDP-канала TrustTunnel";
            drop(session.open_udp().await?);
            crate::journal::phase(stage_code, started, &Ok(()));
            crate::journal::connection("route_selected",json!({
                "route":crate::journal::route(ordinary_origin.as_str(),if ingress {"through_ru"}else{"direct"}),
                "protocol":"TrustTunnel",
            }));
            event(&format!("Проверка канала TrustTunnel (HTTP/2 и UDP) за {} мс", started.elapsed().as_millis()));
            Ok::<_,StateError>((endpoint,token))
        };
        let (routes, token) = if reserve_only {
            event("Проверка резервного HTTPS-сервера");
            let reserve = reserve.ok_or("missing approved device reserve")?;
            confirm_reserve(&reserve, event).await?;
            (Routes::with_android(None, Arc::new(reserve)), String::new())
        } else {
            match (ordinary.await, reserve) {
                (Ok((endpoint, token)), None) => (Routes::ordinary_only(endpoint), token),
                (Ok((endpoint, token)), Some(reserve)) => (Routes::with_android(Some(endpoint), Arc::new(reserve)), token),
                (Err(error), Some(reserve)) if garlic_trusttunnel::transport_unavailable(error.as_ref())
                    || error.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout) => {
                    confirm_reserve(&reserve, event).await?;
                    (Routes::with_android(None, Arc::new(reserve)), String::new())
                }
                (Err(error), _) => {
                    crate::journal::connection("startup_phase",json!({
                        "stage":stage_code,"duration_ms":started.elapsed().as_millis() as u64,
                        "success":false,"code":crate::journal::reason(&error.to_string()),
                    }));
                    let reason = if let Some(reason) = error.downcast_ref::<crate::DeviceAccessError>() {
                        match reason {
                            crate::DeviceAccessError::NotAuthorized => "устройство не авторизовано",
                            crate::DeviceAccessError::InUse => "сервер отклонил сессию устройства",
                            crate::DeviceAccessError::LimitReached => "достигнут лимит привязанных устройств",
                            crate::DeviceAccessError::SubscriptionExpired => "срок подписки истёк",
                        }.into()
                    } else if let Some(http) = error.downcast_ref::<reqwest::Error>() {
                        if let Some(code) = http.status() { format!("HTTP {}",code.as_u16()) }
                        else if http.is_timeout() { "тайм-аут запроса".into() }
                        else if http.is_connect() { "ошибка сетевого соединения или TLS".into() }
                        else { "ошибка ответа координатора".into() }
                    } else if error.is::<tokio::time::error::Elapsed>() {
                        "тайм-аут соединения".into()
                    } else if error.is::<std::io::Error>() && stage == "Поиск адреса выходного узла" {
                        "DNS не вернул адрес".into()
                    } else if garlic_trusttunnel::transport_unavailable(error.as_ref()) {
                        "сетевой канал недоступен".into()
                    } else { "этап не завершён".into() };
                    event(&format!("{stage} — {reason} за {} мс", started.elapsed().as_millis()));
                    return Err(error);
                }
            }
        };
        let reserve_active = routes.ordinary.is_none();
        if stop.load(Ordering::Acquire){return Ok(())}
        let listener=TcpListener::bind(("127.0.0.1",0)).await?;
        let proxy=listener.local_addr()?;
        crate::tunnel::android_meter::set_update_proxy_port(proxy.port());
        crate::journal::connection("proxy_ready",json!({"address":proxy,"capacity":128}));
        // Device creation owns a synchronous runtime and runs outside this Tokio executor.
        let tunnel=tokio::task::spawn_blocking(move ||crate::tunnel::android(fd,proxy)).await??;
        let routes = Arc::new(routes);
        let server=tokio::spawn(serve_routes(listener,routes.clone()));
        crate::android_meter::set_protocol(if reserve_active { "Dev · HTTPS" } else { "TrustTunnel" });
        ready.store(true,Ordering::Release);
        event(if reserve_active { "Резерв HTTPS готов к передаче TCP" } else { "TrustTunnel готов к передаче трафика" });
        let mut last_renew=std::time::Instant::now();
        let mut renew=tokio::time::interval(Duration::from_secs(10));
        let mut samples=tokio::time::interval(Duration::from_secs(10));
        let mut health=tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(10), Duration::from_secs(10));
        let mut misses=0;
        let mut authorization_error = None;
        let mut transport_error = None;
        while tunnel.active() && !server.is_finished() && !stop.load(Ordering::Acquire) {
            tokio::select! {
                _=samples.tick()=>{
                    let mut sample = routes.metrics.snapshot(&routes.traffic);
                    sample["rx_bytes"] = json!(crate::android_meter::bytes(true));
                    sample["tx_bytes"] = json!(crate::android_meter::bytes(false));
                    crate::journal::connection("snapshot",sample);
                }
                _=health.tick()=>{
                    if let Err(error) = routes.check_ordinary(&mut misses).await {
                        transport_error = Some(error);
                        break;
                    }
                }
                _=renew.tick(),if !token.is_empty()=>{
                    let reply=client.post(url.join("/v1/auth/device/renew")?).bearer_auth(key).json(&json!({"token":token})).send().await;
                    match reply {
                        Ok(r) if r.status().is_success()=>last_renew=std::time::Instant::now(),
                        Ok(r) if matches!(r.status().as_u16(),401|402|403|409)=>{
                            event(&format!("Продление доступа устройства — HTTP {}",r.status().as_u16()));
                            authorization_error = check_device_reply(r).await.err();
                            break;
                        }
                        _ if last_renew.elapsed() >= Duration::from_secs(55)=>{
                            event("Продление доступа устройства — координатор не подтвердил продление за 55 секунд");
                            transport_error = Some(io::Error::new(io::ErrorKind::TimedOut, "device renewal timed out").into());
                            break;
                        }
                        _=>{}
                    }
                }
                _=tokio::time::sleep(Duration::from_millis(100))=>{}
            }
        }
        ready.store(false,Ordering::Release);
        crate::tunnel::android_meter::set_update_proxy_port(0);
        server.abort();
        tunnel.shutdown()?;
        if let Some(error) = authorization_error { return Err(error); }
        if let Some(error) = transport_error { return Err(error); }
        if !stop.load(Ordering::Acquire){return Err("TrustTunnel session ended".into())}
        Ok(())
        }.await;
        if let Some(token) = claimed.filter(|token| !token.is_empty()) {
            let released = client.post(release_url).bearer_auth(key)
                .timeout(Duration::from_secs(2)).json(&json!({"token":token})).send().await;
            if !released.is_ok_and(|response| response.status().is_success()) {
                event("Координатор не подтвердил освобождение устройства");
            }
        }
        result
    })
}
