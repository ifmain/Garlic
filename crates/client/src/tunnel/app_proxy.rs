use super::{app_owner, direct_proxy::Egress};
use garlic_state::StateError;
use ipstack::{IpStack, IpStackConfig, IpStackStream, IpStackUdpStream};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    task::JoinSet,
    time::{sleep, timeout},
};
use tun2proxy::CancellationToken;

#[derive(Default)]
pub(crate) struct Applications(BTreeSet<String>);

impl Applications {
    pub(crate) fn load(proxy_only: bool) -> Result<Self, StateError> {
        if !proxy_only {
            return Ok(Self::default());
        }
        let Some(raw) = std::env::var_os("GARLIC_PROXY_APP_RULES") else {
            return Ok(Self::default());
        };
        let raw = raw
            .to_str()
            .ok_or("invalid Windows application rule encoding")?;
        let rules: BTreeMap<String, String> = serde_json::from_str(raw)?;
        if rules.len() > 32 {
            return Err("too many Windows application rules".into());
        }
        Ok(Self(
            rules
                .into_iter()
                .filter(|(_, rule)| rule == "vpn")
                .map(|(path, _)| app_owner::path_key(&path))
                .collect(),
        ))
    }

    pub(crate) fn enabled(&self) -> bool {
        !self.0.is_empty()
    }

    fn selects(&self, path: &str) -> bool {
        self.0.contains(&app_owner::path_key(path))
    }

    async fn routed(
        &self,
        local: SocketAddr,
        remote: SocketAddr,
        udp: bool,
    ) -> Result<bool, StateError> {
        for attempt in 0..3 {
            if attempt != 0 {
                sleep(Duration::from_millis(12)).await;
            }
            let owner = tokio::task::spawn_blocking(move || {
                app_owner::owner(local, remote, udp)?
                    .map(app_owner::executable)
                    .transpose()
            })
            .await??;
            if let Some(path) = owner {
                return Ok(self.selects(&path));
            }
        }
        // Never send an unidentified application through the tunnel or straight to the network.
        Err("Windows did not identify this connection's process".into())
    }
}

pub(super) async fn run(
    device: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    proxy: SocketAddr,
    egress: Arc<Egress>,
    rules: Applications,
    cancel: CancellationToken,
) -> Result<(), StateError> {
    let mut config = IpStackConfig::default();
    config.mtu(1500)?;
    config.udp_timeout(Duration::from_secs(60));
    let mut stack = IpStack::new(config, device);
    let mut tasks = JoinSet::new();
    let rules = Arc::new(rules);
    let mut reported_error = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            finished = tasks.join_next(), if !tasks.is_empty() => {
                if let Some(Ok(Err(error))) = finished {
                    if !reported_error {
                        eprintln!("Windows application route: {error}");
                        reported_error = true;
                    }
                }
            },
            incoming = stack.accept() => {
                let stream = incoming?;
                if tasks.len() >= 512 { continue; }
                let egress = egress.clone();
                let rules = rules.clone();
                tasks.spawn(async move { route(stream, proxy, &egress, &rules).await });
            }
        }
    }
}

async fn route(
    stream: IpStackStream,
    proxy: SocketAddr,
    egress: &Egress,
    rules: &Applications,
) -> Result<(), StateError> {
    match stream {
        IpStackStream::Tcp(mut tcp) => {
            let remote = tcp.peer_addr();
            let via_garlic = rules.routed(tcp.local_addr(), remote, false).await?;
            let mut socket = timeout(
                Duration::from_secs(10),
                tcp_outbound(via_garlic, proxy, remote, egress),
            )
            .await??;
            tokio::io::copy_bidirectional(&mut tcp, &mut socket).await?;
        }
        IpStackStream::Udp(udp) => {
            let remote = udp.peer_addr();
            if rules.routed(udp.local_addr(), remote, true).await? {
                // Older Garlic exits support TCP only. A refused UDP association
                // stays refused so QUIC can retry over TCP instead of escaping.
                let (control, relay) = timeout(
                    Duration::from_secs(10),
                    socks(proxy, 3, SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)),
                )
                .await??;
                let relay = if relay.ip().is_unspecified() {
                    SocketAddr::new(proxy.ip(), relay.port())
                } else {
                    relay
                };
                if !relay.ip().is_loopback() {
                    return Err("SOCKS relay is not local".into());
                }
                let socket = UdpSocket::bind(SocketAddr::new(proxy.ip(), 0)).await?;
                socket.connect(relay).await?;
                tokio::select! {
                    result = udp_copy(udp, socket, Some(remote)) => result?,
                    _ = control.readable() => (),
                }
            } else {
                udp_copy(udp, egress.udp(remote).await?, None).await?;
            }
        }
        _ => (),
    }
    Ok(())
}

