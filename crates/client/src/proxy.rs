use crate::{
    api::Api,
    device::Devices,
    metrics::{Metrics, Traffic},
    settings::{time, Config, SavedSession, Settings},
    wire::Exchange,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use garlic_relay_data::control::{
    valid_connect_authority, Authority, Capability, Principal, Route, StreamOpen,
};
use garlic_state::StateError;
use reqwest::Method;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

mod health;
mod reserve_proof;
#[cfg(any(windows, target_os = "android", all(test, unix)))]
mod reserve_profile;
#[cfg(any(target_os = "android", all(test, unix)))]
mod android_reserve;
#[cfg(any(target_os = "android", all(test, unix)))]
pub use android_reserve::{AndroidHttpsReserve, ProtectSocket};
#[cfg(target_os = "android")]
pub use android_reserve::{AndroidReserveApproval, APPROVAL_FILE as ANDROID_RESERVE_APPROVAL_FILE};
#[cfg(target_os = "android")]
pub use reserve_proof::{AndroidReserveSigner, ReserveProofChallenge, SignedReserveProof};
#[cfg(any(windows, test))]
mod desktop_reserve;
#[cfg(any(windows, test))]
pub(crate) use desktop_reserve::DesktopReserve;
#[cfg(any(windows, target_os = "android", test))]
pub(crate) use connector::Stream as ReserveStream;
mod connector;

struct Endpoint {
    slot: Option<String>,
    url: String,
    route: Route,
    session: SavedSession,
}
struct Proxy {
    #[cfg(feature = "alpha")]
    legacy_extensions: bool,
    settings: Settings,
    api: Api,
    devices: Devices,
    endpoints: Vec<Endpoint>,
    peers: Vec<connector::Peer>,
    required_exit: Option<String>,
    health: health::RouteHealth,
    hooks: Vec<(String,release_cache::guest::Guest,Arc<connector::SlotGate>)>,
    failed: Mutex<BTreeMap<String, Instant>>,
    preferred: Mutex<Option<String>>,
    election: Mutex<()>,
    lifetime: Duration,
    timeout: Duration,
    cooldown: Duration,
    stop: Arc<AtomicBool>,
    managed_subscription: bool,
    device_failure: Mutex<Option<crate::DeviceAccessError>>,
    tunnel_ready: Option<Arc<AtomicBool>>,
    active: AtomicUsize,
    address: SocketAddr,
    metrics: Metrics,
    traffic: Arc<Traffic>,
}
pub(super) enum Request {
    Connect(String, bool),
    Udp(SocketAddr),
    Status,
    Pac,
}

pub(super) fn receive_request(s: &mut TcpStream) -> Result<Request, StateError> {
    receive_proxy_request(s,false)
}
pub(super) fn receive_proxy_request(s:&mut TcpStream, allow_udp:bool)->Result<Request,StateError>{
    let mut first = [0];
    s.read_exact(&mut first)?;
    if first[0] == 5 {
        let mut n = [0];
        s.read_exact(&mut n)?;
        let mut methods = vec![0; n[0] as usize];
        s.read_exact(&mut methods)?;
        if !methods.contains(&0) {
            s.write_all(&[5, 255])?;
            return Err("SOCKS authentication method unsupported".into());
        }
        s.write_all(&[5, 0])?;
        let mut header = [0; 4];
        s.read_exact(&mut header)?;
        let udp=allow_udp && header[..3]==[5,3,0];
        if !udp && header[..3] != [5, 1, 0] {
            s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])?;
            return Err("SOCKS command unsupported".into());
        }
        let host = match header[3] {
            1 => {
                let mut ip = [0; 4];
                s.read_exact(&mut ip)?;
                Ipv4Addr::from(ip).to_string()
            }
            4 => {
                let mut ip = [0; 16];
                s.read_exact(&mut ip)?;
                format!("[{}]", Ipv6Addr::from(ip))
            }
            3 => {
                s.read_exact(&mut n)?;
                let mut name = vec![0; n[0] as usize];
                s.read_exact(&mut name)?;
                String::from_utf8(name)?
            }
            _ => return Err("unknown SOCKS address type".into()),
        };
        let mut port = [0; 2];
        s.read_exact(&mut port)?;
        if udp {return Ok(Request::Udp(format!("{host}:{}",u16::from_be_bytes(port)).parse()?))}
        return Ok(Request::Connect(
            format!("{host}:{}", u16::from_be_bytes(port)),
            true,
        ));
    }
    let mut head = vec![first[0]];
    // Peek and consume only headers. A client may already have sent tunneled bytes.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= 8192 {
            return Err("proxy headers too large".into());
        }
        let mut byte = [0];
        s.read_exact(&mut byte)?;
        head.push(byte[0]);
    }
    let line = std::str::from_utf8(&head)?.lines().next().unwrap_or("");
    let mut words = line.split_ascii_whitespace();
    match (words.next(), words.next(), words.next(), words.next()) {
        (Some("CONNECT"), Some(authority), Some("HTTP/1.0" | "HTTP/1.1"), None) => {
            Ok(Request::Connect(authority.to_owned(), false))
        }
        (Some("GET"), Some("/status"), Some("HTTP/1.0" | "HTTP/1.1"), None) => Ok(Request::Status),
        (Some("GET"), Some("/proxy.pac"), Some("HTTP/1.0" | "HTTP/1.1"), None) => Ok(Request::Pac),
        _ => Err("expected HTTP CONNECT or SOCKS5".into()),
    }
}
impl Proxy {
    fn stop_for_device_authorization(&self, error: crate::DeviceAccessError) {
        if self.managed_subscription {
            *self.device_failure.lock().unwrap() = Some(error);
            self.stop.store(true, Ordering::Release);
        }
    }

