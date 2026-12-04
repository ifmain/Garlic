pub mod packet;

use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use http_body_util::Empty;
use hyper::{client::conn::http2, header, http::uri::Authority, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use std::{io, sync::Arc, time::Duration};
use tokio::{net::TcpStream, task::AbortHandle, time::timeout};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Tunnel = TokioIo<hyper::upgrade::Upgraded>;

/// To select an independently authenticated alternative, the caller must
/// distinguish an unreachable transport from a certificate, authorization or
/// CONNECT refusal. In particular no HTTP response status is an outage.
pub fn transport_unavailable(error: &(dyn std::error::Error + 'static)) -> bool {
    use io::ErrorKind::*;
    let mut cause = Some(error);
    while let Some(err) = cause {
        if err.is::<tokio::time::error::Elapsed>() {
            return true;
        }
        if let Some(http) = err.downcast_ref::<hyper::Error>() {
            if http.is_closed() || http.is_shutdown() || http.is_incomplete_message() {
                return true;
            }
        }
        if let Some(io) = err.downcast_ref::<io::Error>() {
            return matches!(io.kind(), ConnectionRefused | ConnectionReset | ConnectionAborted |
                NotConnected | BrokenPipe | TimedOut | HostUnreachable | NetworkUnreachable);
        }
        cause = err.source();
    }
    false
}
const TIMEOUT: Duration = Duration::from_secs(10);

mod h3_session;
pub use h3_session::{H3Session, H3Tunnel};

fn authorization(username: &str, password: &str) -> Result<header::HeaderValue, Error> {
    if username.is_empty() || username.contains(':') || password.is_empty() {
        return Err("invalid TrustTunnel credentials".into());
    }
    let mut auth = header::HeaderValue::try_from(format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    ))?;
    auth.set_sensitive(true);
    Ok(auth)
}

/// One verified TLS connection. Independent CONNECT requests share the HTTP/2 session.
#[derive(Clone)]
pub struct H2Session {
    requests: http2::SendRequest<Empty<Bytes>>,
    auth: header::HeaderValue,
    connection: AbortHandle,
}

impl H2Session {
    pub async fn connect(
        host: &str,
        port: u16,
        roots: rustls::RootCertStore,
        username: &str,
        password: &str,
    ) -> Result<Self, Error> {
        let addresses: Vec<_> = timeout(TIMEOUT, tokio::net::lookup_host((host, port)))
            .await??
            .collect();
        Self::connect_to(host, &addresses, roots, username, password).await
    }

    pub async fn connect_to(
        host: &str,
        addresses: &[std::net::SocketAddr],
        roots: rustls::RootCertStore,
        username: &str,
        password: &str,
    ) -> Result<Self, Error> {
        let auth = authorization(username, password)?;
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let name = rustls::pki_types::ServerName::try_from(host.to_owned())?;
        let (requests, connection) = timeout(TIMEOUT, async {
            let socket = TcpStream::connect(addresses).await?;
            socket.set_nodelay(true)?;
            let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(name, socket)
                .await?;
            if tls.get_ref().1.alpn_protocol() != Some(b"h2".as_slice()) {
                return Err::<_, Error>("TrustTunnel endpoint did not negotiate h2".into());
            }
            Ok(http2::Builder::new(TokioExecutor::new())
                .timer(TokioTimer::new())
                .keep_alive_interval(Duration::from_secs(8))
                .keep_alive_timeout(Duration::from_secs(5))
                .keep_alive_while_idle(true)
                .handshake(TokioIo::new(tls))
                .await?)
        })
        .await??;
        let connection = tokio::spawn(connection).abort_handle();
        Ok(Self {
            requests,
            auth,
            connection,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.requests.is_closed() || self.connection.is_finished()
    }

    async fn request(
        &self,
        authority: Authority,
        app: &str,
    ) -> Result<Response<hyper::body::Incoming>, Error> {
        let request = Request::connect(authority)
            .version(hyper::Version::HTTP_2)
            .header(
                header::USER_AGENT,
                format!("{} {app}", std::env::consts::OS),
            )
            .header(header::PROXY_AUTHORIZATION, self.auth.clone())
            .body(Empty::new())?;
        let response = timeout(TIMEOUT, async {
            let mut handle = self.requests.clone();
            handle.ready().await?;
            handle.send_request(request).await
        })
        .await??;
        if response.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            self.connection.abort();
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "TrustTunnel authentication rejected",
            )
            .into());
        }
        if response.status() != StatusCode::OK {
            return Err(format!("TrustTunnel CONNECT returned {}", response.status()).into());
        }
        Ok(response)
    }

    pub async fn open_tcp(&self, destination: &str) -> Result<Tunnel, Error> {
        let authority = crate::destination(destination)?;
        self.open_stream(authority, "Garlic").await
    }

    pub async fn open_udp(&self) -> Result<Tunnel, Error> {
        self.open_stream(Authority::from_static("_udp2"), "_udp2")
            .await
    }

    pub async fn open_icmp(&self) -> Result<Tunnel, Error> {
        self.open_stream(Authority::from_static("_icmp"), "_icmp")
            .await
    }

    async fn open_stream(&self, authority: Authority, app: &str) -> Result<Tunnel, Error> {
        let response = self.request(authority, app).await?;
        Ok(TokioIo::new(hyper::upgrade::on(response).await?))
    }

    pub async fn check(&self) -> Result<(), Error> {
        self.request(Authority::from_static("_check"), "Garlic")
            .await?;
        Ok(())
    }
}

fn destination(destination: &str) -> Result<Authority, Error> {
    let authority: Authority = destination.parse()?;
    if authority.port_u16().unwrap_or(0) == 0 || destination.contains('@') {
        return Err("TrustTunnel destination requires host and port".into());
    }
    Ok(authority)
}
