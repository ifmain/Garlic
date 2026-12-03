//! Synthetic loopback; no installed identities or host configuration are used.
use super::*;
use russh::{
    keys::{agent::client::AgentClient, ssh_key::private::{Ed25519Keypair, KeypairData}, HashAlg, PrivateKey, PublicKey},
    server,
};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use tokio::net::TcpListener;

struct Agent(Child, PathBuf);
impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_file(self.1.join("agent"));
        let _ = std::fs::remove_dir(&self.1);
    }
}
fn key(seed: u8) -> PrivateKey {
    PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&[seed;32])), "").unwrap()
}
fn pin(key: &PrivateKey) -> String {
    key.public_key().fingerprint(HashAlg::Sha256).to_string()
}

#[test]
fn managed_ssh_metadata_strictly_public() {
    let entry = serde_json::json!({"user":"fixture", "host_fingerprint":pin(&key(1)), "identity_fingerprint":pin(&key(2))});
    assert!(serde_json::from_value::<ManagedSshLogin>(entry.clone()).unwrap().valid());
    let mut unexpected = entry.clone();
    unexpected["password"] = "not accepted".into();
    assert!(serde_json::from_value::<ManagedSshLogin>(unexpected).is_err());
    let mut malformed = entry;
    malformed["host_fingerprint"] = "SHA256:not-a-pin".into();
    assert!(!serde_json::from_value::<ManagedSshLogin>(malformed).unwrap().valid());
}