    fn log_transport_error(&self, event: &'static str, endpoint: &Endpoint, error: &str) {
        let route = if endpoint.route == Route::Direct { "direct" } else { "ingress" };
        crate::journal::write(&self.settings.config, event,
            &format!("via={} cause={}", route, crate::journal::reason(error)));
        crate::journal::connection(
            if event == "relay_error" { "flow_relay_failed" } else { "flow_open_failed" },
            json!({"code":crate::journal::reason(error),"route":crate::journal::route(&endpoint.url,route)}),
        );
    }

    fn status(&self) -> Value {
        let mut value = self.metrics.status(
            &self.traffic,
            self.address,
            self.endpoints.iter().map(|e| (e.url.as_str(), e.route)).chain(self.peers.iter().map(|p|(p.address.as_str(),Route::Direct))),
            &self.failed.lock().unwrap(),
            self.cooldown,
        );
        if let Some(message) = self.api.clock_warning() {
            value["clock_warning"] = Value::from(message);
        }
        if let Some(ready) = &self.tunnel_ready {
            let ready = ready.load(Ordering::Acquire);
            value["tunnel"] = Value::Bool(ready);
            value["vpn_initializing"] = Value::Bool(!ready);
            if !ready {
                value["network_ready"] = Value::Bool(false);
            }
        }
        value
    }
    fn connect(
        &self,
        endpoint: &Endpoint,
        dest: &str,
        local: &mut TcpStream,
    ) -> Result<(Exchange, Uuid, Option<String>), StateError> {
        let session = &endpoint.session;
        let Principal::User { user_id, .. } = session.principal else {
            return Err("user session required".into());
        };
        let probe = Instant::now();
        let info = self.api.call(
            &endpoint.url,
            Method::GET,
            "/v1/auth/info",
            Some(&session.token),
            None,
            None,
        )?;
        let ping = probe.elapsed().as_millis() as u64;
        let owner: Authority = serde_json::from_value(info["authority"].clone())?;
        let user_id = if user_id.is_nil() {
            let account = self.api.call(
                &endpoint.url,
                Method::GET,
                "/v1/auth/me",
                Some(&session.token),
                None,
                None,
            )?;
            match serde_json::from_value(account["principal"].clone())? {
                Principal::User { user_id, .. } if !user_id.is_nil() => user_id,
                _ => return Err("user session required".into()),
            }
        } else {
            user_id
        };
        let installed = release_cache::profile::Installed::default();
        #[cfg(feature = "alpha")]
        let installed = if self.legacy_extensions && std::env::var("GARLIC_ALPHA_SLOT").as_deref() != Ok("0")
            && !self.settings.side("profile-disabled").exists() {
            let network = owner.owner_id.to_string();
            let path = self.settings.side(&format!("profile-{network}.json"));
            let offer = info.get("record_profile").and_then(|v| serde_json::from_value(v.clone()).ok());
            release_cache::profile::install(&path, &network, offer.as_ref(), time())
        } else { installed };
        let protocol = match installed.module {
            Some(module) if info["exchange_module_versions"].as_array()
                .is_some_and(|versions| versions.iter().any(|v| v == module.version)) =>
                    crate::wire::ClientProtocol::Module(module),
            _ => crate::wire::ClientProtocol::negotiate(&info)?,
        };
        let bound = info["installation_leases"] == true;
        let mut device = if info["device_leases"] == true || bound || session.token.starts_with("gs_") {
            self.devices.claim_for_route(&endpoint.url, session, false, bound)?
        } else {
            None
        };
        let flow = Uuid::new_v4();
        let open = StreamOpen {
            control_version: 1,
            data_version: 1,
            node_id: format!("gin-{user_id}"),
            channel_id: Uuid::new_v4(),
            user_id,
            flow_id: flow,
            stream_id: Uuid::new_v4(),
            connect_authority: dest.into(),
            preferred_exit: self.required_exit.clone(),
            route: endpoint.route,
            capabilities: Capability::ALL.to_vec(),
            window_size: 1 << 20,
            deadline_unix_ms: time()
                .saturating_add(self.lifetime.as_secs())
                .saturating_mul(1000),
            authority: owner,
        };
        let body = serde_json::to_value(&open)?;
        let open_with = |proof: Option<&str>| self.api.call(
            &endpoint.url,
            Method::POST,
            "/v1/infinity/streams",
            Some(&session.token),
            proof,
            Some(&body),
        );
        let opened = match open_with(device.as_deref()) {
            Err(error) if device.is_some() && error.to_string() == "HTTP 409: device_in_use" => {
                // The authority refused the proof before allocating a stream.
                // Claim normally so another device still requires an explicit takeover.
                self.devices.forget_rejected(&endpoint.url, device.as_deref().unwrap());
                device = self.devices.claim_for_route(&endpoint.url, session, false, bound)?;
                open_with(device.as_deref())?
            }
            result => result?,
        };
        let setup = (|| {
            if opened["flow_id"] != flow.to_string()
                || opened["stream_id"] != open.stream_id.to_string()
                || opened["authority"] != serde_json::to_value(&open.authority)?
            {
                return Err("coordinator returned mismatched stream identifiers".into());
            }
            let mut exchange = Exchange::new(
                &self.api,
                protocol,
                &endpoint.url,
                &session.token,
                device.as_deref(),
                flow,
                self.timeout,
                self.traffic.clone(),
            )?;
            exchange.open(local, self.timeout)?;
            exchange.record_limit = installed.frame_bytes;
            Ok(exchange)
        })();
        match setup {
            Ok(exchange) => {
                let route_changed = self.metrics.opened(
                    &endpoint.url,
                    endpoint.route,
                    &info["server_version"],
                    ping,
                    protocol.name(),
                    exchange.record_limit,
                    &opened["relay_protocol"],
                );
                if route_changed {
                    let via = if endpoint.route == Route::Direct { "direct" } else { "ingress" };
                    crate::journal::write(&self.settings.config, "route_selected",
                        &format!("via={} protocol={} ping_ms={}", via, protocol.name(), ping));
                    crate::journal::connection("route_selected",json!({
                        "route":crate::journal::route(&endpoint.url,via),
                        "protocol":protocol.name(),"ping_ms":ping,
                    }));
                }
                Ok((exchange, open.stream_id, device))
            }
            Err(e) => {
                self.close(endpoint, open.stream_id, device.as_deref());
                Err(e)
            }
        }
    }
    fn close(&self, endpoint: &Endpoint, id: Uuid, device: Option<&str>) {
        let _ = self.api.call(
            &endpoint.url,
            Method::DELETE,
            &format!("/v1/infinity/streams/{id}"),
            Some(&endpoint.session.token),
            device,
            None,
        );
    }
    fn handle(&self, mut local: TcpStream) -> Result<(), StateError> {
        // Winsock accepts the connection in the listener's nonblocking mode.
        #[cfg(windows)]
        local.set_nonblocking(false)?;
        local.set_nodelay(true)?;
        local.set_read_timeout(Some(self.timeout))?;
        local.set_write_timeout(Some(self.timeout))?;
        let request = receive_request(&mut local)?;
        let (dest, socks) = match request {
            Request::Connect(d, s) => (d, s),
            Request::Udp(_) => return Err("unsupported SOCKS command".into()),
            Request::Status | Request::Pac => {
                let (ty, body) = if matches!(request, Request::Status) {
                    ("application/json", self.status().to_string())
                } else {
                    (
                        "application/x-ns-proxy-autoconfig",
                        garlic_client_logic::generate_pac(&self.address),
                    )
                };
                return Ok(write!(local,"HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())?);
            }
        };
        if !valid_connect_authority(&dest) {
            return Err("invalid CONNECT destination".into());
        }
        let _active = self.metrics.begin();
        let mut order: Vec<_> = self.endpoints.iter().collect();
        order.retain(|ep|ep.slot.as_ref().is_none_or(|id|
            self.hooks.iter().any(|(name,_,gate)|name==id && gate.enabled())));
        self.health.order(&mut order, &self.failed, self.cooldown);
        let mut peers: Vec<_> = self.peers.iter().filter(|p| p.enabled()).collect();
        {
            let failed = self.failed.lock().unwrap();
            peers.sort_by_key(|p| failed.get(&p.address).is_some_and(|t| t.elapsed() < self.cooldown));
        }
        let mut last_error: StateError = "no authenticated route available".into();
        let mut fallback_reason = "no_eligible_native_route";
        let mut attempt = 0;
        // With a single route there is no election. A slow destination must
        // not block another application's first connection to the same exit.
        let single_route = order.len() + peers.len() == 1;
        let mut election = None;
        let mut retried = false;
        while !order.is_empty() || !peers.is_empty() {
            let mut pin = self.preferred.lock().unwrap().clone();
            let available = |pin: &str| order.iter().any(|e| e.url == pin)
                || peers.iter().any(|p| p.address == pin);
            if !single_route && pin.as_deref().is_none_or(|p| !available(p)) && election.is_none() {
                election = Some(self.election.lock().unwrap());
                pin = self.preferred.lock().unwrap().clone();
            }
            let pinned = pin.as_deref().is_some_and(available);
            let peer_index = pin.as_deref().and_then(|p| peers.iter().position(|e| e.address == p));
            if peer_index.is_some() || order.is_empty() {
                let index = peer_index.unwrap_or(0);
                let peer = peers[index];
                let started = Instant::now();
                if peer_index.is_none() {
                    crate::journal::write(&self.settings.config, "plugin_attempt",
                        &format!("slot={} protocol={} trigger={}", peer.slot, peer.kind, fallback_reason));
                }
                match peer.open(&dest) {
                    Ok(stream) => {
                        if single_route || election.is_some() {
                            *self.preferred.lock().unwrap() = Some(peer.address.clone());
                        }
                        drop(election);
                        self.failed.lock().unwrap().remove(&peer.address);
                        let changed = self.metrics.opened(&peer.address,Route::Direct,&Value::Null,started.elapsed().as_millis() as u64,
                            &peer.kind.to_ascii_uppercase(),0,&Value::Null);
                        if changed || peer_index.is_none() {
                            crate::journal::write(&self.settings.config, "plugin_connected",
                                &format!("slot={} protocol={} open_ms={}", peer.slot, peer.kind, started.elapsed().as_millis()));
                        }
                        if socks { local.write_all(&[5,0,0,1,0,0,0,0,0,0])?; }
                        else {local.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;}
                        let result = stream.relay(&local,self);
                        if let Err(error) = &result {
                            crate::journal::write(&self.settings.config, "plugin_relay_error",
                                &format!("slot={} protocol={} cause={}", peer.slot, peer.kind, crate::journal::reason(&error.to_string())));
                        }
                        return result;
                    }
                    Err(e) => {
                        let refused = matches!(e.downcast_ref::<russh::Error>(), Some(russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ConnectFailed)));
                        self.metrics.route_error(&peer.address,Route::Direct,&e.to_string());
                        fallback_reason = crate::journal::reason(&e.to_string());
                        crate::journal::write(&self.settings.config, "plugin_open_error",
                            &format!("slot={} protocol={} cause={}", peer.slot, peer.kind, fallback_reason));
                        last_error = e;
                        if refused { break; }
                        if pinned && !retried { retried = true; continue; }
                        peers.remove(index);
                        self.failed.lock().unwrap().insert(peer.address.clone(),Instant::now());
                    }
                }
                continue;
            }
            let mut index=0;
            for (id,hook,gate) in &self.hooks {
                if !gate.enabled(){continue}
                let normal=order.iter().position(|e| e.slot.is_none());
                let extra=order.iter().position(|e| e.slot.as_ref()==Some(id));
                match hook.call("route_next",(normal.is_some() as i32,extra.is_some() as i32,attempt)) {
                    Ok(1) if normal.is_some()=>index=normal.unwrap(),
                    Ok(2) if extra.is_some()=>index=extra.unwrap(),
                    _=>{}
                }
            }
            if let Some(i) = pin.as_deref().and_then(|p| order.iter().position(|e| e.url == p)) {
                index = i;
            }
            let endpoint=order[index];
            if let Some(slot) = &endpoint.slot {
                if !pinned {
                    let trigger = if attempt == 0 { "route_selection" } else { fallback_reason };
                    crate::journal::write(&self.settings.config, "plugin_attempt",
                        &format!("slot={} protocol=garlic trigger={}", slot, trigger));
                }
            }
            attempt+=1;
            match self.connect(endpoint, &dest, &mut local) {
                Ok((mut exchange, id, device)) => {
                    if let Some(slot) = &endpoint.slot {
                        if !pinned {
                            crate::journal::write(&self.settings.config, "plugin_connected",
                                &format!("slot={} protocol=garlic", slot));
                        }
                    }
                    if single_route || election.is_some() {
                        *self.preferred.lock().unwrap() = Some(endpoint.url.clone());
                    }
                    drop(election);
                    self.failed.lock().unwrap().remove(&endpoint.url);
                    let result = (|| {
                        if socks {
                            local.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
                        } else {
                            local.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
                        }
                        exchange.relay(&mut local, &self.stop)
                    })();
                    if let Err(e) = &result {
                        if e.downcast_ref::<tungstenite::Error>().is_some() {
                            self.failed
                                .lock()
                                .unwrap()
                                .insert(endpoint.url.clone(), Instant::now());
                            let _ = local.shutdown(std::net::Shutdown::Both);
                        }
                        self.metrics.failed();
                        self.log_transport_error("relay_error", endpoint, &e.to_string());
                        self.metrics
                            .route_error(&endpoint.url, endpoint.route, &e.to_string());
                    }
                    self.close(endpoint, id, device.as_deref());
                    return result;
                }
                Err(e) => {
                    if let Some(slot) = &endpoint.slot {
                        crate::journal::write(&self.settings.config, "plugin_open_error",
                            &format!("slot={} protocol=garlic cause={}", slot, crate::journal::reason(&e.to_string())));
                    }
                    self.log_transport_error("route_error", endpoint, &e.to_string());
                    self.metrics
                        .route_error(&endpoint.url, endpoint.route, &e.to_string());
                    fallback_reason = crate::journal::reason(&e.to_string());
                    let authorization_lost = e.downcast_ref::<crate::DeviceAccessError>();
                    if let Some(error) = authorization_lost {
                        self.stop_for_device_authorization(*error);
                    }
                    let retry = authorization_lost.is_none() && garlic_client_logic::retry_allowed(Some(&e.to_string()));
                    last_error = e;
                    if !retry {
                        if !peers.is_empty() {
                            crate::journal::write(&self.settings.config, "plugin_skipped_error",
                                &format!("policy=non_retryable cause={}", fallback_reason));
                        }
                        break;
                    }
                    if pinned && !retried {
                        retried = true;
                        continue;
                    }
                    order.remove(index);
                    self.failed.lock().unwrap().insert(endpoint.url.clone(), Instant::now());
                }
            }
        }
        drop(election);
        self.metrics.failed();
        if socks {
            local.write_all(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 0])?;
        } else {
            local.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
        }
        Err(last_error)
    }
}
pub(crate) fn plugin_store(settings: &Settings) -> Settings {
    Settings { config: settings.config.with_file_name("plugin").join("client.json") }
}
fn route_sessions(settings: &Settings) -> Result<crate::settings::Sessions, StateError> {
    let mut sessions=settings.sessions()?;
    if health::read(&settings.side("installed-gpf")).is_some_and(|p| !p.connections.is_empty()) {
        sessions.entries.extend(plugin_store(settings).sessions()?.entries);
    }
    Ok(sessions)
}
pub(crate) fn slot_path(settings:&Settings,id:&str)->Result<Settings,StateError>{
    if id.is_empty() || id.len()>48 || !id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b==b'-') {
        return Err("invalid plugin id".into());
    }
    Ok(Settings{config:settings.config.with_file_name("plugins-v3").join(format!("s-{id}")).join("client.json")})
}
struct NetworkSlot {
    gate:Arc<connector::SlotGate>,
    id:String, guest:release_cache::guest::Guest, endpoints:Vec<Endpoint>, peers:Vec<connector::Peer>
}
fn network_slots(settings:&Settings)->Vec<NetworkSlot>{
    if !cfg!(feature="alpha"){return Vec::new()}
    #[cfg(windows)]
    let maintenance = match crate::maintenance::cached(settings) {
        Ok(nodes) => nodes,
        Err(_) => return Vec::new(),
    };
    let Ok(entries)=std::fs::read_dir(settings.config.with_file_name("plugins-v3")) else{return Vec::new()};
    let mut ids=entries.flatten().filter_map(|e|e.file_name().into_string().ok()).collect::<Vec<_>>();
    ids.sort();
    ids.into_iter().filter_map(|id|{
        let id=id.strip_prefix("s-")?.to_owned();
        let slot=slot_path(settings,&id).ok()?;
        let read=|ext:&str|->Option<Value>{
            let mut bytes=Vec::new();std::fs::File::open(slot.side(ext)).ok()?.take(16385).read_to_end(&mut bytes).ok()?;
            if bytes.len()>16384{return None} serde_json::from_slice(&bytes).ok()
        };
        let m=read("gpf-module")?;let d=read("installed-gpf")?;
        if m["id"]!=id || !(m["format"]=="gpf/3" || m["format"]=="gpf/4") || m["capability"]!="network" || d["id"]!=id || (d["enabled"]!=true && m["format"]!="gpf/4"){return None}
        let guest=release_cache::guest::Guest::load(m["wasm"].as_str()?).ok()?;
        guest.call("route_next",(1,0,0)).ok()?;
        let keys=plugin_store(&slot).sessions().unwrap_or_default();
        let endpoints=d["connections"].as_array()?.iter().take(24).filter_map(|row|{
            if d["enabled"]!=true{return None}
            let url=crate::settings::origin(row["address"].as_str()?).ok()?;
            #[cfg(windows)]
            if !crate::maintenance::origin_available(&url, &maintenance) { return None; }
            let session=keys.entries.get(&url)?.clone();
            if session.expires_at<=time(){return None}
            let route=match row["kind"].as_str()?{"direct"=>Route::Direct,"ingress"=>Route::ThroughRu,_=>return None};
            Some(Endpoint{url,route,session,slot:Some(id.clone())})
        }).collect();
        let secrets=read("connector-login").unwrap_or(Value::Null);
        // A missing managed sidecar leaves manual SSH alone; an unreadable
        // explicitly managed sidecar cannot silently enable password fallback.
        let managed_ssh = match slot.side("connector-managed-ssh").try_exists() {
            Ok(false) => Some(Value::Null),
            Ok(true) => read("connector-managed-ssh").filter(Value::is_object),
            Err(_) => None,
        };
        let managed_https = match slot.side("connector-managed-https").try_exists() {
            Ok(false) => Some(Value::Null),
            Ok(true) => read("connector-managed-https").filter(Value::is_object),
            Err(_) => None,
        };
        let gate=connector::SlotGate::new(slot.side("installed-gpf"));
        #[cfg(windows)]
        let gate=gate.with_maintenance(settings);
        let gate=Arc::new(gate);
        let peers=d["connections"].as_array()?.iter().take(24).filter_map(|row|{
            let kind=row["kind"].as_str()?;let address=row["address"].as_str()?;
            #[cfg(windows)]
            if !crate::maintenance::origin_available(address, &maintenance) { return None; }

            if !m["transports"].as_array()?.iter().any(|v|v.as_str()==Some(kind)){return None}
            let wire=if m["wire_abi"]==1{
                let layer=m["layers"][kind].as_str()?;
                if !matches!(layer,"tcp"|"tls"|"ssh"){return None}
                Some((guest.clone(),layer.to_owned()))
            }else{
                return None
            };
            let ssh = if kind == "ssh" { managed_ssh.as_ref()?.get(address) } else { None };
            let https = if kind == "https" { managed_https.as_ref()?.get(address) } else { None };
            let login = if ssh.is_some() || https.is_some() {
                connector::Login::default()
            } else {
                let login:connector::Login=serde_json::from_value(secrets[address].clone()).unwrap_or_default();
                #[cfg(windows)]
                let login=connector::Login{password:crate::settings::windows::decode(&login.password).ok()?,..login};
                login
            };
            let mut peer=connector::Peer::new(&id,kind,address,login).ok()?;
            peer.wire=wire;
            if let Some(managed) = ssh {
                peer.use_managed_ssh(serde_json::from_value(managed.clone()).ok()?).ok()?;
            }
            if let Some(managed) = https {
                peer.use_managed_https(
                    serde_json::from_value(managed.clone()).ok()?,
                    &settings.side("installation-key.json"),
                ).ok()?;
            }
            peer.gate=Some(gate.clone());Some(peer)
        }).collect();
        Some(NetworkSlot{id,guest,endpoints,peers,gate})
    }).take(16).collect()
}
pub(crate) fn test_peer(settings:&Settings,id:&str,kind:&str,address:&str)->Result<(),StateError>{
    let slot=network_slots(settings).into_iter().find(|s|s.id==id).ok_or("enable the network plugin first")?;
    slot.peers.into_iter().find(|p|p.kind==kind && p.address==address).ok_or("save the connection first")?.test()
}
#[cfg(windows)]
pub(crate) fn peer_bypass(settings:&Settings)->(bool,std::collections::BTreeSet<std::net::Ipv4Addr>){
    use std::net::ToSocketAddrs;
    let peers:Vec<_>=network_slots(settings).into_iter().flat_map(|s|s.peers).collect();
    (!peers.is_empty(),peers.into_iter().filter_map(|p|(p.host.as_str(),p.port).to_socket_addrs().ok())
        .flatten().filter_map(|a|match a.ip(){std::net::IpAddr::V4(ip) if !ip.is_loopback()=>Some(ip),_=>None}).collect())
}
pub(crate) fn apply_connections(settings: &Settings, cfg: &mut Config) -> Result<(), StateError> {
    apply_legacy_connections(settings,cfg)?;
    for slot in network_slots(settings) {
        for ep in slot.endpoints {
            let urls=if ep.route==Route::Direct {&mut cfg.storage_urls} else {&mut cfg.control_urls};
            if !urls.contains(&ep.url){urls.push(ep.url);}
        }
    }
    Ok(())
}
fn apply_legacy_connections(settings:&Settings,cfg:&mut Config)->Result<(),StateError>{
    let Some(data) = health::read(&settings.side("installed-gpf")) else { return Ok(()) };
    if data.connections.is_empty() { return Ok(()) }
    let sessions = route_sessions(settings)?;
    let mut direct = Vec::new();
    let mut ingress = Vec::new();
    for row in data.connections {
        let url = crate::settings::origin(&row.address)?;
        let routes = match row.kind.as_str() {
            "direct" => &mut direct, "ingress" => &mut ingress,
            _ => return Err("unsupported plugin connection type".into()),
        };
        if sessions.entries.get(&url).is_some_and(|s| s.expires_at > time()) && !routes.contains(&url) {
            routes.push(url);
        }
    }
    if direct.is_empty() && ingress.is_empty() {
        return Err("Plugin: sign in to a configured Garlic server first".into());
    }
    cfg.storage_urls = direct;
    cfg.control_urls = ingress;
    Ok(())
}
pub fn run(
    settings: &Settings,
    cfg: &Config,
    api: Api,
    address: SocketAddr,
) -> Result<(), StateError> {
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
    let mut cfg = cfg.clone();
    apply_connections(settings, &mut cfg)?;
    serve(settings, &cfg, api, address, stop, None, None)
}