async fn tcp_outbound(
    via_garlic: bool,
    proxy: SocketAddr,
    remote: SocketAddr,
    egress: &Egress,
) -> Result<TcpStream, StateError> {
    if via_garlic {
        Ok(socks(proxy, 1, remote).await?.0)
    } else {
        Ok(egress.tcp(remote).await?)
    }
}

fn append_address(buf: &mut Vec<u8>, addr: SocketAddr) {
    match addr.ip() {
        IpAddr::V4(ip) => {
            buf.push(1);
            buf.extend(ip.octets());
        }
        IpAddr::V6(ip) => {
            buf.push(4);
            buf.extend(ip.octets());
        }
    }
    buf.extend(addr.port().to_be_bytes());
}

fn decode_address(buf: &[u8]) -> Option<(SocketAddr, usize)> {
    let (ip, len) = match buf.first()? {
        1 => (
            IpAddr::from(Ipv4Addr::from(<[u8; 4]>::try_from(buf.get(1..5)?).ok()?)),
            5,
        ),
        4 => (
            IpAddr::from(Ipv6Addr::from(<[u8; 16]>::try_from(buf.get(1..17)?).ok()?)),
            17,
        ),
        _ => return None,
    };
    Some((
        SocketAddr::new(
            ip,
            u16::from_be_bytes(buf.get(len..len + 2)?.try_into().ok()?),
        ),
        len + 2,
    ))
}

async fn socks(
    proxy: SocketAddr,
    command: u8,
    target: SocketAddr,
) -> Result<(TcpStream, SocketAddr), StateError> {
    let mut socket = TcpStream::connect(proxy).await?;
    socket.write_all(&[5, 1, 0]).await?;
    let mut auth = [0; 2];
    socket.read_exact(&mut auth).await?;
    if auth != [5, 0] {
        return Err("local Garlic proxy refused SOCKS negotiation".into());
    }
    let mut request = vec![5, command, 0];
    append_address(&mut request, target);
    socket.write_all(&request).await?;
    let mut response = [0; 4];
    socket.read_exact(&mut response).await?;
    if response[..3] != [5, 0, 0] {
        return Err("local Garlic proxy refused this flow".into());
    }
    let mut addr = vec![
        response[3];
        match response[3] {
            1 => 7,
            4 => 19,
            _ => return Err("invalid SOCKS address type".into()),
        }
    ];
    socket.read_exact(&mut addr[1..]).await?;
    let (relay, _) = decode_address(&addr).ok_or("invalid SOCKS relay address")?;
    Ok((socket, relay))
}

