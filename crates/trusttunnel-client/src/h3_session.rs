use super::{authorization, destination, Error, TIMEOUT};
use bytes::{Buf, Bytes};
use hyper::{header, http::uri::Authority, Request, StatusCode};
use quinn::{crypto::rustls::QuicClientConfig, Endpoint};
use std::{future::poll_fn, net::SocketAddr, sync::Arc};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    task::AbortHandle,
    time::timeout,
};

type Stream = h3::client::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>;

#[derive(Clone)]
pub struct H3Session {
    requests: h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    connection: quinn::Connection,
    driver: AbortHandle,
    auth: header::HeaderValue,
}

impl H3Session {
    pub async fn connect(
        host: &str,
        port: u16,
        roots: rustls::RootCertStore,
        user: &str,
        password: &str,
    ) -> Result<Self, Error> {
        let addresses: Vec<_> = timeout(TIMEOUT, tokio::net::lookup_host((host, port)))
            .await??
            .collect();
        Self::connect_to(host, &addresses, roots, user, password).await
    }

    pub async fn connect_to(
        host: &str,
        addresses: &[std::net::SocketAddr],
        roots: rustls::RootCertStore,
        user: &str,
        password: &str,
    ) -> Result<Self, Error> {
        let auth = authorization(user, password)?;
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
        let mut error: Error = "endpoint has no addresses".into();
        for &address in addresses {
            match timeout(
                TIMEOUT,
                Self::handshake(host, address, &config, auth.clone()),
            )
            .await
            {
                Ok(Ok(session)) => return Ok(session),
                Ok(Err(failure)) => error = failure,
                Err(expired) => error = expired.into(),
            }
        }
        Err(error)
    }

    async fn handshake(
        host: &str,
        address: SocketAddr,
        config: &quinn::ClientConfig,
        auth: header::HeaderValue,
    ) -> Result<Self, Error> {
        let bind = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let endpoint = Endpoint::client(bind.parse()?)?;
        let connection = endpoint
            .connect_with(config.clone(), address, host)?
            .await?;
        // Some peers discard FIN when it accompanies a trailing extension frame.
        let (mut driver, requests) = h3::client::builder()
            .send_grease(false)
            .build(h3_quinn::Connection::new(connection.clone()))
            .await?;
        let driver = tokio::spawn(async move {
            let _ = poll_fn(|cx| driver.poll_close(cx)).await;
        })
        .abort_handle();
        Ok(Self {
            requests,
            connection,
            driver,
            auth,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.connection.close_reason().is_some() || self.driver.is_finished()
    }

    async fn open(&self, authority: Authority, app: &str) -> Result<H3Tunnel, Error> {
        let req = Request::connect(authority)
            .header(
                header::USER_AGENT,
                format!("{} {app}", std::env::consts::OS),
            )
            .header(header::PROXY_AUTHORIZATION, self.auth.clone())
            .body(())?;
        let mut sender = self.requests.clone();
        let (status, stream) = timeout(TIMEOUT, async {
            let mut stream = sender.send_request(req).await?;
            let status = stream.recv_response().await?.status();
            Ok::<_, Error>((status, stream))
        })
        .await??;
        if status == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            self.connection
                .close(0u32.into(), b"authorization rejected");
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "TrustTunnel authentication rejected",
            )
            .into());
        }
        if status != StatusCode::OK {
            return Err(format!("TrustTunnel CONNECT returned {status}").into());
        }
        Ok(H3Tunnel(stream))
    }

    pub async fn check(&self) -> Result<(), Error> {
        let mut stream = self
            .open(Authority::from_static("_check"), "_check")
            .await?;
        stream.0.finish().await?;
        Ok(())
    }

    pub async fn open_tcp(&self, target: &str) -> Result<H3Tunnel, Error> {
        self.open(destination(target)?, "Garlic").await
    }
    pub async fn open_udp(&self) -> Result<H3Tunnel, Error> {
        self.open(Authority::from_static("_udp2"), "_udp2").await
    }
    pub async fn open_icmp(&self) -> Result<H3Tunnel, Error> {
        self.open(Authority::from_static("_icmp"), "_icmp").await
    }
}

pub struct H3Tunnel(Stream);
impl H3Tunnel {
    /// Each half sends FIN independently. Errors cancel the other direction.
    pub async fn relay(
        self,
        socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    ) -> Result<(), Error> {
        let (mut send, mut receive) = self.0.split();
        let (mut input, mut output) = tokio::io::split(socket);
        let upload = async {
            let mut buffer = vec![0; 16384];
            loop {
                let size = input.read(&mut buffer).await?;
                if size == 0 {
                    break;
                }
                send.send_data(Bytes::copy_from_slice(&buffer[..size]))
                    .await?;
            }
            // Terminate with a DATA frame so peers waiting for readable body data wake on FIN.
            send.send_data(Bytes::new()).await?;
            send.finish().await?;
            Ok::<_, Error>(())
        };
        let download = async {
            while let Some(mut data) = receive.recv_data().await? {
                while data.has_remaining() {
                    let chunk = data.chunk();
                    output.write_all(chunk).await?;
                    data.advance(chunk.len());
                }
            }
            output.shutdown().await?;
            Ok::<_, Error>(())
        };
        tokio::try_join!(upload, download)?;
        Ok(())
    }
}
