mod socks_udp;
use crate::metrics::{Metrics, Traffic};
use crate::proxy::{receive_proxy_request, Request};
#[cfg(any(windows, test))]
use crate::proxy::DesktopReserve;
#[cfg(any(target_os = "android", all(test, unix)))]
use crate::proxy::AndroidHttpsReserve;
#[cfg(any(windows, target_os = "android", test))]
use crate::proxy::ReserveStream;
use garlic_state::StateError;
use garlic_trusttunnel::{H2Session, H3Session, H3Tunnel, Tunnel};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer},
    RootCertStore,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Mutex, Semaphore},
};

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

#[derive(Clone)]
enum Session {
    H2(H2Session),
    H3(H3Session),
}
enum Channel {
    H2(Tunnel),
    H3(H3Tunnel),
    #[cfg(any(windows, target_os = "android", test))]
    PersonalHttps(ReserveStream),
}

#[cfg(any(windows, target_os = "android", test))]
enum PersonalReserve {
    #[cfg(any(windows, test))]
    Desktop(Arc<DesktopReserve>),
    #[cfg(any(target_os = "android", all(test, unix)))]
    Android(Arc<AndroidHttpsReserve>),
}

#[cfg(any(windows, target_os = "android", test))]
impl PersonalReserve {
    async fn open(&self, dest: &str) -> Result<ReserveStream, StateError> {
        match self {
            #[cfg(any(windows, test))]
            Self::Desktop(reserve) => reserve.open(dest).await,
            #[cfg(any(target_os = "android", all(test, unix)))]
            Self::Android(reserve) => reserve.open(dest).await,
        }
    }
}

struct Routes {
    ordinary: Option<Arc<Endpoint>>,
    metrics: Metrics,
    traffic: Traffic,
    #[cfg(any(windows, target_os = "android", test))]
    reserve: Option<PersonalReserve>,
}

impl Routes {
    #[cfg(any(windows, target_os = "android"))]
    async fn check_ordinary(&self, misses: &mut u8) -> Result<(), StateError> {
        let Some(endpoint) = self.ordinary.as_ref().filter(|_| self.reserve.is_none()) else { return Ok(()); };
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            match endpoint.session().await? {
                Session::H2(session) => session.check().await,
                Session::H3(session) => session.check().await,
            }
        }).await.unwrap_or_else(|error| Err(error.into()));
        match result {
            Ok(()) => { *misses = 0; Ok(()) }
            Err(error) => {
                *misses = misses.saturating_add(1);
                let code = crate::journal::failure_code(&error);
                crate::journal::connection("transport_probe_failed", json!({
                    "code":code,"consecutive":*misses,"host":endpoint.host,
                }));
                if *misses < 3 { return Ok(()); }
                if code == "trust_access_recheck" { return Err(error); }
                if !garlic_trusttunnel::transport_unavailable(error.as_ref()) { return Err(error); }
                Err(io::Error::new(io::ErrorKind::TimedOut, "TrustTunnel health check failed").into())
            }
        }
    }

    fn ordinary_only(endpoint: Arc<Endpoint>) -> Self {
        Self {
            ordinary: Some(endpoint),
            metrics: Metrics::default(),
            traffic: Traffic::default(),
            #[cfg(any(windows, target_os = "android", test))]
            reserve: None,
        }
    }

    #[cfg(any(windows, test))]
    pub(super) fn with_reserve(
        ordinary: Option<Arc<Endpoint>>,
        reserve: Arc<DesktopReserve>,
    ) -> Self {
        Self { ordinary, metrics: Metrics::default(), traffic: Traffic::default(), reserve: Some(PersonalReserve::Desktop(reserve)) }
    }

    #[cfg(any(target_os = "android", all(test, unix)))]
    fn with_android(ordinary: Option<Arc<Endpoint>>, reserve: Arc<AndroidHttpsReserve>) -> Self {
        Self { ordinary, metrics: Metrics::default(), traffic: Traffic::default(), reserve: Some(PersonalReserve::Android(reserve)) }
    }

    async fn open_tcp(&self, dest: &str) -> Result<Channel, StateError> {
        if let Some(primary) = &self.ordinary {
            let attempt = async {
                match primary.session().await? {
                    Session::H2(s) => s.open_tcp(dest).await.map(Channel::H2),
                    Session::H3(s) => s.open_tcp(dest).await.map(Channel::H3),
                }
            }.await;
            #[cfg(any(windows, target_os = "android", test))]
            if self.reserve.is_some() {
                match attempt {
                    Ok(channel) => return Ok(channel),
                    Err(error) if !garlic_trusttunnel::transport_unavailable(error.as_ref()) => return Err(error),
                    Err(_) => {} // An independent pinned credential is required below.
                }
            } else {
                return attempt;
            }
            #[cfg(not(any(windows, target_os = "android", test)))]
            return attempt;
        }
        #[cfg(any(windows, target_os = "android", test))]
        if let Some(reserve) = &self.reserve {
            return reserve.open(dest).await.map(Channel::PersonalHttps);
        }
        Err("no authenticated TrustTunnel route is available".into())
    }
}