#[derive(Clone)]
struct TestServer(PublicKey);
impl server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, user: &str, key: server::VerifiedPublicKey<'_>) -> Result<server::Auth, Self::Error> {
        Ok(if user == "fixture" && key.public_key == &self.0 {server::Auth::Accept} else {server::Auth::reject()})
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<server::Auth, Self::Error> {
        Ok(if user == "fixture" && password == "manual-fixture" {server::Auth::Accept} else {server::Auth::reject()})
    }

    async fn channel_open_direct_tcpip(&mut self, channel: russh::Channel<server::Msg>, host: &str, port: u32,
        _: &str, _: u32, reply: server::ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> {
        if host == "127.0.0.1" && port == 9123 {
            reply.accept().await;
            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let mut data = [0; 8];
                if stream.read_exact(&mut data).await.is_ok() {
                    let _ = stream.write_all(&data).await;
                }
            });
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires an isolated local OpenSSH ssh-agent executable"]
async fn managed_ssh_loopback_pinned_agent() -> Result<(), StateError> {
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = std::env::temp_dir().join(format!("garlic-ssh-agent-{}", uuid::Uuid::new_v4().simple()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let socket = dir.join("agent");
        let spawned = Command::new("ssh-agent").args(["-D", "-a"]).arg(&socket)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        let _agent = match spawned {
            Ok(child) => Agent(child, dir),
            Err(e) => {let _ = std::fs::remove_dir(&dir);return Err(e.into())}
        };
        let mut agent;
        loop {
            match AgentClient::connect_uds(&socket).await {
                Ok(a) => {agent = a; break;}
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
        let host = key(1);
        let allowed = key(2);
        let unassigned = key(3);
        agent.add_identity(&allowed, &[]).await?;
        agent.add_identity(&unassigned, &[]).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let host_pin = pin(&host);
        let server_config = Arc::new(server::Config{
            keys: vec![host],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });
        let handler = TestServer(allowed.public_key().clone());
        let loop_task = tokio::spawn(async move {
            for _ in 0..5 {
                let (stream, _) = listener.accept().await.unwrap();
                let cfg = server_config.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    if let Ok(session) = server::run_stream(cfg, stream, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });
        let connect = |pin: String| async move {
            russh::client::connect_stream(Default::default(), Socket::connect(addr).await?, Pin(pin)).await
        };
        assert!(connect(pin(&unassigned)).await.is_err(), "host pin mismatch");
        let mut ssh = connect(host_pin.clone()).await?;
        let mut managed = ManagedSshLogin{user:"fixture".into(), host_fingerprint:host_pin.clone(), identity_fingerprint:pin(&allowed)};
        assert!(managed.authenticate_with_agent(&mut ssh, agent).await?);
        let mut ch = ssh.channel_open_direct_tcpip("127.0.0.1",9123,"127.0.0.1",0).await?.into_stream();
        ch.write_all(b"testdata").await?;
        let mut echoed = [0;8]; ch.read_exact(&mut echoed).await?;
        assert_eq!(&echoed,b"testdata");
        let mut ssh = connect(host_pin.clone()).await?;
        managed.identity_fingerprint = pin(&unassigned);
        assert!(!managed.authenticate_with_agent(&mut ssh, AgentClient::connect_uds(&socket).await?).await?);
        let mut ssh = connect(host_pin.clone()).await?;
        managed.identity_fingerprint = pin(&key(4));
        assert!(managed.authenticate_with_agent(&mut ssh, AgentClient::connect_uds(&socket).await?).await.is_err());
        let mut ssh = connect(host_pin).await?;
        assert!(ssh.authenticate_password("fixture", "manual-fixture").await?.success());
        loop_task.await?;
        Ok::<(),StateError>(())
    }).await?
}

/// The fixture independently parses the exact registry output, then checks
/// real SSH TCP channel outcomes. It never connects to the requested target.
#[derive(Clone)]
struct RegistryFixture {
    grants: Vec<(PublicKey, Vec<String>)>,
    session_targets: Vec<String>,
}

impl RegistryFixture {
    fn from_lines(lines: &str) -> Result<Self, StateError> {
        let mut grants = Vec::new();
        for line in lines.lines() {
            let (options, key) = line.split_once(" ssh-ed25519 ").ok_or("invalid registry key line")?;
            let key = PublicKey::from_openssh(&format!("ssh-ed25519 {key}"))?;
            let options = options.strip_prefix(r#"restrict,port-forwarding,command="/bin/false""#)
                .ok_or("unexpected registry SSH options")?;
            let mut targets = Vec::new();
            for entry in options.split(',').filter(|v| !v.is_empty()) {
                let target = entry.strip_prefix("permitopen=\"").and_then(|v|v.strip_suffix('"'))
                    .ok_or("unexpected authorization option")?;
                let numeric: SocketAddr = target.parse()?;
                assert_eq!(numeric.to_string(), target);
                targets.push(target.into());
            }
            assert!(!targets.is_empty());
            grants.push((key,targets));
        }
        Ok(Self { grants, session_targets: Vec::new() })
    }
}

impl server::Handler for RegistryFixture {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, user: &str, key: server::VerifiedPublicKey<'_>) -> Result<server::Auth, Self::Error> {
        if user == "garlic-ssh-managed-lab" {
            if let Some((_, targets)) = self.grants.iter().find(|(p, _)| p == key.public_key) {
                self.session_targets = targets.clone();
                return Ok(server::Auth::Accept);
            }
        }
        self.session_targets.clear();
        Ok(server::Auth::reject())
    }

    async fn channel_open_direct_tcpip(&mut self, channel: russh::Channel<server::Msg>, host: &str, port: u32,
        _: &str, _: u32, reply: server::ChannelOpenHandle, _: &mut server::Session) -> Result<(), Self::Error> {
        let candidate = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        if self.session_targets.contains(&candidate) {
            reply.accept().await;
            tokio::spawn(async move {
                let mut stream = channel.into_stream();
                let mut data = [0; 8];
                if stream.read_exact(&mut data).await.is_ok() {
                    let _ = stream.write_all(&data).await;
                }
            });
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires isolated synthetic registry-ssh policy fixture"]
async fn managed_ssh_registry_policy_loopback() -> Result<(), StateError> {
    use russh::keys::PrivateKeyWithHashAlg;
    tokio::time::timeout(Duration::from_secs(12), async {
        let path = std::env::var_os("GARLIC_TEST_SSH_SCOPE_FIXTURE").ok_or("no synthetic fixture")?;
        let docs: Vec<String> = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(docs.len(), 3);
        let host = key(17);
        let host_pin = pin(&host);
        let cfg = Arc::new(server::Config { keys: vec![host], auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO), ..Default::default() });
        for (i, doc) in docs.iter().enumerate() {
            let handler = RegistryFixture::from_lines(doc)?;
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let cfg = cfg.clone();
            let task = tokio::spawn(async move {
                for _ in 0..2 {
                    let (stream, _) = listener.accept().await.unwrap();
                    let cfg = cfg.clone();
                    let handler = handler.clone();
                    tokio::spawn(async move {
                        if let Ok(session) = server::run_stream(cfg, stream, handler).await { let _ = session.await; }
                    });
                }
            });
            for seed in [51, 52] {
                let mut session = russh::client::connect_stream(Default::default(), Socket::connect(addr).await?, Pin(host_pin.clone())).await?;
                let auth = session.authenticate_publickey("garlic-ssh-managed-lab",
                    PrivateKeyWithHashAlg::new(Arc::new(key(seed)), None)).await?.success();
                let permitted = match (i, seed) {
                    (0,51) => Some(443),
                    (0 | 1,52) => Some(8443),
                    (2,51) => Some(9443),
                    _ => None,
                };
                assert_eq!(auth, permitted.is_some(), "scoped authentication before/after revoke");
                if let Some(port) = permitted {
                    let mut stream = session.channel_open_direct_tcpip("192.0.2.4", port, "127.0.0.1", 0).await?.into_stream();
                    stream.write_all(b"testdata").await?;
                    let mut bytes=[0;8]; stream.read_exact(&mut bytes).await?;
                    assert_eq!(&bytes,b"testdata");
                    for (host, denied_port) in [("192.0.2.4",port+1),("192.0.2.5",port),("alias.invalid",port)] {
                        assert!(session.channel_open_direct_tcpip(host, denied_port, "127.0.0.1", 0).await.is_err());
                    }
                }
            }
            task.await?;
        }
        Ok(())
    }).await?
}