async fn udp_copy(
    udp: IpStackUdpStream,
    socket: UdpSocket,
    destination: Option<SocketAddr>,
) -> io::Result<()> {
    let (mut client_read, mut client_write) = tokio::io::split(udp);
    let outgoing = async {
        let mut data = vec![0; 65_535];
        let mut frame = Vec::new();
        loop {
            let len = client_read.read(&mut data).await?;
            if len == 0 {
                return Ok(());
            }
            if let Some(target) = destination {
                frame.clear();
                frame.extend([0, 0, 0]);
                append_address(&mut frame, target);
                frame.extend(&data[..len]);
                socket.send(&frame).await?;
            } else {
                socket.send(&data[..len]).await?;
            }
        }
    };
    let incoming = async {
        let mut data = vec![0; 65_535];
        loop {
            let len = socket.recv(&mut data).await?;
            let payload = if let Some(target) = destination {
                if data[..len].get(..3) != Some(&[0, 0, 0]) {
                    continue;
                }
                let Some((source, offset)) = decode_address(&data[3..len]) else {
                    continue;
                };
                if source != target {
                    continue;
                }
                &data[3 + offset..len]
            } else {
                &data[..len]
            };
            // IpStackUdpStream writes a whole datagram in one operation.
            if client_write.write(payload).await? != payload.len() {
                return Err(io::Error::other("partial UDP datagram"));
            }
        }
    };
    tokio::select! { result = outgoing => result, result = incoming => result }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_path_rules_ignore_case_and_keep_other_apps_direct() {
        let filter = Applications([app_owner::path_key(r"C:\Codex\codex.exe")].into());
        assert!(filter.selects(r"\\?\c:\Codex\CODEX.exe"));
        assert!(!filter.selects(r"C:\Other\codex.exe"));
    }

    #[tokio::test]
    async fn owned_flow_can_select_garlic_or_connect_directly() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap();
        let origin = TcpStream::connect(target).await.unwrap();
        let (original_peer, _) = listener.accept().await.unwrap();
        let path = std::env::current_exe().unwrap();
        let selected = Applications([app_owner::path_key(path.to_str().unwrap())].into());
        assert!(selected
            .routed(origin.local_addr().unwrap(), target, false)
            .await
            .unwrap());
        assert!(!Applications::default()
            .routed(origin.local_addr().unwrap(), target, false)
            .await
            .unwrap());

        let mut index = 0;
        let ip = u32::from_ne_bytes([127, 0, 0, 1]);
        let result = unsafe {
            windows_sys::Win32::NetworkManagement::IpHelper::GetBestInterface(ip, &mut index)
        };
        assert_eq!(result, 0);
        let egress: Egress =
            serde_json::from_value(serde_json::json!({"ipv4":index, "dns":[]})).unwrap();
        let mut upstream = tcp_outbound(false, target, target, &egress).await.unwrap();
        let (mut client, _) = listener.accept().await.unwrap();
        upstream.write_all(b"direct").await.unwrap();
        let mut data = [0; 6];
        client.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"direct");
        drop(original_peer);
    }

    #[tokio::test]
    async fn a_tun_syn_for_a_selected_process_reaches_garlic() {
        use super::super::packet_tests::PacketDevice;
        use etherparse::PacketBuilder;
        use tokio::net::TcpListener;

        // A live Windows TCP row supplies the process identity to the synthetic TUN.
        let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = destination.local_addr().unwrap();
        let owner_socket = TcpStream::connect(target).await.unwrap();
        let other_end = destination.accept().await.unwrap();
        let source = owner_socket.local_addr().unwrap();
        let device = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let wire = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        device.connect(wire.local_addr().unwrap()).await.unwrap();
        wire.connect(device.local_addr().unwrap()).await.unwrap();

        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let policy = Applications(
            [app_owner::path_key(
                std::env::current_exe().unwrap().to_str().unwrap(),
            )]
            .into(),
        );
        let egress: Egress = serde_json::from_value(serde_json::json!({"dns":[]})).unwrap();
        let stop = CancellationToken::new();
        let runner = tokio::spawn(run(
            PacketDevice(device),
            proxy.local_addr().unwrap(),
            Arc::new(egress),
            policy,
            stop.clone(),
        ));

        let handshake = async {
            let loopback = Ipv4Addr::LOCALHOST.octets();
            let mut syn = Vec::new();
            PacketBuilder::ipv4(loopback, loopback, 64)
                .tcp(source.port(), target.port(), 10, 65535)
                .syn()
                .write(&mut syn, &[])
                .unwrap();
            wire.send(&syn).await.unwrap();
            let mut answer = [0; 1500];
            let n = wire.recv(&mut answer).await.unwrap();
            assert!(n >= 40 && answer[33] & 0x12 == 0x12);
            let ack = u32::from_be_bytes(answer[24..28].try_into().unwrap()).wrapping_add(1);
            let mut packet = Vec::new();
            PacketBuilder::ipv4(loopback, loopback, 64)
                .tcp(source.port(), target.port(), 11, 65535)
                .ack(ack)
                .write(&mut packet, &[])
                .unwrap();
            wire.send(&packet).await.unwrap();
            let (mut proxied, _) = proxy.accept().await.unwrap();
            let mut greeting = [0; 3];
            proxied.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            proxied.write_all(&[5, 0]).await.unwrap();
            let mut requested = [0; 10];
            proxied.read_exact(&mut requested).await.unwrap();
            assert_eq!(&requested[..3], &[5, 1, 0]);
            assert_eq!(decode_address(&requested[3..]).unwrap().0, target);
            proxied
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
        };
        let result = timeout(Duration::from_secs(5), handshake).await;
        stop.cancel();
        runner.await.unwrap().unwrap();
        result.expect("selected TUN flow should reach the SOCKS listener");
        drop(other_end);
    }

    #[tokio::test]
    async fn socks_connect_sends_the_selected_target() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 3];
            sock.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            sock.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 10];
            sock.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [5, 1, 0, 1, 192, 0, 2, 1, 1, 187]);
            sock.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
        });
        socks(addr, 1, "192.0.2.1:443".parse().unwrap())
            .await
            .unwrap();
        server.await.unwrap();
    }
}