struct Endpoint {
    http3: bool,
    host: String,
    addresses: Vec<SocketAddr>,
    roots: RootCertStore,
    creds: Credentials,
    current: Mutex<Option<Session>>,
}

impl Endpoint {
    async fn session(&self) -> Result<Session, StateError> {
        let mut current = self.current.lock().await;
        if let Some(session) = current.as_ref() {
            let closed = match session {
                Session::H2(s) => s.is_closed(),
                Session::H3(s) => s.is_closed(),
            };
            if !closed {
                return Ok(session.clone());
            }
        }
        let session = if self.http3 {
            Session::H3(
                H3Session::connect_to(
                    &self.host,
                    &self.addresses,
                    self.roots.clone(),
                    &self.creds.username,
                    &self.creds.password,
                )
                .await?,
            )
        } else {
            Session::H2(
                H2Session::connect_to(
                    &self.host,
                    &self.addresses,
                    self.roots.clone(),
                    &self.creds.username,
                    &self.creds.password,
                )
                .await?,
            )
        };
        *current = Some(session.clone());
        Ok(session)
    }
}

#[cfg(windows)]
mod managed;

pub(super) fn run(args: &[&str]) -> Result<Value, StateError> {
    #[cfg(windows)]
    match args {
        ["dev-install", path] => return DesktopReserve::install(&crate::settings::Settings::locate()?, std::path::Path::new(path)),
        [scope @ ("dev" | "dev-proxy")] => return managed::dev(scope.ends_with("-proxy")),
        [scope @ ("native" | "native-proxy" | "desktop" | "desktop-proxy"), tail @ ..]
            if tail.is_empty() || tail == ["ru"] =>
        {
            return managed::desktop(scope.ends_with("-proxy"), !tail.is_empty(), scope.starts_with("desktop"));
        }
        _ => {}
    }
    let (http3, args) = match args {
        ["--http3", rest @ ..] => (true, rest),
        _ => (false, args),
    };
    let system = matches!(args, ["vpn", _, "--credentials-stdin"]);
    let (endpoint, listen) = match args {
        ["check", url, "--credentials-stdin"] => (*url,None),
        #[cfg(windows)]
        ["vpn", url, "--credentials-stdin"] => (*url,Some(SocketAddr::from(([127,0,0,1],0)))),
        ["proxy", url, "--bind", address, "--credentials-stdin"] => {
            let address: SocketAddr = address.parse()?;
            if !address.ip().is_loopback() {return Err("TrustTunnel local proxy requires a loopback address".into())}
            (*url,Some(address))
        }
        _ => return Err("usage: trusttunnel [--http3] check HTTPS_URL --credentials-stdin | trusttunnel [--http3] proxy HTTPS_URL --bind LOCAL_ADDRESS --credentials-stdin".into()),
    };
    let url = url::Url::parse(endpoint)?;
    if url.scheme() != "https"
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("expected TrustTunnel HTTPS origin".into());
    }
    let host = url
        .host_str()
        .ok_or("missing endpoint hostname")?
        .trim_matches(['[', ']']);
    let creds: Credentials = serde_json::from_str(&crate::input()?)?;
    let roots = if let Some(path) = std::env::var_os("GARLIC_TRUSTTUNNEL_CA_CERT") {
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(path)? {
            roots.add(cert?)?
        }
        roots
    } else {
        RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned())
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let port = url.port_or_known_default().ok_or("missing port")?;
            let addresses: Vec<_> = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::net::lookup_host((host, port)),
            )
            .await??
            .filter(|a| !system || a.is_ipv4())
            .collect();
            if addresses.is_empty() {
                return Err("no routable TrustTunnel endpoint".into());
            }
            let endpoint = Arc::new(Endpoint {
                http3,
                host: host.to_owned(),
                addresses,
                roots,
                creds,
                current: Mutex::new(None),
            });
            match endpoint.session().await? {
                Session::H2(s) => s.check().await?,
                Session::H3(s) => s.check().await?,
            }
            let Some(address) = listen else {
                return Ok(json!({"ok":true,"transport":if http3 {"h3"} else {"h2"}}));
            };
            let listener = TcpListener::bind(address).await?;
            #[cfg(windows)]
            if system {
                // _check is public on the reference server. Verify a protected channel
                // before changing any host routes.
                match endpoint.session().await? {
                    Session::H2(s) => {
                        drop(s.open_udp().await?);
                    }
                    Session::H3(s) => {
                        drop(s.open_udp().await?);
                    }
                }
                let bypass = endpoint
                    .addresses
                    .iter()
                    .filter_map(|addr| match addr.ip() {
                        std::net::IpAddr::V4(ip) => Some(ip),
                        _ => None,
                    })
                    .collect();
                let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let signal = stop.clone();
                ctrlc::set_handler(move || {
                    signal.store(true, std::sync::atomic::Ordering::Release)
                })?;
                let tunnel =
                    crate::tunnel::windows(listener.local_addr()?, bypass, Default::default())?;
                let mut serving = tokio::spawn(serve(listener, endpoint));
                while tunnel.active()
                    && !serving.is_finished()
                    && !stop.load(std::sync::atomic::Ordering::Acquire)
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                let result = if serving.is_finished() {
                    (&mut serving).await?
                } else {
                    serving.abort();
                    Ok(())
                };
                tunnel.shutdown()?;
                result?;
                return Ok(json!({"stopped":true}));
            }
            serve(listener, endpoint).await?;
            Ok(Value::Null)
        })
}

