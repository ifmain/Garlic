use crate::proxy::{receive_request, Request};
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

pub(super) fn run(args: &[&str]) -> Result<Value, StateError> {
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
    let slots = Arc::new(Semaphore::new(128));
    loop {
        let permit = slots.clone().acquire_owned().await?;
        let (socket, _) = listener.accept().await?;
        let endpoint = endpoint.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = serve_stream(socket, endpoint).await;
        });
    }
}

async fn serve_stream(socket: TcpStream, endpoint: Arc<Endpoint>) -> Result<(), StateError> {
    let mut local = socket.into_std()?;
    let (local, request) = tokio::task::spawn_blocking(move || -> Result<_, StateError> {
        local.set_nonblocking(false)?;
        local.set_read_timeout(Some(Duration::from_secs(8)))?;
        local.set_write_timeout(Some(Duration::from_secs(8)))?;
        let request = receive_request(&mut local)?;
        local.set_nonblocking(true)?;
        Ok((local, request))
    })
    .await??;
    let mut local = TcpStream::from_std(local)?;
    let Request::Connect(dest, socks) = request else {
        local
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    };
    let tunnel = match async {
        match endpoint.session().await? {
            Session::H2(s) => s.open_tcp(&dest).await.map(Channel::H2),
            Session::H3(s) => s.open_tcp(&dest).await.map(Channel::H3),
        }
    }
    .await
    {
        Ok(tunnel) => tunnel,
        Err(e) => {
            let refused: &[u8] = if socks {
                &[5, 1, 0, 1, 0, 0, 0, 0, 0, 0]
            } else {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n"
            };
            local.write_all(refused).await?;
            return Err(e);
        }
    };
    let accepted: &[u8] = if socks {
        &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]
    } else {
        b"HTTP/1.1 200 Connection Established\r\n\r\n"
    };
    local.write_all(accepted).await?;
    let mut tunnel = match tunnel {
        Channel::H2(tunnel) => tunnel,
        Channel::H3(tunnel) => return tunnel.relay(&mut local).await,
    };
    match tokio::io::copy_bidirectional(&mut local, &mut tunnel).await {
        Err(e) if e.kind() != io::ErrorKind::ConnectionReset => Err(e.into()),
        _ => Ok(()),
    }
}