pub fn serve(
    settings: &Settings,
    cfg: &Config,
    api: Api,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    ready: Option<std::sync::mpsc::SyncSender<SocketAddr>>,
    tunnel_ready: Option<Arc<AtomicBool>>,
) -> Result<(), StateError> {
    crate::journal::write(&settings.config, "proxy_start", match cfg.mode.as_str() { "auto" => "auto", "direct" => "direct", "ru" => "ingress", _ => "unknown" });
    let result = serve_inner(settings, cfg, api, address, stop, ready, tunnel_ready, None, false);
    match &result {
        Err(e) => crate::journal::write(&settings.config, "proxy_error", crate::journal::reason(&e.to_string())),
        Ok(()) => crate::journal::write(&settings.config, "proxy_stop", ""),
    }
    result
}
pub(crate) fn serve_inner(
    settings: &Settings,
    cfg: &Config,
    api: Api,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    ready: Option<std::sync::mpsc::SyncSender<SocketAddr>>,
    tunnel_ready: Option<Arc<AtomicBool>>,
    selected_session: Option<(crate::settings::SavedSession, Arc<Traffic>, Option<crate::device::InstallationSigner>)>,
    takeover: bool,
) -> Result<(), StateError> {
    if !address.ip().is_loopback() {
        return Err("this client proxy accepts a loopback bind address".into());
    }
    let required_exit = std::env::var("GARLIC_REQUIRED_RELAY_EXIT")
        .ok()
        .filter(|value| !value.is_empty());
    if required_exit.as_ref().is_some_and(|value| {
        !URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|decoded| decoded.len() == 32)
    }) {
        return Err("invalid relay exit ID".into());
    }
    let traffic = selected_session.as_ref().map(|(_, traffic, _)| traffic.clone()).unwrap_or_default();
    let signer = selected_session.as_ref().and_then(|(_, _, signer)| signer.clone());
    let selected_session = selected_session.map(|(session, _, _)| session);
    let sessions = if selected_session.is_none() { Some(route_sessions(settings)?) } else { None };
    let mut endpoints = vec![];
    for (kind, urls) in [
        (Route::Direct, &cfg.storage_urls),
        (Route::ThroughRu, &cfg.control_urls),
    ] {
        if (cfg.mode == "ru" && kind == Route::Direct)
            || (cfg.mode == "direct" && kind == Route::ThroughRu)
        {
            continue;
        }
        for url in urls {
            if let Some(session) = selected_session.as_ref().or_else(|| sessions.as_ref()?.entries.get(url)).filter(|s| s.expires_at > time()) {
                endpoints.push(Endpoint {
                    slot: None,
                    url: url.clone(),
                    route: kind,
                    session: session.clone(),
                });
            }
        }
    }
    let mut peers=Vec::new();
    let mut hooks=Vec::new();
    for slot in if selected_session.is_some() { Vec::new() } else { network_slots(settings) } {
        if required_exit.is_none(){peers.extend(slot.peers);}
        hooks.push((slot.id,slot.guest,slot.gate));
        endpoints.extend(slot.endpoints.into_iter().filter(|e|{
            let allowed=if e.route==Route::Direct {cfg.mode!="ru" && cfg.storage_urls.contains(&e.url)}
                else {cfg.mode!="direct" && cfg.control_urls.contains(&e.url)};
            allowed
        }));
    }
    if endpoints.is_empty() && peers.is_empty() {
        return Err("no valid user session for the configured routes".into());
    }
    let listener = TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let devices = Devices::with_signer(api.clone(), settings, signer)?;
    if selected_session.is_some() {
        let mut authorization = Err("no authenticated route available".into());
        for endpoint in &endpoints {
            authorization = api.call(&endpoint.url, Method::GET, "/v1/auth/info", Some(&endpoint.session.token), None, None)
                .and_then(|info| {
                    if info["device_leases"] == true || info["installation_leases"] == true
                        || endpoint.session.token.starts_with("gs_") || endpoint.session.token.starts_with("gp_")
                    {
                        devices.claim_for_route(&endpoint.url, &endpoint.session, takeover, info["installation_leases"] == true)?;
                    }
                    Ok(())
                });
            if authorization.is_ok()
                || authorization.as_ref().is_err_and(|error| {
                    error.is::<crate::DeviceAccessError>() || !garlic_client_logic::retry_allowed(Some(&error.to_string()))
                })
            {
                break;
            }
        }
        authorization?;
    }
    let proxy = Arc::new(Proxy {
        #[cfg(feature = "alpha")]
        legacy_extensions: selected_session.is_none(),
        settings: settings.clone(),
        api,
        devices,
        health: health::RouteHealth::new(cfg.mode == "auto" && endpoints.len() > 1,
            &settings.side("installed-gpf")),
        endpoints,
        peers,
        hooks,
        required_exit,
        preferred: Mutex::default(),
        election: Mutex::default(),
        failed: Default::default(),
        timeout: Duration::from_millis(cfg.request_timeout_ms.clamp(1000, 120000)),
        lifetime: Duration::from_secs(24 * 3600),
        cooldown: Duration::from_millis(cfg.cooldown_ms),
        stop,
        managed_subscription: selected_session.is_some(),
        device_failure: Mutex::new(None),
        tunnel_ready,
        active: 0.into(),
        address: listener.local_addr()?,
        metrics: Metrics::default(),
        traffic,
    });
    let generation = settings.stop_generation()?;
    crate::journal::write(&settings.config, "proxy_ready", "");
    crate::journal::connection("proxy_ready", json!({"address":proxy.address,"capacity":512}));
    health::start(&proxy);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let renew = proxy.clone();
    let manager = thread::spawn(move || {
        while rx.recv_timeout(Duration::from_secs(10)).is_err()
            && !renew.stop.load(Ordering::Acquire)
        {
            crate::journal::write(&renew.settings.config, "traffic", &format!("rx_bytes={} tx_bytes={} active={}",
                renew.traffic.rx.load(Ordering::Relaxed), renew.traffic.tx.load(Ordering::Relaxed), renew.active.load(Ordering::Relaxed)));
            if crate::journal::enabled() {
                crate::journal::connection("snapshot", renew.metrics.snapshot(&renew.traffic));
            }
            if let Some(error) = renew.devices.maintain() {
                renew.stop_for_device_authorization(error);
            }
        }
    });
    println!("Garlic CONNECT/SOCKS5 proxy listening on {}", proxy.address);
    if let Some(ready) = ready {
        ready
            .send(proxy.address)
            .map_err(|_| "proxy startup cancelled")?;
    }
    let mut last_control_poll = Instant::now();
    while !proxy.stop.load(Ordering::Acquire) {
        if last_control_poll.elapsed() >= Duration::from_millis(250) {
            last_control_poll = Instant::now();
            if settings.stop_generation()? != generation {
                proxy.stop.store(true, Ordering::Release);
                break;
            }
        }
        match listener.accept() {
            Ok((local, _)) => {
                if proxy.active.load(Ordering::Relaxed) >= 512 {
                    drop(local);
                    continue;
                }
                proxy.active.fetch_add(1, Ordering::Relaxed);
                let p = proxy.clone();
                thread::spawn(move || {
                    if let Err(e) = p.handle(local) {
                        eprintln!("Proxy stream ended: {e}");
                    }
                    p.active.fetch_sub(1, Ordering::Relaxed);
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15))
            }
            Err(e) => return Err(e.into()),
        }
    }
    let _ = tx.send(());
    let _ = manager.join();
    proxy.devices.release();
    if let Some(error) = *proxy.device_failure.lock().unwrap() {
        return Err(error.into());
    }
    Ok(())
}