async fn serve(listener: TcpListener, endpoint: Arc<Endpoint>) -> Result<(), StateError> {
    serve_routes(listener, Arc::new(Routes::ordinary_only(endpoint))).await
}

async fn serve_routes(listener: TcpListener, routes: Arc<Routes>) -> Result<(), StateError> {
    let slots = Arc::new(Semaphore::new(128));
    loop {
        let permit = slots.clone().acquire_owned().await?;
        let (socket, _) = listener.accept().await?;
        let routes = routes.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = serve_stream(socket, routes).await;
        });
    }
}

async fn serve_stream(socket: TcpStream, routes: Arc<Routes>) -> Result<(), StateError> {
    let mut local = socket.into_std()?;
    let (local, request) = tokio::task::spawn_blocking(move || -> Result<_, StateError> {
        local.set_nonblocking(false)?;
        local.set_read_timeout(Some(Duration::from_secs(8)))?;
        local.set_write_timeout(Some(Duration::from_secs(8)))?;
        let request = receive_proxy_request(&mut local,true)?;
        local.set_nonblocking(true)?;
        Ok((local, request))
    })
    .await??;
    let mut local = TcpStream::from_std(local)?;
    if let Request::Udp(peer) = request {
        if let Some(primary) = &routes.ordinary {
            return socks_udp::associate(local, primary.clone(), peer).await;
        }
        // No anonymous or direct UDP when an authenticated TCP-only reserve is active.
        local.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        return Err("UDP requires an ordinary TrustTunnel connection".into());
    }
    let Request::Connect(dest, socks) = request else {
        local
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    };
    let _active = routes.metrics.begin();
    let tunnel = match routes.open_tcp(&dest).await {
        Ok(tunnel) => tunnel,
        Err(e) => {
            let code = crate::journal::failure_code(&e);
            routes.metrics.stream_failed(code);
            crate::journal::connection("flow_open_failed",json!({"code":code}));
            let refused: &[u8] = if socks {
                &[5, 1, 0, 1, 0, 0, 0, 0, 0, 0]
            } else {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n"
            };
            local.write_all(refused).await?;
            return Err(e);
        }
    };
    #[cfg(target_os = "android")]
    crate::android_meter::set_protocol(match &tunnel {
        Channel::H2(_) => "TrustTunnel · HTTP/2",
        Channel::H3(_) => "TrustTunnel · HTTP/3",
        Channel::PersonalHttps(_) => "Dev · HTTPS",
    });
    let accepted: &[u8] = if socks {
        &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]
    } else {
        b"HTTP/1.1 200 Connection Established\r\n\r\n"
    };
    local.write_all(accepted).await?;
    let mut tunnel = match tunnel {
        Channel::H2(tunnel) => tunnel,
        Channel::H3(tunnel) => return tunnel.relay(&mut local).await,
        #[cfg(any(windows, target_os = "android", test))]
        Channel::PersonalHttps(mut tunnel) => {
            let (tx, rx) = tokio::io::copy_bidirectional(&mut local, &mut tunnel).await?;
            routes.record_bytes(tx, rx);
            return Ok(());
        }
    };
    match tokio::io::copy_bidirectional(&mut local, &mut tunnel).await {
        Err(e) if e.kind() != io::ErrorKind::ConnectionReset => {
            let code = crate::journal::reason(&e.to_string());
            routes.metrics.stream_failed(code);
            crate::journal::connection("flow_relay_failed",json!({"code":code}));
            Err(e.into())
        }
        Ok((tx, rx)) => {
            routes.record_bytes(tx, rx);
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Routes {
    fn record_bytes(&self, tx: u64, rx: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        self.traffic.tx.fetch_add(tx, Relaxed);
        self.traffic.rx.fetch_add(rx, Relaxed);
    }
}
#[cfg(test)]
pub(crate) async fn test_desktop_fallback(
    reserve: Arc<DesktopReserve>,
    daemon: SocketAddr,
    ca: &[u8],
    dest: &str,
    gate_file: std::path::PathBuf,
) -> Result<(), StateError> {
    use tokio::io::AsyncReadExt;
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca.to_owned()))?;
    let good_session = std::env::var("GARLIC_TEST_HTTPS_RESERVE_ORDINARY_SESSION")?;
    let good_lease = std::env::var("GARLIC_TEST_HTTPS_RESERVE_ORDINARY_LEASE")?;
    let endpoint = |address, authorized| Arc::new(Endpoint {
        http3: false,
        host: "127.0.0.1".into(),
        addresses: vec![address],
        roots: roots.clone(),
        creds: Credentials {
            username: good_lease.clone(),
            password: if authorized { good_session.clone() } else { "intentionally-unauthorized".into() },
        },
        current: Mutex::new(None),
    });
    assert_eq!(reserve.startup_host().await?, "fixture-only");
    let healthy = Routes::with_reserve(Some(endpoint(daemon, true)), reserve.clone());
    assert!(matches!(healthy.open_tcp(dest).await?, Channel::H2(_)));
    assert!(healthy.open_tcp("192.0.2.1:443").await.is_err(), "never route around primary CONNECT denial");

    let denied = Routes::with_reserve(Some(endpoint(daemon, false)), reserve.clone());
    assert!(denied.open_tcp(dest).await.is_err(), "never route around primary authentication rejection");

    let unused = TcpListener::bind(("127.0.0.1", 0)).await?;
    let dead = unused.local_addr()?;
    drop(unused);
    let routes = Routes::with_reserve(Some(endpoint(dead, true)), reserve.clone());
    assert!(matches!(routes.open_tcp(dest).await?, Channel::PersonalHttps(_)));

    // Use the exact local desktop listener for reserve-only startup.
    let listener = TcpListener::bind(("127.0.0.1",0)).await?;
    let proxy = listener.local_addr()?;
    let task = tokio::spawn(serve_routes(listener, Arc::new(Routes::with_reserve(None, reserve))));
    let mut echo = TcpStream::connect(proxy).await?;
    echo.write_all(format!("CONNECT {dest} HTTP/1.1\r\nHost: {dest}\r\n\r\n").as_bytes()).await?;
    let success = b"HTTP/1.1 200 Connection Established\r\n\r\n";
    let mut result = vec![0; success.len()];
    echo.read_exact(&mut result).await?;
    assert_eq!(result,success);
    echo.write_all(b"checkme!").await?;
    let mut returned = [0; 8];
    echo.read_exact(&mut returned).await?;
    assert_eq!(&returned, b"checkme!");

    let mut udp = TcpStream::connect(proxy).await?;
    udp.write_all(&[5, 1, 0]).await?;
    assert_eq!(udp.read_u16().await?, 0x0500);
    udp.write_all(&[5,3,0,1,0,0,0,0,0,0]).await?;
    assert_eq!(udp.read_u16().await?, 0x0507);

    // Removal of the specific address also revokes a live local stream.
    std::fs::write(gate_file, br#"{"enabled":true,"connections":[]}"#)?;
    assert_eq!(tokio::time::timeout(Duration::from_secs(2), echo.read(&mut returned)).await??, 0);
    task.abort();
    Ok(())
}

#[cfg(all(test, unix))]
pub(crate) async fn test_android_reserve(
    reserve: Arc<AndroidHttpsReserve>,
    dest: &str,
    approval: &std::path::Path,
) -> Result<(), StateError> {
    use tokio::io::AsyncReadExt;
    reserve.confirm().await?;
    let routes = Routes::with_android(None, reserve);
    let Channel::PersonalHttps(mut protected) = routes.open_tcp(dest).await? else {
        unreachable!("approved Android reserve did not provide its protected route");
    };
    protected.write_all(b"protected android echo").await?;
    let mut buf = [0; 22];
    protected.read_exact(&mut buf).await?;
    assert_eq!(&buf, b"protected android echo");
    std::fs::write(approval, b"different approval cancels running reserve")?;
    assert_eq!(tokio::time::timeout(Duration::from_secs(2), protected.read(&mut buf)).await??, 0);
    assert!(routes.open_tcp(dest).await.is_err());
    Ok(())
}

#[cfg(target_os = "android")]
pub(crate) mod mobile;
