use garlic_trusttunnel::{
    packet::{EchoReply, EchoRequest, UdpPacket},
    Error, H2Session,
};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer},
    RootCertStore,
};

#[test]
#[ignore = "run tests/trusttunnel_packets.py with this test executable"]
fn packet_channels() -> Result<(), Error> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(std::env::var("GARLIC_TEST_CA")?)? {
        roots.add(cert?)?;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let session = H2Session::connect(
                "127.0.0.1",
                std::env::var("GARLIC_TEST_PORT")?.parse()?,
                roots,
                "fixture",
                "only",
            )
            .await?;
            let mut udp = session.open_udp().await?;
            let mut icmp = session.open_icmp().await?;
            let mut packet = UdpPacket {
                source: "127.0.0.1:1234".parse()?,
                destination: "255.255.255.255:9876".parse()?,
                payload: b"hello world!".to_vec(),
            };
            packet.send(&mut udp, "test").await?;
            let v6 = "[2001:db8::1]:53".parse()?;
            let empty = UdpPacket {
                source: packet.source,
                destination: v6,
                payload: vec![],
            };
            empty.send(&mut udp, "").await?;
            EchoRequest {
                identifier: 1234,
                destination: v6.ip(),
                sequence: 258,
                ttl: 59,
                data_size: 256,
            }
            .send(&mut icmp)
            .await?;
            std::mem::swap(&mut packet.source, &mut packet.destination);
            assert_eq!(UdpPacket::receive(&mut udp).await?, packet);
            assert_eq!(
                UdpPacket::receive(&mut udp).await?,
                UdpPacket {
                    source: v6,
                    destination: empty.source,
                    payload: vec![]
                }
            );
            assert_eq!(
                EchoReply::receive(&mut icmp).await?,
                EchoReply {
                    identifier: 1234,
                    source: v6.ip(),
                    sequence: 258,
                    message_type: 129,
                    code: 0
                }
            );
            Ok(())
        })
}

#[test]
#[ignore = "requires tests/trusttunnel_reference.py and a stock endpoint"]
fn reference_tcp_udp() -> Result<(), Error> {
    use std::{net::SocketAddr, time::Duration};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(std::env::var("GARLIC_TEST_CA")?)? {
        roots.add(cert?)?;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let port = std::env::var("GARLIC_TEST_PORT")?.parse()?;
            let tcp = std::env::var("GARLIC_TEST_TCP")?;
            let udp: SocketAddr = std::env::var("GARLIC_TEST_UDP")?.parse()?;
            let password = std::env::var("GARLIC_TEST_PASSWORD")?;
            let username = std::env::var("GARLIC_TEST_USER").unwrap_or_else(|_| "fixture".into());
            let rejected =
                H2Session::connect("localhost", port, roots.clone(), &username, "incorrect")
                    .await?;
            assert!(
                rejected.open_tcp(&tcp).await.is_err(),
                "wrong credentials accepted"
            );
            let session =
                H2Session::connect("localhost", port, roots, &username, &password).await?;
            session.check().await?;
            let mut connection = session.open_tcp(&tcp).await?;
            let mut datagrams = session.open_udp().await?;
            let tcp_payload = vec![0xAC; 8192];
            connection.write_all(&tcp_payload).await?;
            let mut echo = vec![0; tcp_payload.len()];
            tokio::time::timeout(Duration::from_secs(8), connection.read_exact(&mut echo))
                .await??;
            assert_eq!(echo, tcp_payload);
            let source: SocketAddr = "192.0.2.1:49160".parse()?;
            for size in [32, 1232, 8192] {
                let packet = UdpPacket {
                    source,
                    destination: udp,
                    payload: vec![size as u8; size],
                };
                packet.send(&mut datagrams, "Garlic").await?;
                let reply = tokio::time::timeout(
                    Duration::from_secs(8),
                    UdpPacket::receive(&mut datagrams),
                )
                .await??;
                assert_eq!(reply.source, udp);
                assert_eq!(reply.destination, source);
                assert_eq!(reply.payload, packet.payload);
            }
            Ok(())
        })
}

#[test]
#[ignore = "requires a stock QUIC endpoint and loopback echo peers"]
fn reference_h3_tcp_udp() -> Result<(), Error> {
    use garlic_trusttunnel::H3Session;
    use std::{net::SocketAddr, time::Duration};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(std::env::var("GARLIC_TEST_CA")?)? {
        roots.add(cert?)?;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let session = H3Session::connect(
                "localhost",
                std::env::var("GARLIC_TEST_PORT")?.parse()?,
                roots,
                "fixture",
                &std::env::var("GARLIC_TEST_PASSWORD")?,
            )
            .await?;
            session.check().await?;
            let tcp = session.open_tcp(&std::env::var("GARLIC_TEST_TCP")?).await?;
            let udp = session.open_udp().await?;
            let (mut client, mut bridge) = tokio::io::duplex(32768);
            let (mut packets, mut packet_bridge) = tokio::io::duplex(32768);
            let tcp_task = tokio::spawn(async move { tcp.relay(&mut bridge).await });
            let udp_task = tokio::spawn(async move { udp.relay(&mut packet_bridge).await });
            let traffic = async {
                let bytes = vec![0xBC; 16384];
                client.write_all(&bytes).await?;
                let mut echo = vec![0; bytes.len()];
                client.read_exact(&mut echo).await?;
                assert_eq!(echo, bytes);
                eprintln!("QUIC TCP echo verified");
                let source: SocketAddr = "192.0.2.1:49160".parse()?;
                let dest = std::env::var("GARLIC_TEST_UDP")?.parse()?;
                let payload = vec![42; 1232];
                UdpPacket {
                    source,
                    destination: dest,
                    payload: payload.clone(),
                }
                .send(&mut packets, "Garlic")
                .await?;
                assert_eq!(
                    UdpPacket::receive(&mut packets).await?,
                    UdpPacket {
                        source: dest,
                        destination: source,
                        payload
                    }
                );
                eprintln!("QUIC UDP reply verified");
                client.shutdown().await?;
                assert_eq!(client.read(&mut echo).await?, 0);
                eprintln!("QUIC TCP EOF verified");
                tcp_task.await??;
                Ok::<_, Error>(())
            };
            let result = tokio::time::timeout(Duration::from_secs(12), traffic).await?;
            udp_task.abort();
            result
        })
}
