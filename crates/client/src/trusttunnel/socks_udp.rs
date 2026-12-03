use super::*;
use garlic_trusttunnel::packet::UdpPacket;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
};

fn unpack(data: &[u8]) -> Option<(SocketAddr, &[u8])> {
    if data.get(..3)? != [0, 0, 0] {
        return None;
    }
    let (ip, n) = match data.get(3)? {
        1 => (
            IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(data.get(4..8)?).ok()?)),
            8,
        ),
        4 => (
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(data.get(4..20)?).ok()?)),
            20,
        ),
        _ => return None,
    };
    Some((
        SocketAddr::new(ip, u16::from_be_bytes(data.get(n..n + 2)?.try_into().ok()?)),
        data.get(n + 2..)?,
    ))
}
fn header(addr: SocketAddr) -> Vec<u8> {
    let mut bytes = vec![0, 0, 0];
    match addr.ip() {
        IpAddr::V4(ip) => {
            bytes.push(1);
            bytes.extend(ip.octets());
        }
        IpAddr::V6(ip) => {
            bytes.push(4);
            bytes.extend(ip.octets());
        }
    }
    bytes.extend(addr.port().to_be_bytes());
    bytes
}
pub(super) async fn associate(
    mut control: TcpStream,
    endpoint: Arc<Endpoint>,
    requested: SocketAddr,
) -> Result<(), StateError> {
    let ip = control.peer_addr()?.ip();
    if !ip.is_loopback() || !(requested.ip().is_unspecified() || requested.ip() == ip) {
        return Err("invalid SOCKS UDP peer".into());
    }
    let socket = UdpSocket::bind(SocketAddr::new(control.local_addr()?.ip(), 0)).await?;
    let Session::H2(session) = endpoint.session().await? else {
        return Err("SOCKS UDP requires HTTP/2".into());
    };
    let (mut input, mut output) = tokio::io::split(session.open_udp().await?);
    let mut response = header(socket.local_addr()?);
    response[0] = 5;
    control.write_all(&response).await?;
    let relay = async {
        let mut buffer = vec![0; 65535];
        let peer = loop {
            let (len, peer) = socket.recv_from(&mut buffer).await?;
            if peer.ip() != ip || (requested.port() != 0 && requested.port() != peer.port()) {
                continue;
            }
            let Some((destination, payload)) = unpack(&buffer[..len]) else {
                continue;
            };
            socket.connect(peer).await?;
            UdpPacket {
                source: peer,
                destination,
                payload: payload.into(),
            }
            .send(&mut output, "Garlic")
            .await?;
            break peer;
        };
        let send = async {
            loop {
                let len = socket.recv(&mut buffer).await?;
                if let Some((destination, payload)) = unpack(&buffer[..len]) {
                    UdpPacket {
                        source: peer,
                        destination,
                        payload: payload.into(),
                    }
                    .send(&mut output, "Garlic")
                    .await?;
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), StateError>(())
        };
        let recv = async {
            loop {
                let packet = UdpPacket::receive(&mut input).await?;
                if packet.destination == peer {
                    let mut data = header(packet.source);
                    data.extend(packet.payload);
                    socket.send(&data).await?;
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), StateError>(())
        };
        tokio::select! {result=send=>result,result=recv=>result}
    };
    let mut byte = [0];
    tokio::select! {result=relay=>result,_=control.read(&mut byte)=>Ok(())}
}
