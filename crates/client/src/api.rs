use crate::settings::{origin, time, Config, SavedSession, Settings};
use garlic_relay_data::control::{Authority, Principal};
use garlic_state::StateError;
use reqwest::{blocking::Client, Method};
use serde_json::{json, Value};
use std::{
    env,
    io::Read,
    net::{SocketAddr, ToSocketAddrs},
    time::Duration,
};
use uuid::Uuid;

#[cfg(windows)]
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    sync::Arc,
};

#[cfg(all(test, windows))]
#[test]
fn vpn_bootstrap_keeps_usable_routes_and_pins_exchange_socket() {
    let mut config = Config {
        control_urls: vec![
            "https://[2001:db8::1]:8443".into(),
            "https://198.51.100.2:8443".into(),
        ],
        storage_urls: vec!["https://127.0.0.1:18443".into()],
        ..Config::default()
    };
    let (api, bypass) = Api::for_windows_vpn(&mut config,false,&Settings { config: std::env::temp_dir().join("garlic-unit.json") }).unwrap();
    assert_eq!(config.control_urls, ["https://198.51.100.2:8443"]);
    assert_eq!(config.storage_urls, ["https://127.0.0.1:18443"]);
    assert_eq!(bypass, BTreeSet::from([Ipv4Addr::new(198, 51, 100, 2)]));
    assert_eq!(
        api.exchange_peers("198.51.100.2", 8443).unwrap(),
        ["198.51.100.2:8443".parse::<SocketAddr>().unwrap()]
    );
    assert!(api.exchange_peers("2001:db8::1", 8443).is_err());
}

