//! TrustTunnel packet stream formats shared by HTTP/2 and HTTP/3.
//! Run each reader/writer to completion; discard its stream after an I/O error
//! or cancellation partway through a frame.
use std::{
    io::{self, ErrorKind},
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const UDP_RESPONSE_HEADER: usize = 36;
const UDP_REQUEST_HEADER: usize = UDP_RESPONSE_HEADER + 1;
const MAX_UDP_PAYLOAD: usize = 65536 - 20 - 8;

fn ip_field(ip: IpAddr) -> io::Result<[u8; 16]> {
    match ip {
        IpAddr::V4(ip) => {
            let mut field = [0; 16];
            field[12..].copy_from_slice(&ip.octets());
            Ok(field)
        }
        IpAddr::V6(ip) if ip.octets()[..12] == [0; 12] => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "this IPv6 address aliases IPv4 in the TrustTunnel wire format",
        )),
        IpAddr::V6(ip) => Ok(ip.octets()),
    }
}

fn parse_ip(field: [u8; 16]) -> IpAddr {
    if field[..12] == [0; 12] {
        IpAddr::V4(Ipv4Addr::new(field[12], field[13], field[14], field[15]))
    } else {
        IpAddr::from(field)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct UdpPacket {
    pub source: SocketAddr,
    pub destination: SocketAddr,
    pub payload: Vec<u8>,
}

impl UdpPacket {
    pub async fn send(&self, out: &mut (impl AsyncWrite + Unpin), app: &str) -> io::Result<()> {
        let app_len = u8::try_from(app.len()).map_err(|_| {
            io::Error::new(ErrorKind::InvalidInput, "UDP app name exceeds 255 bytes")
        })?;
        // The reference endpoint checks the entire request length against this limit.
        if self.payload.len() > MAX_UDP_PAYLOAD - 2 * (UDP_REQUEST_HEADER + app.len()) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "UDP request exceeds endpoint limit",
            ));
        }
        let length = UDP_REQUEST_HEADER + app.len() + self.payload.len();
        let mut frame = Vec::with_capacity(length + 4);
        frame.extend_from_slice(&(length as u32).to_be_bytes());
        for address in [self.source, self.destination] {
            frame.extend_from_slice(&ip_field(address.ip())?);
            frame.extend_from_slice(&address.port().to_be_bytes());
        }
        frame.push(app_len);
        frame.extend_from_slice(app.as_bytes());
        frame.extend_from_slice(&self.payload);
        out.write_all(&frame).await
    }

    pub async fn receive(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        let length = input.read_u32().await? as usize;
        if !(UDP_RESPONSE_HEADER..=UDP_RESPONSE_HEADER + MAX_UDP_PAYLOAD).contains(&length) {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid UDP reply length",
            ));
        }
        let mut ip = [0; 16];
        input.read_exact(&mut ip).await?;
        let source = SocketAddr::new(parse_ip(ip), input.read_u16().await?);
        input.read_exact(&mut ip).await?;
        let destination = SocketAddr::new(parse_ip(ip), input.read_u16().await?);
        let mut payload = vec![0; length - UDP_RESPONSE_HEADER];
        input.read_exact(&mut payload).await?;
        Ok(Self {
            source,
            destination,
            payload,
        })
    }
}

pub struct EchoRequest {
    pub identifier: u16,
    pub destination: IpAddr,
    pub sequence: u16,
    pub ttl: u8,
    pub data_size: u16,
}

impl EchoRequest {
    pub async fn send(&self, out: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        let mut frame = [0; 23];
        frame[..2].copy_from_slice(&self.identifier.to_be_bytes());
        frame[2..18].copy_from_slice(&ip_field(self.destination)?);
        frame[18..20].copy_from_slice(&self.sequence.to_be_bytes());
        frame[20] = self.ttl;
        frame[21..].copy_from_slice(&self.data_size.to_be_bytes());
        out.write_all(&frame).await
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct EchoReply {
    pub identifier: u16,
    pub source: IpAddr,
    pub message_type: u8,
    pub code: u8,
    pub sequence: u16,
}

impl EchoReply {
    pub async fn receive(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        let identifier = input.read_u16().await?;
        let mut ip = [0; 16];
        input.read_exact(&mut ip).await?;
        Ok(Self {
            identifier,
            source: parse_ip(ip),
            message_type: input.read_u8().await?,
            code: input.read_u8().await?,
            sequence: input.read_u16().await?,
        })
    }
}
