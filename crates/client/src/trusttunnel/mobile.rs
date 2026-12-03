use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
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
    let ordinary_origin = crate::settings::origin(origin)?;
    let reserve = reserve.filter(|choice| choice.matches_origin(&ordinary_origin));
    let url = url::Url::parse(&ordinary_origin)?;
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
        let client=builder.build()?;
        let ordinary = async {
            let lease=client.post(url.join("/v1/auth/device/claim")?).bearer_auth(key)
                .json(&json!({"device_id":device,"takeover":false})).send().await?.error_for_status()?.json::<Value>().await?;
            let token=lease["token"].as_str().ok_or("invalid device lease")?.to_owned();
            let addresses=tokio::net::lookup_host((host.as_str(),9445)).await?.collect();
            let endpoint=Arc::new(Endpoint{
                http3:false,host,addresses,roots,
                creds:Credentials{username:if token.is_empty(){"garlic".into()}else{token.clone()},password:key.into()},
                current:Mutex::new(None)
            });
            let Session::H2(session)=endpoint.session().await? else {unreachable!()};
            session.check().await?;
            drop(session.open_udp().await?);
            Ok::<_,StateError>((endpoint,token))
        }.await;
        let (routes, token) = match (ordinary, reserve) {
            (Ok((endpoint, token)), None) => (Routes::ordinary_only(endpoint), token),
            (Ok((endpoint, token)), Some(reserve)) => (Routes::with_android(Some(endpoint), Arc::new(reserve)), token),
            (Err(error), Some(reserve)) if garlic_trusttunnel::transport_unavailable(error.as_ref())
                || error.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout) => {
                reserve.confirm().await?;
                (Routes::with_android(None, Arc::new(reserve)), String::new())
            }
            (Err(error), _) => return Err(error),
        };
        if stop.load(Ordering::Acquire){return Ok(())}
        let listener=TcpListener::bind(("127.0.0.1",0)).await?;
        let proxy=listener.local_addr()?;
        // Device creation owns a synchronous runtime and runs outside this Tokio executor.
        let tunnel=tokio::task::spawn_blocking(move ||crate::tunnel::android(fd,proxy)).await??;
        let server=tokio::spawn(serve_routes(listener,Arc::new(routes)));
        ready.store(true,Ordering::Release);
        let mut last_renew=std::time::Instant::now();
        let mut renew=tokio::time::interval(Duration::from_secs(10));
        while tunnel.active() && !server.is_finished() && !stop.load(Ordering::Acquire) {
            tokio::select! {
                _=renew.tick(),if !token.is_empty()=>{
                    let reply=client.post(url.join("/v1/auth/device/renew")?).bearer_auth(key).json(&json!({"token":token})).send().await;
                    match reply {
                        Ok(r) if r.status().is_success()=>last_renew=std::time::Instant::now(),
                        Ok(r) if matches!(r.status().as_u16(),401|403|409)=>break,
                        _ if last_renew.elapsed() >= Duration::from_secs(55)=>break,
                        _=>{}
                    }
                }
                _=tokio::time::sleep(Duration::from_millis(100))=>{}
            }
        }
        ready.store(false,Ordering::Release);
        server.abort();
        tunnel.shutdown()?;
        if !stop.load(Ordering::Acquire){return Err("TrustTunnel session ended".into())}
        Ok(())
    })
}