#[cfg(all(test, windows))]
#[test]
fn subscription_login_skips_known_maintenance_before_tls() -> Result<(), StateError> {
    let dir = std::env::temp_dir().join(format!("garlic-control-{}", Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let settings = Settings { config: dir.join("client.json") };
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let host = "s2.cs2u.ru";
    let endpoint = format!("https://{host}:{}", addr.port());
    settings.save_key("fixture-device-token", vec![endpoint.clone()])?;
    let cfg = Config { control_urls: vec![endpoint], storage_urls: Vec::new(), ..Config::default() };
    let mut api = Api::new(&cfg, &settings)?;
    api.client = Client::builder().no_proxy().resolve(host, addr).timeout(Duration::from_millis(300)).build()?;
    garlic_state::save(&settings.side("node-maintenance.json"), &["s2"])?;
    let error = api.admin(&settings, &cfg, "subscription-installation", None).unwrap_err();
    assert_eq!(error.to_string(), "server under maintenance");
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    garlic_state::save(&settings.side("node-maintenance.json"), &Vec::<String>::new())?;
    assert!(api.admin(&settings, &cfg, "subscription-installation", None).is_err());
    assert!(listener.accept().is_ok(), "expected a TLS connection after the node returned");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[derive(Clone)]
pub struct Api {
    #[cfg(target_os = "android")]
    pub(crate) android_roots: Vec<u8>,
    client: Client,
    pairing: std::sync::Arc<crate::pairing::Pairing>,
    config: Config,
    clock_sample: std::sync::Arc<std::sync::Mutex<Option<(u64, std::time::Instant)>>>,
    #[cfg(windows)]
    entry_relay: bool,
    #[cfg(windows)]
    bootstrap: Option<Arc<BTreeMap<String, Vec<SocketAddr>>>>,
}
impl Api {
    fn paired(&self, endpoint: &str, fetch: bool) -> Result<Option<crate::pairing::Paired>, StateError> {
        self.pairing.resolve(endpoint,fetch,&self.client,|der| {
            let mut builder = Self::builder(&self.config)?.add_root_certificate(reqwest::Certificate::from_der(der)?);
            #[cfg(windows)]
            if let Some(peers) = &self.bootstrap {
                for (host,addrs) in peers.iter() { builder = builder.resolve_to_addrs(host,addrs); }
            }
            Ok(builder.build()?)
        })
    }

    pub(crate) fn exchange_ca(&self, endpoint: &str) -> Result<Option<Vec<u8>>,StateError> {
        Ok(self.paired(endpoint,false)?.map(|p| p.der))
    }

    fn send(&self, endpoint: &str, request: impl Fn(&Client)->reqwest::blocking::RequestBuilder)
        -> Result<reqwest::blocking::Response, StateError> {
        let known = self.paired(endpoint,false)?;
        let initial = request(known.as_ref().map(|p| &p.client).unwrap_or(&self.client)).send();
        match initial {
            Err(e) if crate::pairing::unknown_issuer(&e) => {
                #[cfg(windows)]
                if self.entry_relay { return Err(e.into()); }

                let paired = self.paired(endpoint,true)?.ok_or("network CA unavailable")?;
                Ok(request(&paired.client).send()?)
            }
            other => Ok(other?),
        }
    }

    pub fn new(cfg: &Config, settings: &Settings) -> Result<Self, StateError> {
        Ok(Self {
            #[cfg(target_os = "android")]
            android_roots: Vec::new(),
            client: Self::builder(cfg)?.build()?,
            pairing: std::sync::Arc::new(crate::pairing::Pairing::new(settings)),
            config: cfg.clone(),
            clock_sample: Default::default(),
            #[cfg(windows)]
            bootstrap: None,
            #[cfg(windows)]
            entry_relay: false,
        })
    }

    #[cfg(target_os = "android")]
    pub(crate) fn with_android_roots(cfg: &Config, settings: &Settings, pem: &[u8]) -> Result<Self, StateError> {
        let mut api = Self::new(cfg, settings)?;
        let mut builder = Self::builder(cfg)?;
        for root in reqwest::Certificate::from_pem_bundle(pem)? {
            builder = builder.add_root_certificate(root);
        }
        api.client = builder.build()?;
        api.android_roots = pem.to_vec();
        Ok(api)
    }

    pub(crate) fn clock_warning(&self) -> Option<&'static str> {
        let (server, sampled) = (*self.clock_sample.lock().unwrap())?;
        clock_warning(time(), server, sampled.elapsed().as_secs())
    }

    fn builder(cfg: &Config) -> Result<reqwest::blocking::ClientBuilder, StateError> {
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(
                cfg.request_timeout_ms.clamp(100, 120_000),
            ));
        // The bundled Garlic network CA is always trusted. Legacy fleet
        // coordinators (s1/t1/s2…) present leaves signed by it, and the
        // well-known enrollment host on :443 may be retired during the t2
        // migration — enrollment alone must not gate the legacy channel.
        builder = builder.add_root_certificate(
            reqwest::Certificate::from_pem(include_bytes!(
                "../../../apps/rust-shell/rust/assets/garlic-ca.pem"
            ))
            .map_err(|_| "invalid bundled Garlic CA")?,
        );
        if let Some(path) = env::var_os("GARLIC_CA_CERT") {
            let roots = reqwest::Certificate::from_pem_bundle(&std::fs::read(path)?)?;
            if roots.is_empty() {
                return Err("empty GARLIC_CA_CERT".into());
            }
            for root in roots {
                builder = builder.add_root_certificate(root);
            }
        }
        Ok(builder)
    }

    pub(crate) fn exchange_peers(
        &self,
        host: &str,
        port: u16,
    ) -> Result<Vec<SocketAddr>, StateError> {
        #[cfg(windows)]
        if let Some(bootstrap) = &self.bootstrap {
            let peers = bootstrap
                .get(host)
                .ok_or("exchange host is not in the VPN configuration")?;
            return Ok(peers
                .iter()
                .map(|peer| SocketAddr::new(peer.ip(), port))
                .collect());
        }
        Ok((host, port).to_socket_addrs()?.collect())
    }

    #[cfg(windows)]
    pub(crate) fn for_windows_vpn(
        cfg: &mut Config, allow_plugin_only:bool, settings: &Settings,
    ) -> Result<(Self, BTreeSet<Ipv4Addr>), StateError> {
        Self::windows_routes(cfg, allow_plugin_only, settings, false)
    }

    #[cfg(windows)]
    pub(crate) fn windows_routes(
        cfg: &mut Config, allow_plugin_only: bool, settings: &Settings, entry_relay: bool,
    ) -> Result<(Self, BTreeSet<Ipv4Addr>), StateError> {
        if entry_relay {
            cfg.storage_urls = vec!["https://s1.cs2u.ru:8443".into()];
            cfg.control_urls = cfg.storage_urls.clone();
        }
        let maintenance = crate::maintenance::cached(settings)?;
        cfg.storage_urls.retain(|url| crate::maintenance::origin_available(url, &maintenance));
        cfg.control_urls.retain(|url| crate::maintenance::origin_available(url, &maintenance));
        use std::net::IpAddr;

        let mut bootstrap = BTreeMap::new();
        let mut bypass = BTreeSet::new();
        let mut builder = Self::builder(cfg)?;
        for uri in cfg.storage_urls.iter().chain(&cfg.control_urls) {
            let url = reqwest::Url::parse(&origin(uri)?)?;
            let host = url
                .host_str()
                .ok_or("missing gateway address")?
                .trim_matches(['[', ']']);
            if bootstrap.contains_key(host) {
                continue;
            }
            let gateways = vec![host];
            let peers: Vec<_> = gateways.into_iter()
                .filter(|gateway| crate::maintenance::host_available(gateway, &maintenance))
                .filter_map(|gateway| (gateway, 0).to_socket_addrs().ok())
                .flatten()
                .filter(|peer| peer.is_ipv4() || peer.ip().is_loopback())
                .collect();
            if peers.is_empty() {
                continue;
            }
            bypass.extend(peers.iter().filter_map(|peer| match peer.ip() {
                IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
                _ => None,
            }));
            builder = builder.resolve_to_addrs(host, &peers);
            bootstrap.insert(host.to_owned(), peers);
        }
        for urls in [&mut cfg.control_urls, &mut cfg.storage_urls] {
            urls.retain(|uri| {
                reqwest::Url::parse(uri).is_ok_and(|url| {
                    url.host_str()
                        .is_some_and(|host| bootstrap.contains_key(host.trim_matches(['[', ']'])))
                })
            });
        }
        if bootstrap.is_empty() && !allow_plugin_only {
            return Err("no usable bootstrap address for the configured VPN routes".into());
        }
        Ok((
            Self {
                client: builder.build()?,
                pairing: std::sync::Arc::new(crate::pairing::Pairing::new(settings)),
                config: cfg.clone(),
                clock_sample: Default::default(),
                bootstrap: Some(Arc::new(bootstrap)),
                entry_relay,
            },
            bypass,
        ))
    }
    pub(crate) fn route_probe(&self, endpoint: &str, token: &str) -> Result<u64, StateError> {
        let url = format!("{}/v1/auth/info", origin(endpoint)?);
        let response = self.send(endpoint, |client| client.get(&url)
            .bearer_auth(token).timeout(Duration::from_secs(2)))?.error_for_status()?;
        let mut data = Vec::new();
        response.take(16385).read_to_end(&mut data)?;
        if data.len() > 16384 { return Err("route probe exceeded size limit".into()); }
        let info: Value = serde_json::from_slice(&data)?;
        let _: Authority = serde_json::from_value(info["authority"].clone())?;
        Ok(info["load_percent"].as_u64().unwrap_or(0).min(100))
    }

    pub fn call(
        &self,
        endpoint: &str,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        device: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Value, StateError> {
        let authority = origin(endpoint)?;
        #[cfg(windows)]
        let authority = if self.entry_relay {
            if authority != "https://s1.cs2u.ru:8443" { return Err("unsupported entry authority".into()); }
            "https://s1.cs2u.ru:9446".to_owned()
        } else { authority };
        let url = format!("{authority}{path}");
        let sent = std::time::Instant::now();
        let response = self.send(endpoint, |client| {
            let mut req = client.request(method.clone(), &url);
            if let Some(token) = bearer { req = req.bearer_auth(token); }
            if let Some(token) = device { req = req.header("x-garlic-device-token",token); }
            if let Some(body) = body { req = req.json(body); }
            req
        }).map_err(|e| {
            // The nested error distinguishes a TCP failure from a TLS trust
            // failure. Request URLs and authorization headers stay private.
            let e = match e.downcast::<reqwest::Error>() { Ok(e) => (*e).without_url(), Err(e) => return e.to_string() };
            let mut reason = e.to_string();
            let mut source = std::error::Error::source(&e);
            while let Some(cause) = source {
                let detail = cause.to_string();
                if !detail.is_empty() && !reason.ends_with(&detail) {
                    reason.push_str(": ");
                    reason.push_str(&detail);
                }
                source = cause.source();
            }
            reason
        })?;
        if path == "/v1/auth/info" && endpoint.starts_with("https://") && response.status().is_success() && sent.elapsed().as_secs() < 5 {
            if let Some(timestamp) = response.headers().get(reqwest::header::DATE)
                .and_then(|date| date.to_str().ok())
                .and_then(|date| chrono::DateTime::parse_from_rfc2822(date).ok())
                .and_then(|date| u64::try_from(date.timestamp()).ok()) {
                *self.clock_sample.lock().unwrap() = Some((timestamp, std::time::Instant::now()));
            }
        }
        let status = response.status();
        let relay = response.headers().get("x-garlic-relay-transport")
            .and_then(|h| h.to_str().ok()).filter(|v| matches!(*v, "relay-shaped-v2" | "relay-tls-v1" | "direct-egress")).map(str::to_owned);
        let mut bytes = vec![];
        response.take(4_194_305).read_to_end(&mut bytes)?;
        if bytes.len() > 4_194_304 {
            return Err("Garlic API response exceeded size limit".into());
        }
        if !status.is_success() {
            if path.starts_with("/v1/auth/device/") || device.is_some()
                || (path == "/v1/auth/info" && bearer.is_some_and(|key| key.starts_with("gp_")))
            {
                if let Some(error) = crate::DeviceAccessError::from_response(status.as_u16(), &bytes) {
                    return Err(error.into());
                }
                if path.starts_with("/v1/auth/device/") {
                    match status.as_u16() {
                        401 | 403 => return Err(crate::DeviceAccessError::NotAuthorized.into()),
                        402 => return Err(crate::DeviceAccessError::SubscriptionExpired.into()),
                        _ => {}
                    }
                }
            }
            let value = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
            let detail = value["error"]
                .as_str()
                .or_else(|| value["error"]["code"].as_str())
                .unwrap_or("request declined");
            return Err(format!(
                "HTTP {}: {}",
                status.as_u16(),
                detail.chars().take(150).collect::<String>()
            )
            .into());
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        let mut value: Value = serde_json::from_slice(&bytes)?;
        if path == "/v1/infinity/streams" && value.is_object() {
            value["relay_protocol"] = json!(relay);
        }
        Ok(value)
    }
    pub fn login(
        &self,
        settings: &Settings,
        url: &str,
        name: &str,
        password: &str,
    ) -> Result<Value, StateError> {
        let endpoint = origin(url)?;
        let result = self.call(
            &endpoint,
            Method::POST,
            "/v1/auth/login",
            None,
            None,
            Some(&json!({"username":name,"password":password})),
        )?;
        let grant: SavedSession = serde_json::from_value(result.clone())?;
        if !matches!(grant.principal, Principal::User { .. })
            || grant.token.is_empty()
            || grant.expires_at <= time()
        {
            return Err("invalid session in login response".into());
        }
        let confirmation = json!({"logged_in":endpoint,"principal":grant.principal});
        settings.remember(vec![(endpoint, grant)])?;
        Ok(confirmation)
    }
    pub fn connect(&self, settings: &Settings, url: &str, key: &str) -> Result<Value, StateError> {
        let endpoint = origin(url)?;
        // Legacy subscription keys (`gs_`) and paired tokens (`gp_`) only
        // work on fleet coordinators: a non-fleet host (e.g. the cloud
        // passport address) routes the login to the default coordinator.
        let endpoint = match crate::maintenance::legacy_key_fleet_origin(key, &endpoint) {
            Some(fallback) => fallback.to_owned(),
            None => endpoint,
        };
        if let Some(cloud) = crate::cloud::Cloud::open(settings, &endpoint) {
            return self.connect_cloud(settings, &cloud, &endpoint, key);
        }
        // A cloud key (`gu_`) needs a DNS TXT passport. On a non-fleet host
        // without one the legacy call below would only produce an opaque
        // transport error.
        if key.starts_with("gu_")
            && reqwest::Url::parse(&endpoint)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .and_then(|host| crate::maintenance::fleet_node(&host))
                .is_none()
        {
            return Err(match crate::cloud::passport_state(settings, &endpoint) {
                crate::cloud::PassportState::Absent => {
                    "Облачный ключ gu_ не найден по этому адресу: введите адрес сервера Garlic из письма с ключом (например https://s1.cs2u.ru:8443).".into()
                }
                _ => {
                    "Не удалось проверить DNS-паспорт облачного адреса. Проверьте подключение и повторите вход.".into()
                }
            });
        }
        let account = self.call(&endpoint, Method::GET, "/v1/auth/me", Some(key), None, None)?;
        let principal: Principal = serde_json::from_value(account["principal"].clone())?;
        if !matches!(principal, Principal::User { .. }) {
            return Err("server did not return a user account".into());
        }
        let directory = self.call(&endpoint, Method::GET, "/v1/network", Some(key), None, None)?;
        if directory["version"] != 1 {
            return Err("unsupported Garlic network directory".into());
        }
        let mut controls = vec![];
        let mut exits = vec![];
        for node in directory["nodes"]
            .as_array()
            .ok_or("missing network nodes")?
        {
            let dest = match node["role"].as_str() {
                Some("ru") => &mut controls,
                Some("exit") => &mut exits,
                _ => continue,
            };
            let address = origin(node["url"].as_str().ok_or("missing node address")?)?;
            // Retired t1/t2 entry nodes stay out of the 0.9.53 control list.
            if crate::maintenance::is_fleet_control_origin(&address) {
                continue;
            }
            if !dest.contains(&address) {
                dest.push(address);
            }
        }
        if controls.is_empty() {
            controls.push(endpoint.clone());
        }
        let grant = SavedSession {
            token: key.into(),
            expires_at: u64::MAX,
            principal,
            authority: Authority {
                owner_id: Uuid::nil(),
                epoch: 0,
            },
        };
        let entries = std::iter::once(&endpoint)
            .chain(&controls)
            .chain(&exits)
            .map(|u| (u.clone(), grant.clone()))
            .collect();
        settings.remember(entries)?;
        settings.cache("account-cache.json", &account)?;
        settings.cache("network.json", &directory)?;
        let cfg = settings.edit(|cfg| {
            cfg.storage_urls = exits.clone();
            cfg.control_urls = controls.clone();
            Ok(())
        })?;
        garlic_state::save(&settings.side("preferences.json"), &cfg)?;
        Ok(
            json!({"ok":true,"origin":endpoint,"account":account,"control_urls":controls,"direct_urls":exits,"network_id":directory["network_id"]}),
        )
    }

    // -------------------------------------------------------------------------
    // Cloud channel (DNS TXT passport -> Yandex Cloud Function).
    // No passport => legacy paths stay untouched.
    // -------------------------------------------------------------------------

    fn connect_cloud(
        &self,
        settings: &Settings,
        cloud: &crate::cloud::Cloud,
        endpoint: &str,
        key: &str,
    ) -> Result<Value, StateError> {
        let profile = crate::cloud::user_login(cloud, settings, key)?;
        let (grant, _) = SavedSession::from_key(key)?;
        // Best-effort legacy network directory: cloud login only replaces auth.
        let mut controls = vec![endpoint.to_owned()];
        let mut exits = vec![];
        for node in [crate::maintenance::LEGACY_KEY_HOME] {
            let Ok(directory) =
                self.call(node, Method::GET, "/v1/network", Some(key), None, None)
            else {
                continue;
            };
            if directory["version"] != 1 {
                continue;
            }
            for row in directory["nodes"].as_array().cloned().unwrap_or_default() {
                let Some(address) = row["url"].as_str().and_then(|value| origin(value).ok()) else {
                    continue;
                };
                // Retired t1/t2 entry nodes stay out of the 0.9.53 control list.
                if crate::maintenance::is_fleet_control_origin(&address) {
                    continue;
                }
                match row["role"].as_str() {
                    Some("ru") => {
                        if !controls.contains(&address) {
                            controls.push(address);
                        }
                    }
                    Some("exit") => {
                        if !exits.contains(&address) {
                            exits.push(address);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut entries = vec![(endpoint.to_owned(), grant.clone())];
        for url in controls.iter().chain(&exits) {
            entries.push((url.clone(), grant.clone()));
        }
        settings.remember(entries)?;
        let account = json!({
            "user_id": profile.user["user_id"].clone(),
            "role": profile.user["role"].clone(),
            "username": profile
                .record
                .as_ref()
                .and_then(|record| record["username"].as_str())
                .unwrap_or("key-user"),
            "cloud": true,
            "session_expires_at": profile.expires_at,
        });
        settings.cache("account-cache.json", &account)?;
        settings.cache(
            "cloud-account.json",
            &json!({
                "endpoint": endpoint,
                "user_id": profile.user["user_id"].clone(),
                "session_id": profile.session_id,
                "expires_at": profile.expires_at,
                "device_id": profile.device_id,
            }),
        )?;
        let cfg = settings.edit(|cfg| {
            cfg.storage_urls = exits.clone();
            cfg.control_urls = controls.clone();
            Ok(())
        })?;
        garlic_state::save(&settings.side("preferences.json"), &cfg)?;
        Ok(json!({
            "ok": true,
            "origin": endpoint,
            "account": account,
            "control_urls": controls,
            "direct_urls": exits,
            "cloud": true,
        }))
    }

    /// Subscription view of the saved session for `endpoint` (cloud), best-effort.
    #[cfg(windows)]
    fn saved_profile_view(&self, settings: &Settings, endpoint: &str) -> Option<Value> {
        let cloud = crate::cloud::Cloud::open(settings, endpoint)?;
        let store = settings.sessions().ok()?;
        let session = store.entries.get(endpoint)?;
        let profile = crate::cloud::user_login(&cloud, settings, &session.token).ok()?;
        let mut view = crate::cloud::subscription_view(&profile, endpoint);
        view["management_origin"] = json!(endpoint);
        Some(view)
    }

    fn cloud_admin(
        &self,
        settings: &Settings,
        cloud: &crate::cloud::Cloud,
        endpoint: &str,
        op: &str,
        body: Option<&Value>,
        session: &SavedSession,
    ) -> Result<Value, StateError> {
        let cache = settings.side("cloud-account.json");
        let cached: Value = garlic_state::read(&cache).unwrap_or(Value::Null);
        let mut session_id = if cached["endpoint"].as_str() == Some(endpoint) {
            cached["session_id"].as_str().map(str::to_owned)
        } else {
            None
        };
        let mut view = session_id
            .as_deref()
            .and_then(|id| cloud.call("/auth/me", &json!({"session_id": id})).ok());
        if view.is_none() {
            let opened = crate::cloud::user_login(cloud, settings, &session.token)?;
            view = Some(json!({
                "session_id": opened.session_id,
                "expires_at": opened.expires_at,
                "user": opened.user,
                "devices": opened.devices,
                "subscription": opened.subscription.unwrap_or(Value::Null),
                "payload": Value::Null,
                "container": Value::Null,
            }));
            session_id = Some(opened.session_id.clone());
            let _ = garlic_state::save(
                &cache,
                &json!({
                    "endpoint": endpoint,
                    "user_id": opened.user["user_id"].clone(),
                    "session_id": opened.session_id,
                    "expires_at": opened.expires_at,
                    "device_id": opened.device_id,
                }),
            );
        }
        let view = view.ok_or("cloud: профиль недоступен")?;
        let _session_id = session_id.ok_or("cloud: сессия отсутствует")?;
        let user_id = view["user"]["user_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        match op {
            "account" => {
                let account = json!({
                    "user_id": view["user"]["user_id"].clone(),
                    "role": view["user"]["role"].clone(),
                    "username": view["user"]["user_id"].clone(),
                    "cloud": true,
                    "session_expires_at": view["expires_at"].clone(),
                });
                settings.cache("account-cache.json", &account)?;
                Ok(json!({"account": account, "origin": endpoint}))
            }
            "subscription" | "subscription-view" | "subscription-installation" => {
                let full = crate::cloud::user_login(cloud, settings, &session.token)?;
                let mut out = crate::cloud::subscription_view(&full, endpoint);
                out["management_origin"] = json!(endpoint);
                Ok(out)
            }
            "device-revoke" => {
                let device_id = body
                    .and_then(|value| value.get("device_id"))
                    .and_then(Value::as_str)
                    .ok_or("device_id отсутствует")?;
                let public_key = view["user"]["public_key"].as_str();
                crate::cloud::device_revoke(cloud, settings, &user_id, device_id, public_key)
            }
            "list" => {
                let mut admin =
                    crate::cloud::AdminSession::open(settings, endpoint, &session.token)?;
                let users = admin.accounts()?;
                Ok(json!({"users": users}))
            }
            "manage" => {
                let Some(body) = body else {
                    return Err("cloud: тело запроса отсутствует".into());
                };
                let mut admin =
                    crate::cloud::AdminSession::open(settings, endpoint, &session.token)?;
                cloud_manage(&mut admin, body)
            }
            _ => Err(format!("cloud: операция {op} недоступна").into()),
        }
    }

    #[cfg(windows)]
    fn cloud_server_management(
        &self,
        settings: &Settings,
        _endpoint: &str,
        signed_in: &str,
        action: crate::maintenance::InfraOperation,
    ) -> Result<Value, StateError> {
        let mut view = self.saved_profile_view(settings, signed_in).unwrap_or_else(|| json!({
            "display_name": "Администратор",
            "devices": [],
            "manage_servers": true,
            "management_origin": signed_in,
            "source": "cloud",
        }));
        view["manage_servers"] = json!(true);
        view["management_origin"] = json!(signed_in);
        let Some(admin_key) = crate::cloud::load_admin_key(settings) else {
            view["inventory"] = json!({"admin_key": false});
            return Ok(view);
        };
        let mut admin = crate::cloud::AdminSession::open(settings, signed_in, &admin_key)?;
        let inventory = match &action {
            crate::maintenance::InfraOperation::AdminKey { key } => {
                admin.cloud().call("/admin/login", &json!({"key": key}))?;
                crate::cloud::save_admin_key(settings, key)?;
                admin = crate::cloud::AdminSession::open(settings, signed_in, key)?;
                json!({"account_change": {"action": "admin_key", "users": admin.accounts()?}})
            }
            crate::maintenance::InfraOperation::Inspect => json!({"services": []}),
            crate::maintenance::InfraOperation::Accounts => json!({"accounts": admin.accounts()?}),
            crate::maintenance::InfraOperation::AccountCreate { username } => {
                let (user_id, gu_key) = admin.create_user(username, "client")?;
                let row = admin
                    .read_user(&user_id)
                    .ok()
                    .map(|read| crate::cloud::account_row(&read["user"], Some(&read["record"])))
                    .unwrap_or_else(|| json!({"user_id": user_id, "username": username}));
                json!({"account_change": {
                    "action": "create",
                    "username": username,
                    "user": row,
                    "token": gu_key,
                }})
            }
            crate::maintenance::InfraOperation::AccountRemove { username } => {
                let user_id = find_user_by_username(&mut admin, username)?
                    .ok_or("пользователь не найден")?;
                admin.delete_user(&user_id)?;
                json!({"account_change": {"action": "remove", "username": username}})
            }
            crate::maintenance::InfraOperation::AccountIssueKey { username } => {
                let user_id = find_user_by_username(&mut admin, username)?
                    .ok_or("пользователь не найден")?;
                let key = crate::cloud::new_gu_key(&user_id);
                admin.issue_key(&user_id, &key, "issued")?;
                json!({"account_change": {"action": "issue_key", "username": username, "token": key}})
            }
            crate::maintenance::InfraOperation::AccountEnabled { username, enabled } => {
                let user_id = find_user_by_username(&mut admin, username)?
                    .ok_or("пользователь не найден")?;
                admin.update_user(&user_id, &json!({"enabled": enabled}))?;
                json!({"account_change": {
                    "action": if *enabled { "enable" } else { "disable" },
                    "username": username,
                }})
            }
            crate::maintenance::InfraOperation::AccountSubscription { username, subscription } => {
                let user_id = find_user_by_username(&mut admin, username)?
                    .ok_or("пользователь не найден")?;
                let expires = crate::cloud::parse_expiry(subscription)?;
                let patch = match expires {
                    Some(unix) => json!({
                        "subscription_kind": "expires_at",
                        "subscription_expires_at": unix,
                    }),
                    None => json!({"subscription_kind": "unlimited"}),
                };
                admin.update_user(&user_id, &patch)?;
                json!({"account_change": {"action": "subscription", "username": username}})
            }
            crate::maintenance::InfraOperation::SubscriptionExpiry { id, expires } => {
                let user_id = find_subscription(&mut admin, id)?
                    .ok_or("подписка не найдена")?;
                let unix = crate::cloud::parse_expiry(expires)?
                    .ok_or("срок подписки не задан")?;
                admin.update_user(&user_id, &json!({
                    "subscription_kind": "expires_at",
                    "subscription_expires_at": unix,
                }))?;
                json!({"account_change": {"action": "group_expiry", "username": id}})
            }
            crate::maintenance::InfraOperation::SubscriptionEnabled { id, enabled } => {
                let user_id = find_subscription(&mut admin, id)?
                    .ok_or("подписка не найдена")?;
                admin.update_user(&user_id, &json!({"enabled": enabled}))?;
                json!({"account_change": {
                    "action": if *enabled { "group_enable" } else { "group_disable" },
                    "username": id,
                }})
            }
            crate::maintenance::InfraOperation::SubscriptionPremium { id, quota_gb } => {
                let user_id = find_subscription(&mut admin, id)?
                    .ok_or("подписка не найдена")?;
                admin.update_user(&user_id, &json!({"premium_gb": quota_gb}))?;
                json!({"account_change": {"action": "premium", "username": id}})
            }
            crate::maintenance::InfraOperation::SubscriptionKey { id } => {
                let user_id = find_subscription(&mut admin, id)?
                    .ok_or("подписка не найдена")?;
                let key = crate::cloud::new_gu_key(&user_id);
                admin.issue_key(&user_id, &key, "group")?;
                json!({"account_change": {"action": "group_key", "username": id, "token": key}})
            }
            other => {
                let _ = other;
                return Err("cloud: infra-операция недоступна в облачном контуре".into());
            }
        };
        let mut inventory = inventory;
        if let Some(object) = inventory.as_object_mut() {
            object.insert("admin_key".to_owned(), json!(true));
        }
        view["inventory"] = inventory;
        Ok(view)
    }

    #[cfg(windows)]
    pub(crate) fn server_management(&self, settings: &Settings, endpoint: &str, signed_in: &str,
        action: crate::maintenance::InfraOperation) -> Result<Value, StateError> {
        let endpoint = origin(endpoint)?;
        let signed_in = origin(signed_in)?;
        if crate::cloud::Cloud::open(settings, &endpoint).is_some()
            || crate::cloud::Cloud::open(settings, &signed_in).is_some()
        {
            return self.cloud_server_management(settings, &endpoint, &signed_in, action);
        }
        if endpoint != signed_in && (crate::maintenance::operator_node(&endpoint).is_none()
            || crate::maintenance::operator_node(&signed_in).is_none())
        {
            return Err("server is outside the configured fleet".into());
        }
        let sessions = settings.sessions()?;
        let session = sessions.entries.get(&signed_in).filter(|s| s.expires_at > time())
            .ok_or("no current management session")?;
        let mut view = self.call(&signed_in, Method::GET, "/v1/subscription/me", Some(&session.token), None, None)?;
        crate::maintenance::remember(settings, &signed_in, &view)?;
        let changed = action.mutation().map(|(path, body)| {
            self.call(&endpoint, Method::POST, path, Some(&session.token), None, Some(&body))
        }).transpose()?;
        let mut inventory = if action.reads_accounts() {
            match changed {
                None => json!({"accounts": self.call(&endpoint, Method::GET, "/v1/auth/users", Some(&session.token), None, None)?}),
                Some(result) => json!({"account_change": result}),
            }
        } else {
            self.call(&endpoint, Method::GET, "/v1/infra/services", Some(&session.token), None, None)?
        };
        view["management_origin"] = json!(signed_in);
        inventory["endpoint"] = json!(endpoint);
        view["inventory"] = inventory;
        Ok(view)
    }
    pub fn admin(
        &self,
        settings: &Settings,
        cfg: &Config,
        op: &str,
        body: Option<&Value>,
    ) -> Result<Value, StateError> {
        if op == "network-set" {
            if let Some(legacy) = body.and_then(|value| value.get("legacy")) {
                return self.legacy_admin(settings, cfg, legacy);
            }
        }
        let store = settings.sessions()?;
        let (method, path) = match op {
            "account" => (Method::GET, "/v1/auth/me"),
            "subscription" | "subscription-view" | "subscription-installation" => (Method::GET, "/v1/subscription/me"),
            "subscription-key" => (Method::POST, "/v1/subscription/key"),
            "pair-approve" => (Method::POST, "/v1/subscription/pair/approve"),
            "device-revoke" => (Method::POST, "/v1/subscription/device/revoke"),
            "list" => (Method::GET, "/v1/auth/users"),
            "manage" => (Method::POST, "/v1/auth/users"),
            "network" => (Method::GET, "/v1/network"),
            "network-set" => (Method::POST, "/v1/admin/network/policy"),
            _ => return Err("unknown administration operation".into()),
        };
        let mut last: StateError = "no saved session".into();
        #[cfg(windows)]
        let maintenance = crate::maintenance::cached(settings)?;
        let urls = cfg.control_urls.iter().chain(&cfg.storage_urls);
        for endpoint in urls {
            let Some(session) = store
                .entries
                .get(endpoint)
                .filter(|s| s.expires_at > time())
            else {
                continue;
            };
            if let Some(cloud) = crate::cloud::Cloud::open(settings, endpoint) {
                return self.cloud_admin(settings, &cloud, endpoint, op, body, session);
            }
            #[cfg(windows)]
            {
                let offline = !crate::maintenance::origin_available(endpoint, &maintenance);
                if op == "subscription-view" || (offline && matches!(op, "subscription" | "subscription-installation")) {
                    if let Some(view) = crate::subscription_cloud::read(settings, &self.client, endpoint, &session.token) {
                        return Ok(view);
                    }
                }
                if offline {
                    last = "server under maintenance".into();
                    continue;
                }
            }
            #[cfg(windows)]
            if matches!(op, "pair-approve" | "device-revoke") { crate::subscription_cloud::forget(settings)?; }
            match self.call(
                endpoint,
                method.clone(),
                path,
                Some(&session.token),
                None,
                body,
            ) {
                Ok(v) => {
                    #[cfg(windows)]
                    let v = if op == "subscription-installation" {
                        self.bind_installation(settings, endpoint, &session.token, v)?
                    } else { v };
                    #[cfg(windows)]
                    if matches!(op, "subscription-installation" | "subscription-view") {
                        crate::maintenance::remember(settings, endpoint, &v)?;
                        let _ = crate::subscription_cloud::forget(settings);
                        let _ = crate::subscription_cloud::remember(settings, &self.client, endpoint, &session.token, &v);
                    }
                    #[cfg(windows)]
                    let mut v = v;
                    #[cfg(windows)]
                    if v["manage_servers"] == true { v["management_origin"] = json!(endpoint); }
                    return Ok(match op {
                        "account" => {
                            settings.cache("account-cache.json", &v)?;
                            json!({"account":v,"origin":endpoint})
                        }
                        "list" => json!({"users":v}),
                        "network" => json!({"network":v}),
                        _ => v,
                    })
                }
                Err(e) => {
                    // A submitted mutation may already have taken effect when the response is lost.
                    if method != Method::GET
                        || !garlic_client_logic::retry_allowed(Some(&e.to_string()))
                    {
                        return Err(e);
                    }
                    last = e;
                }
            }
        }
        #[cfg(windows)]
        if op == "subscription-installation" && (
            last.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_connect() || e.is_timeout()) ||
            ["HTTP 502", "HTTP 503", "HTTP 504"].iter().any(|status| last.to_string().contains(status))) {
            for endpoint in cfg.control_urls.iter().chain(&cfg.storage_urls) {
                if let Some(session) = store.entries.get(endpoint).filter(|s| s.expires_at > time()) {
                    if let Some(view) = crate::subscription_cloud::read(settings, &self.client, endpoint, &session.token) {
                        return Ok(view);
                    }
                }
            }
        }
        Err(last)
    }

    #[cfg(windows)]
    fn bind_installation(&self, settings: &Settings, endpoint: &str, token: &str, mut live: Value) -> Result<Value, StateError> {
        let devices = live["devices"].as_array().ok_or("invalid subscription response")?;
        let proof = crate::subscription_pairing::generate(settings)?;
        let bound = devices.iter().any(|row| row["id"] == proof["id"] && row["name"] == proof["name"]);
        live["current_device_id"] = proof["id"].clone();
        if bound { return Ok(live); }
        let name = &proof["name"];
        let pair = json!({"code":proof["code"], "name":name});
        if self.call(endpoint, Method::POST, "/v1/subscription/pair/approve", Some(token), None, Some(&pair)).is_err() {
            crate::subscription_cloud::forget(settings)?;
            return Err("Сервер не подтвердил привязку этого компьютера. Проверьте доступ и лимит устройств.".into());
        }
        let mut updated = self.call(endpoint, Method::GET, "/v1/subscription/me", Some(token), None, None)?;
        if !updated["devices"].as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == proof["id"] && row["name"] == proof["name"])) {
            updated["enrollment_error"] = json!("Сервер ещё не подтвердил имя этого компьютера.");
        }
        updated["current_device_id"] = proof["id"].clone();
        Ok(updated)
    }

    fn legacy_admin(
        &self,
        settings: &Settings,
        cfg: &Config,
        request: &Value,
    ) -> Result<Value, StateError> {
        let request = request
            .as_object()
            .ok_or("invalid legacy subscription request")?;
        let selected = request
            .get("origin")
            .map(|value| origin(value.as_str().ok_or("invalid subscription origin")?))
            .transpose()?;
        let operation = request.get("operation");
        if operation.is_some_and(|value| !value.is_object())
            || (operation.is_some() && selected.is_none())
        {
            return Err("subscription changes require a selected origin and an operation".into());
        }
        let method = if operation.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let store = settings.sessions()?;
        let mut last: StateError = "no saved session for a subscription service".into();
        for endpoint in cfg.control_urls.iter().chain(&cfg.storage_urls) {
            if selected.as_ref().is_some_and(|url| url != endpoint) {
                continue;
            }
            let Some(session) = store
                .entries
                .get(endpoint)
                .filter(|session| session.expires_at > time())
            else {
                continue;
            };
            match self.call(
                endpoint,
                method.clone(),
                "/v1/admin/legacy",
                Some(&session.token),
                None,
                operation,
            ) {
                Ok(value) if method == Method::GET => {
                    return Ok(json!({"ok":true,"origin":endpoint,"legacy":value}));
                }
                Ok(value) => return Ok(value),
                Err(error)
                    if method == Method::GET
                        && selected.is_none()
                        && garlic_client_logic::retry_allowed(Some(&error.to_string())) =>
                {
                    last = error;
                }
                Err(error) => return Err(error),
            }
        }
        Err(last)
    }

    pub fn proxy_status(&self, address: std::net::SocketAddr) -> Result<Value, StateError> {
        if !address.ip().is_loopback() {
            return Err("expected loopback proxy address".into());
        }
        self.call(
            &format!("http://{address}"),
            Method::GET,
            "/status",
            None,
            None,
            None,
        )
    }

    pub fn takeover(&self, settings: &Settings, cfg: &Config) -> Result<Value, StateError> {
        let store = settings.sessions()?;
        let devices = crate::device::Devices::new(self.clone(), settings)?;
        let mut last: StateError = "no session".into();
        for endpoint in cfg.control_urls.iter().chain(&cfg.storage_urls) {
            let Some(session) = store
                .entries
                .get(endpoint)
                .filter(|s| s.expires_at > time())
            else {
                continue;
            };
            match devices.claim(endpoint, session, true) {
                Ok(_) => return Ok(json!({"ok":true})),
                Err(e) if garlic_client_logic::retry_allowed(Some(&e.to_string())) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
}


fn cloud_manage(admin: &mut crate::cloud::AdminSession, body: &Value) -> Result<Value, StateError> {
    let action = body["action"].as_str().unwrap_or_default();
    match action {
        "create" => {
            let username = body["username"].as_str().ok_or("username отсутствует")?;
            let role = body["role"].as_str().unwrap_or("client");
            let (user_id, gu_key) = admin.create_user(username, role)?;
            let row = admin
                .read_user(&user_id)
                .ok()
                .map(|read| crate::cloud::account_row(&read["user"], Some(&read["record"])))
                .unwrap_or_else(|| json!({"user_id": user_id, "username": username}));
            Ok(json!({
                "ok": true,
                "action": "create",
                "username": username,
                "user": row,
                "token": gu_key,
            }))
        }
        "issue_key" => {
            let username = body["username"].as_str().ok_or("username отсутствует")?;
            let user_id = find_user_by_username(admin, username)?
                .ok_or("пользователь не найден")?;
            let key = crate::cloud::new_gu_key(&user_id);
            admin.issue_key(&user_id, &key, "issued")?;
            Ok(json!({"ok": true, "action": "issue_key", "username": username, "token": key}))
        }
        "remove" => {
            let username = body["username"].as_str().ok_or("username отсутствует")?;
            let user_id = find_user_by_username(admin, username)?
                .ok_or("пользователь не найден")?;
            admin.delete_user(&user_id)?;
            Ok(json!({"ok": true, "action": "remove", "username": username}))
        }
        "enable" | "disable" => {
            let username = body["username"].as_str().ok_or("username отсутствует")?;
            let enabled = action == "enable";
            let user_id = find_user_by_username(admin, username)?
                .ok_or("пользователь не найден")?;
            admin.update_user(&user_id, &json!({"enabled": enabled}))?;
            Ok(json!({"ok": true, "action": action, "username": username}))
        }
        "subscription" => {
            let username = body["username"].as_str().ok_or("username отсутствует")?;
            let subscription = body["subscription"].as_str().unwrap_or("unlimited");
            let user_id = find_user_by_username(admin, username)?
                .ok_or("пользователь не найден")?;
            let expires = crate::cloud::parse_expiry(subscription)?;
            let patch = match expires {
                Some(unix) => json!({
                    "subscription_kind": "expires_at",
                    "subscription_expires_at": unix,
                }),
                None => json!({"subscription_kind": "unlimited"}),
            };
            admin.update_user(&user_id, &patch)?;
            Ok(json!({"ok": true, "action": "subscription", "username": username}))
        }
        "premium" | "group_key" | "group_enable" | "group_disable" | "group_expiry" => {
            let username = body["username"].as_str().ok_or("username отсутствует")?;
            let user_id = find_subscription(admin, username)?
                .ok_or("подписка не найдена")?;
            match action {
                "premium" => {
                    let quota = body["subscription"]
                        .as_str()
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(0);
                    admin.update_user(&user_id, &json!({"premium_gb": quota}))?;
                }
                "group_key" => {
                    let key = crate::cloud::new_gu_key(&user_id);
                    admin.issue_key(&user_id, &key, "group")?;
                    return Ok(json!({
                        "ok": true,
                        "action": action,
                        "username": username,
                        "token": key,
                    }));
                }
                "group_enable" | "group_disable" => {
                    admin.update_user(&user_id, &json!({"enabled": action == "group_enable"}))?;
                }
                "group_expiry" => {
                    let value = body["subscription"].as_str().unwrap_or("unlimited");
                    let unix = crate::cloud::parse_expiry(value)?
                        .ok_or("срок подписки не задан")?;
                    admin.update_user(&user_id, &json!({
                        "subscription_kind": "expires_at",
                        "subscription_expires_at": unix,
                    }))?;
                }
                _ => {}
            }
            Ok(json!({"ok": true, "action": action, "username": username}))
        }
        _ => Err(format!("cloud: действие {action} неизвестно").into()),
    }
}

pub(crate) fn find_user_by_username(
    admin: &mut crate::cloud::AdminSession,
    username: &str,
) -> Result<Option<String>, StateError> {
    for user in admin.list_users()? {
        let user_id = user["user_id"].as_str().unwrap_or_default();
        let record = admin.read_record(user_id).unwrap_or(None);
        let name = record
            .as_ref()
            .and_then(|record| record["username"].as_str())
            .unwrap_or_default();
        if name == username {
            return Ok(Some(user_id.to_owned()));
        }
    }
    Ok(None)
}

pub(crate) fn find_subscription(
    admin: &mut crate::cloud::AdminSession,
    id: &str,
) -> Result<Option<String>, StateError> {
    for user in admin.list_users()? {
        let user_id = user["user_id"].as_str().unwrap_or_default();
        if user["subscription_id"].as_str() == Some(id) {
            return Ok(Some(user_id.to_owned()));
        }
    }
    for user in admin.list_users()? {
        let user_id = user["user_id"].as_str().unwrap_or_default();
        let record = admin.read_record(user_id).unwrap_or(None);
        let name = record
            .as_ref()
            .and_then(|record| record["subscription_name"].as_str())
            .unwrap_or_default();
        if name == id {
            return Ok(Some(user_id.to_owned()));
        }
    }
    Ok(None)
}

fn clock_warning(local: u64, server: u64, age: u64) -> Option<&'static str> {
    if age > 120 { return None; }
    let server_now = server.saturating_add(age);
    if local.saturating_sub(server_now) >= 60 {
        Some("Часы устройства спешат относительно сервера. Проверьте дату и включите автоматическую установку времени.")
    } else if server_now.saturating_sub(local) >= 60 {
        Some("Часы устройства отстают относительно сервера. Проверьте дату и включите автоматическую установку времени.")
    } else {
        None
    }
}

#[cfg(test)]
#[test]
fn clock_warning_requires_a_recent_measurement_and_a_minute_of_skew() {
    assert!(clock_warning(1065, 1000, 5).unwrap().contains("спешат"));
    assert!(clock_warning(945, 1000, 5).unwrap().contains("отстают"));
    assert_eq!(clock_warning(1064, 1000, 5), None);
    assert_eq!(clock_warning(1005, 1000, 5), None);
    assert_eq!(clock_warning(2000, 1000, 121), None);
}
