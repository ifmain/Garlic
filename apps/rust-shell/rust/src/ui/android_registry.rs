use super::registry::{Operation, Subscription};
use super::*;
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use garlic_internal_network::cloud::PassportState;

const PASSPORT_UNREACHABLE: &str =
    "Не удалось связаться с сервером авторизации. Проверьте подключение к сети.";

/// A `gu_` cloud key entered on a host with no DNS passport and no fleet
/// coordinator: the legacy channel below cannot answer it.
const GU_KEY_NO_PASSPORT: &str =
    "Облачный ключ gu_ не найден по этому адресу. Введите адрес сервера Garlic из письма с ключом (например https://s1.cs2u.ru:8443).";

/// Mask cloud-channel failures: the function's own Russian messages pass
/// through, transport internals do not.
fn cloud_message(error: &garlic_internal_network::StateError) -> &'static str {
    let text = error.to_string();
    if text.contains("Устройство отозвано") {
        return "Устройство отозвано из подписки.";
    }
    if text.contains("Устройство принадлежит другому пользователю") {
        return "Устройство принадлежит другому пользователю.";
    }
    if text.contains("HTTP 401") || text.contains("HTTP 403") {
        return "Сервер отклонил ключ подписки.";
    }
    if text.contains("HTTP 404") {
        return "Пользователь не найден в подписке.";
    }
    "Сервер авторизации не ответил. Проверьте подключение."
}

pub(super) struct Login {
    origin: String,
    key: String,
    saved_origins: Option<Vec<String>>,
    pub(super) session: Option<Access>,
    auto_resume: AutoResume,
}

enum AutoResume {
    Unchecked,
    Done,
}

#[derive(Clone)]
pub(super) struct Access {
    origin: Url,
    tunnel: Option<String>,
    key: Option<String>,
    ca: Option<PathBuf>,
}

#[derive(Deserialize)]
struct LegacyStore {
    version: u32,
    entries: BTreeMap<String, LegacySession>,
}

#[derive(Deserialize, Clone)]
struct LegacySession {
    token: String,
    expires_at: u64,
}

fn read_legacy_store(directory: Option<&Path>) -> Option<LegacyStore> {
    let file = std::fs::File::open(directory?.join("garlic/client.sessions.json")).ok()?;
    if file.metadata().ok()?.len() > 1024 * 1024 {
        return None;
    }
    let store: LegacyStore = serde_json::from_reader(file.take(1024 * 1024 + 1)).ok()?;
    (store.version == 1).then_some(store)
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn valid_legacy(origin: &str, session: &LegacySession, now: u64) -> bool {
    trusted_origin(origin).is_ok()
        && session.expires_at > now
        && !session.token.is_empty()
        && session.token.len() <= 16_384
}

fn legacy_sessions(directory: Option<&Path>) -> BTreeMap<String, LegacySession> {
    let mut entries = read_legacy_store(directory).map(|s| s.entries).unwrap_or_default();
    let now = unix_time();
    entries.retain(|url, session| valid_legacy(url, session, now));
    entries
}

pub(super) fn available_exit(directory: Option<&Path>, key: &str, nodes: &[String], country: Option<&str>) -> Option<String> {
    let saved = legacy_sessions(directory);
    garlic_internal_network::maintenance::available_exit(nodes, country,
        |origin| saved.get(origin).is_some_and(|session| session.token == key)).map(str::to_owned)
}

fn maintenance_nodes(directory: Option<&Path>) -> Result<Vec<String>, &'static str> {
    let Some(directory) = directory else { return Ok(Vec::new()); };
    match std::fs::read(directory.join("node-maintenance.json")) {
        Ok(data) => serde_json::from_slice(&data).map_err(|_| "Не удалось прочитать статус узлов."),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err("Не удалось прочитать статус узлов."),
    }
}

#[derive(Deserialize)]
struct SelectedSession {
    origin: String,
}

/// Resolve a saved origin to a coordinator that can serve the token: gs_/gp_
/// keys only work on fleet coordinators, so a session saved on a retired or
/// non-fleet origin resumes against the default coordinator instead.
fn redirect_legacy_origin(origin: &str, token: &str) -> String {
    garlic_internal_network::maintenance::legacy_key_fleet_origin(token, origin)
        .unwrap_or(origin)
        .to_owned()
}

/// Look an entry up by origin, tolerating trailing-slash and case drift between
/// the writers of the session store and the active-session cache.
fn find_entry<'a>(
    entries: &'a BTreeMap<String, LegacySession>,
    origin: &str,
) -> Option<(&'a String, &'a LegacySession)> {
    let trimmed = origin.trim_end_matches('/');
    entries
        .iter()
        .find(|(key, _)| key.trim_end_matches('/').eq_ignore_ascii_case(trimmed))
}

/// Most recently valid session on an available origin. A migrated store may
/// hold several accounts (an old gs_ on a retired node plus a new gu_ in the
/// cloud); expiry picks the last login instead of showing the login form.
fn pick_resumable<'a>(
    entries: &'a BTreeMap<String, LegacySession>,
    now: u64,
    nodes: &[String],
) -> Option<(&'a String, &'a LegacySession)> {
    entries
        .iter()
        .filter(|(url, session)| {
            valid_legacy(url, session, now)
                && garlic_internal_network::maintenance::origin_available(url, nodes)
        })
        .max_by_key(|(_, session)| session.expires_at)
}

fn last_session(directory: Option<&Path>, nodes: &[String]) -> Option<(String, LegacySession)> {
    let directory = directory?;
    let mut store = read_legacy_store(Some(directory))?;
    let now = unix_time();

    // Preferred: the origin recorded by the last successful login. A missing,
    // expired, or unreachable entry falls through to the store below instead
    // of forcing a fresh login.
    if let Ok(file) = std::fs::File::open(directory.join("garlic/client.active-session.json")) {
        let selection = serde_json::from_reader::<_, SelectedSession>(file.take(4096)).ok()?;
        if let Some((key, session)) = find_entry(&store.entries, &selection.origin) {
            let key = (*key).clone();
            let session = (*session).clone();
            if valid_legacy(&key, &session, now) {
                let origin = redirect_legacy_origin(&key, &session.token);
                if garlic_internal_network::maintenance::origin_available(&origin, nodes) {
                    store.entries.remove(&key);
                    return Some((origin, session));
                }
                // Selected origin is under maintenance: keep this account's
                // remaining entries as candidates and continue below.
                let token = session.token.clone();
                store.entries.retain(|_, entry| entry.token == token);
            }
        }
    }

    let (url, session) = pick_resumable(&store.entries, now, nodes)?;
    let session = (*session).clone();
    let origin = redirect_legacy_origin(url, &session.token);
    if !garlic_internal_network::maintenance::origin_available(&origin, nodes) {
        return None;
    }
    store.entries.retain(|_, entry| entry.token == session.token);
    Some((origin, session))
}

fn legacy_access(origin: &str, session: LegacySession, directory: Option<&Path>)
    -> Result<Access, &'static str>
{
    Ok(Access {
        origin: trusted_origin(origin)?,
        tunnel: None,
        key: Some(session.token),
        ca: directory.map(|p| p.join("registry-ca.pem")),
    })
}

fn trusted_origin(text: &str) -> Result<Url, &'static str> {
    let url = Url::parse(text.trim()).map_err(|_| "Проверьте адрес сервера.")?;
    if url.scheme() != "https"
        || url.host().is_none()
        || url.path() != "/"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Введите HTTPS-адрес сервера без пути.");
    }
    Ok(url)
}

impl Default for Login {
    fn default() -> Self {
        Self { origin:"https://hello.cs2u.ru".into(), key:String::new(),saved_origins:None,session:None,auto_resume:AutoResume::Unchecked }
    }
}

impl Login {
    pub(super) fn primary_action(&self, running: bool) -> super::startup_action::Action {
        super::startup_action::action(running,
            matches!(self.auto_resume, AutoResume::Unchecked),
            self.session.as_ref().and_then(Access::tunnel_login).is_some())
    }

    pub(super) fn enter_paired(&mut self, directory: Option<&PathBuf>) -> Result<(), &'static str> {
        self.session = Some(Access {
            origin: trusted_origin(&self.origin)?,
            tunnel: None,
            key: None,
            ca: directory.map(|p| p.join("registry-ca.pem")),
        });
        Ok(())
    }

    pub(super) fn form(
        &mut self,
        ui: &mut Ui,
        p: Palette,
        directory: Option<&PathBuf>,
        clipboard: Option<&str>,
    ) -> Result<bool, &'static str> {
        let directory = directory.map(PathBuf::as_path);
        let origins = self
            .saved_origins
            .get_or_insert_with(|| legacy_sessions(directory).into_keys().collect());
        if !origins.is_empty() {
            label(ui, "Сохранённый вход", 16.0, p.text, true);
            for origin in origins.iter() {
                if button(ui, p, origin, ButtonKind::Secondary).clicked() {
                    let saved = legacy_sessions(directory)
                        .remove(origin)
                        .ok_or("Срок сохранённого входа истёк.")?;
                    self.session = Some(legacy_access(origin, saved, directory)?);
                    return Ok(true);
                }
            }
            ui.add_space(12.0);
        }
        label(ui, "Адрес сервера", 14.0, p.text, true);
        super::registry::input(
            ui,
            p,
            TextEdit::singleline(&mut self.origin)
                .hint_text("https://")
                .char_limit(2048),
        );
        ui.add_space(8.0);
        label(ui, "Ключ подписки", 14.0, p.text, true);
        if let Some(text) = clipboard {
            let text = text.trim();
            if text.is_empty() || text.len() > 1024 || text.chars().any(char::is_whitespace) {
                label(ui, "В буфере обмена нет ключа подписки.", 14.0, p.muted, false);
            } else {
                self.key = text.to_owned();
            }
        }
        super::registry::input(
            ui,
            p,
            TextEdit::singleline(&mut self.key)
                .password(true)
                .char_limit(1024),
        );
        ui.add_space(12.0);
        if !ui
            .add_enabled_ui(
                !self.key.trim().is_empty() && !self.origin.trim().is_empty(),
                |ui| button(ui, p, "Войти по ключу", ButtonKind::Primary),
            )
            .inner
            .clicked()
        {
            return Ok(false);
        }
        let url = trusted_origin(&self.origin)?;
        let key = std::mem::take(&mut self.key).trim().to_owned();
        // Legacy subscription keys (`gs_`) and paired tokens (`gp_`) only
        // work on fleet coordinators: on a non-fleet host (e.g. the default
        // cloud passport address) route to the default coordinator instead
        // of an opaque failure.
        let origin = garlic_internal_network::maintenance::legacy_key_fleet_origin(
            &key,
            url.as_str(),
        )
        .and_then(|fallback| trusted_origin(fallback).ok())
        .unwrap_or(url);
        self.session = Some(Access {
            origin,
            tunnel: None,
            key: Some(key),
            ca: directory.map(|p| p.join("registry-ca.pem")),
        });
        Ok(true)
    }
}

impl Access {
    pub(super) fn tunnel_login(&self) -> Option<(&str,&str)> {
        // A cloud login starts at the passport host; the tunnel origin only
        // becomes known once the record decrypts (subscription_url). Until
        // then a passport-only origin must not be handed to the tunnel.
        if self.tunnel.is_none()
            && self.key.as_deref().is_some_and(|key| key.starts_with("gu_"))
            && self.origin.port().is_none()
        {
            return None;
        }
        Some((self.tunnel.as_deref().unwrap_or(self.origin.as_str()), self.key.as_deref()?))
    }
    pub(super) fn can_manage(&self) -> bool {
        self.key.as_deref().is_some_and(|key| !key.starts_with("gp_"))
    }

    pub(super) fn request(
        &self,
        operation: Operation,
        app: &winit::platform::android::activity::AndroidApp,
    ) -> Result<Subscription, &'static str> {
        let key = super::android_identity::signing_key(app)?.verifying_key();
        let id: String = key.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let mut sub = self.read_registry(operation, app, &id)?;
        if let (Some(nodes), Some(dir), Some(host)) = (&sub.maintenance_nodes, self.ca.as_deref().and_then(|p| p.parent()), self.origin.host_str()) {
            if garlic_internal_network::maintenance::fleet_node(host).is_some() {
                let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| "Не удалось сохранить статус узлов.")?;
                serde_json::to_writer(&mut file, nodes).map_err(|_| "Не удалось записать статус узлов.")?;
                file.persist(dir.join("node-maintenance.json")).map_err(|_| "Не удалось сохранить статус узлов.")?;
            }
        }
        if sub.source.as_deref() != Some("cloud") {
            sub.current_device_id = Some(id.clone());
            if !sub.devices.iter().any(|d| d.id == id) && sub.enrollment_error.is_none() {
                sub.enrollment_error = Some("Этот телефон отсутствует в полученном списке. Обновите подписку при доступном координаторе.".into());
            }
        }
        Ok(sub)
    }

    fn read_registry(&self, operation: Operation, app: &winit::platform::android::activity::AndroidApp, id: &str)
        -> Result<Subscription, &'static str> {
        // Yandex cloud channel: gu_ key + TXT passport. The passport state
        // decides: Found or Failed means the cloud owns this operation (errors
        // surface masked, never against a passport-only host); Absent means the
        // host has no passport and the legacy coordinator below keeps the dual
        // channel during migration.
        if let (Some(key), Some(directory)) = (
            self.key.as_deref().filter(|key| key.starts_with("gu_")),
            self.ca.as_deref().and_then(Path::parent),
        ) {
            let origin = self.origin.as_str();
            let state = garlic_internal_network::cloud::passport_state(
                &garlic_internal_network::cloud::mobile_settings(directory),
                origin,
            );
            if state != PassportState::Absent {
                let outcome = match &operation {
                    Operation::Read => Some(garlic_internal_network::cloud::mobile_subscription(
                        directory, origin, key,
                    )),
                    Operation::Infra { origin: session_origin, .. }
                        if session_origin.trim_end_matches('/') == origin.trim_end_matches('/') =>
                    {
                        let action = match &operation {
                            Operation::Infra { action, .. } => action,
                            _ => unreachable!(),
                        };
                        Some(garlic_internal_network::cloud::mobile_management(
                            directory, origin, key, action,
                        ))
                    }
                    Operation::Revoke(device_id) => Some(
                        garlic_internal_network::cloud::mobile_device_revoke(
                            directory, origin, key, device_id,
                        )
                        .and_then(|_| garlic_internal_network::cloud::mobile_subscription(
                            directory, origin, key,
                        )),
                    ),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    return match outcome {
                        Ok(view) => {
                            // Cloud logins must survive a restart like legacy
                            // ones: persist the session so the next start
                            // resumes instead of asking for the key again.
                            // Best effort — a write failure must not block.
                            let _ = garlic_internal_network::save_mobile_session(directory, origin, key);
                            serde_json::from_value(view)
                                .map_err(|_| "Сервер вернул неизвестный формат подписки.")
                        }
                        Err(error) => {
                            Err(match state {
                                PassportState::Found(_) => cloud_message(&error),
                                _ => PASSPORT_UNREACHABLE,
                            })
                        }
                    };
                }
            }
        }
        // A cloud key (`gu_`) needs a DNS TXT passport. On a non-fleet host
        // without one the legacy coordinator below cannot answer it: say
        // what is wrong instead of guessing at a transport error.
        if self.key.as_deref().is_some_and(|key| key.starts_with("gu_"))
            && self
                .origin
                .host_str()
                .map_or(true, |host| {
                    garlic_internal_network::maintenance::fleet_node(host).is_none()
                })
        {
            return Err(GU_KEY_NO_PASSPORT);
        }
        let mut builder = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(12));
        // The bundled Garlic network CA is always trusted: legacy fleet
        // coordinators present leaves signed by it even when the well-known
        // enrollment host on :443 is gone. A registry CA file, when present,
        // is trusted on top.
        builder = builder.add_root_certificate(
            reqwest::Certificate::from_pem(include_bytes!("../../assets/garlic-ca.pem"))
                .map_err(|_| "Ошибка сертификата Garlic.")?,
        );
        if let Some(path) = &self.ca {
            match std::fs::read(path) {
                Ok(data) => {
                    let ca = reqwest::Certificate::from_pem(&data)
                        .map_err(|_| "Не удалось прочитать сертификат сервера.")?;
                    builder = builder.add_root_certificate(ca);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("Не удалось прочитать сертификат сервера."),
            }
        }
        let client = builder
            .build()
            .map_err(|_| "Не удалось открыть HTTPS-соединение.")?;
        let cloud = self.ca.as_ref().and_then(|path| path.parent()).map(|dir| {
            super::android_cloud::Cloud::new(
                app,
                dir,
                &self.origin,
                self.key.as_deref().unwrap_or(""),
                &client,
            )
        });
        let read_only=matches!(operation, Operation::Read);
        let nodes = maintenance_nodes(self.ca.as_deref().and_then(Path::parent))?;
        if !matches!(operation, Operation::Infra { .. })
            && !garlic_internal_network::maintenance::origin_available(self.origin.as_str(), &nodes)
        {
            if read_only {
                if let Some(view) = cloud.as_ref().and_then(|cloud| cloud.read()) { return Ok(view); }
            }
            return Err("Сервер на обслуживании. Выберите другой сохранённый вход.");
        }
        if !read_only {
            if let Some(cloud)=&cloud {cloud.forget()?;}
        }
        let call_at = |origin: &Url, path, body: Option<Value>| {
            let url = origin.join(path)
                .map_err(|_| "Неверный адрес сервера.")?;
            let req = match body {
                Some(json) => client.post(url).json(&json),
                None => client.get(url),
            };
            let req = match &self.key {
                Some(key) => req.bearer_auth(key),
                None => req,
            };
            let response = req
                .send()
                .map_err(|_| "Проверьте подключение и сертификат сервера.")?;
            let status = response.status().as_u16();
            if read_only && matches!(status, 403 | 409)
                && matches!(path, "/v1/subscription/pair/approve" | "/v1/subscription/device/view" | "/v1/subscription/me")
            {
                let mut body = Vec::new();
                if response.take(4097).read_to_end(&mut body).is_ok()
                    && garlic_internal_network::DeviceAccessError::from_response(status, &body)
                        == Some(garlic_internal_network::DeviceAccessError::NotAuthorized)
                {
                    return Err(DEVICE_SIGN_IN_REQUIRED);
                }
                return Err(if path == "/v1/subscription/pair/approve" {
                    "Не удалось подтвердить привязку. Проверьте число свободных слотов."
                } else {
                    "Сервер отклонил вход в подписку."
                });
            }
            match status {
                200 => Ok(response),
                401 | 403 if self.key.is_none() => {
                    Err("Подтвердите QR-код на устройстве с доступом к подписке.")
                }
                401 | 403 => Err("Сервер отклонил ключ подписки."),
                500..=599 => Err("Координатор временно недоступен."),
                409 => Err("Проверьте срок действия кода и число свободных слотов."),
                _ => Err("Координатор не подтвердил операцию."),
            }
        };
        let call = |path, body| call_at(&self.origin, path, body);
        if self.key.is_none() && !matches!(operation, Operation::Read) {
            return Err("Для управления устройствами войдите по ключу подписки.");
        }
        let mut inventory = None;
        match operation {
            Operation::Infra { endpoint, origin, action } => {
                if origin.trim_end_matches('/') != self.origin.as_str().trim_end_matches('/') {
                    return Err("Сеанс сервера изменился.");
                }
                let target = trusted_origin(&endpoint)?;
                use garlic_internal_network::maintenance::operator_node;
                if target != self.origin &&
                    (operator_node(target.as_str()).is_none() || operator_node(self.origin.as_str()).is_none()) {
                    return Err("Сервер отсутствует в списке узлов Garlic.");
                }
                if action.reads_accounts() {
                    let mut view = call("/v1/subscription/me", None)?.json::<Value>()
                        .map_err(|_| "Не удалось прочитать подписку администратора.")?;
                    let status = if let Some((path, body)) = action.mutation() {
                        let changed = call_at(&target, path, Some(body))?.json::<Value>()
                            .map_err(|_| "Не удалось прочитать результат управления пользователем.")?;
                        serde_json::json!({"account_change": changed})
                    } else {
                        let accounts = call_at(&target, "/v1/auth/users", None)?.json::<Value>()
                            .map_err(|_| "Не удалось прочитать список пользователей.")?;
                        serde_json::json!({"accounts": accounts})
                    };
                    view["management_origin"] = serde_json::json!(self.origin.as_str());
                    view["inventory"] = status;
                    return serde_json::from_value(view).map_err(|_| "Сервер вернул неизвестный формат подписки.");
                }
                if let Some((path, body)) = action.mutation() {
                    call_at(&target, path, Some(body))?;
                }
                let mut status = call_at(&target, "/v1/infra/services", None)?.json::<Value>()
                    .map_err(|_| "Не удалось прочитать состояние служб.")?;
                status["endpoint"] = serde_json::json!(target.as_str());
                inventory = Some(status);
            }
            Operation::Read => (),
            Operation::Revoke(id) => {
                call(
                    "/v1/subscription/device/revoke",
                    Some(serde_json::json!({"device_id":id})),
                )?;
            }
            Operation::Approve { name, code } => {
                call(
                    "/v1/subscription/pair/approve",
                    Some(serde_json::json!({"name":name,"code":code})),
                )?;
            }
        }
        use std::io::Read;
        let mut data = Vec::new();
        let response = if self.key.is_some() {
            call("/v1/subscription/me", None)
        } else {
            let (proof, _) = super::pairing_qr::android_proof(
                app,
                "garlic:device-login:v1:",
                b"Garlic device login v1\0",
            )?;
            let model = super::android_identity::model_name(app);
            let tagged = format!("{}~{}", proof, model);
            call("/v1/subscription/device/view", Some(serde_json::json!({"proof":tagged, "login":true})))
        };
        let response = match response {
            Ok(value) => value,
            Err(error @ ("Проверьте подключение и сертификат сервера." | "Координатор временно недоступен.")) if read_only =>
                return cloud.as_ref().and_then(|c| c.read()).ok_or(error),
            Err(error) => return Err(error),
        };
        response
            .take(4_194_305)
            .read_to_end(&mut data)
            .map_err(|_| "Не удалось прочитать подписку.")?;
        if data.len() > 4_194_304 {
            return Err("Слишком большой ответ сервера.");
        }
        let mut live: Value = serde_json::from_slice(&data)
            .map_err(|_| "Сервер вернул неизвестный формат подписки.")?;
        if read_only && self.can_manage() && live["id"].is_string() {
            let model = super::android_identity::model_name(app);
            let current = live["devices"].as_array().and_then(|rows| rows.iter().find(|row| row["id"] == id));
            if live["devices"].is_array() && current.is_none_or(|row| row["name"] != model) {
                let (code,_)=super::pairing_qr::android_proof(app,"garlic:pair:v1:",b"Garlic subscription pairing v1\0")?;
                match call("/v1/subscription/pair/approve",Some(serde_json::json!({"code":code,"name":model}))) {
                    Ok(_) => (),
                    Err(error) => {
                        if let Some(cloud) = &cloud { let _ = cloud.forget(); }
                        return Err(error);
                    }
                }
                let mut updated=Vec::new();
                call("/v1/subscription/me",None)?.take(4_194_305).read_to_end(&mut updated).map_err(|_|"Не удалось прочитать подписку.")?;
                live=serde_json::from_slice(&updated).map_err(|_|"Сервер вернул неизвестный формат подписки.")?;
            }
        }
        if read_only && live["id"].is_string() {
            if self.key.is_none() {
                let key = live["device_session"].as_str().filter(|key| key.starts_with("gp_") && key.len() <= 128)
                    .ok_or("Сервер не выдал сессию для устройства. Обновите координатор Garlic.")?;
                let directory = self.ca.as_deref().and_then(Path::parent).ok_or("Хранилище входа недоступно.")?;
                garlic_internal_network::save_mobile_session(directory, self.origin.as_str(), key)
                    .map_err(|_| "Не удалось сохранить вход этого устройства.")?;
            } else if let Some((key, directory)) = self.key.as_deref().zip(self.ca.as_deref().and_then(Path::parent)) {
                let _ = garlic_internal_network::save_mobile_session(directory, self.origin.as_str(), key);
            }
        }
        if let Some(cloud) = cloud {
            let _ = cloud.forget();
            if live.get("snapshot_download").is_some() {
                let _ = cloud.remember(&live);
            }
        }
        if live["manage_servers"] == true {
            live["management_origin"] = serde_json::json!(self.origin.as_str());
            if let Some(inventory) = inventory { live["inventory"] = inventory; }
        }
        serde_json::from_value(live).map_err(|_| "Сервер вернул неизвестный формат подписки.")
    }
}

impl Demo {
    pub(super) fn tick_android_resume(&mut self, ctx: &Context) {
        let state = std::mem::replace(&mut self.mobile_login.auto_resume, AutoResume::Done);
        if self.flag("signedOut") || !matches!(state, AutoResume::Unchecked) {
            return;
        }
        if self.mobile_login.session.is_none() {
            let directory = self.config.as_deref();
            let nodes = match maintenance_nodes(directory) {
                Ok(nodes) => nodes,
                Err(message) => { self.notice = Some(message.into()); return; }
            };
            let Some((origin, old)) = last_session(directory, &nodes) else { return };
            self.mobile_login.session = legacy_access(&origin, old, directory).ok();
        }
        if self.mobile_login.session.is_some() {
            self.load_registry(ctx, Operation::Read);
        }
    }
}

impl Login {
    pub(super) fn apply_device_session(&mut self, token: String) {
        if let Some(access) = &mut self.session {
            access.key = Some(token);
        }
    }

    /// Point the tunnel at the subscription server once the record decrypts.
    pub(super) fn set_tunnel(&mut self, url: Option<&str>) {
        let Some(access) = &mut self.session else { return; };
        if let Some(url) = url.and_then(|url| trusted_origin(url).ok()) {
            access.tunnel = Some(url.to_string());
        }
    }

    pub(super) fn reenter(&mut self) {
        if let Some(session) = self.session.take() {
            self.origin = session.origin.to_string();
        }
        self.key.clear();
        self.saved_origins = Some(Vec::new());
        self.auto_resume = AutoResume::Done;
    }

    pub(super) fn reset_after_profile_change(&mut self) {
        *self = Self { auto_resume: AutoResume::Done, ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(origin: &str, expires_at: u64) -> (String, LegacySession) {
        (origin.into(), LegacySession { token: "synthetic-token".into(), expires_at })
    }

    fn entry(origin: &str, token: &str, expires_at: u64) -> (String, LegacySession) {
        (origin.into(), LegacySession { token: token.into(), expires_at })
    }

    #[test]
    fn auto_resume_prefers_the_most_recent_valid_session() {
        let now = 10;
        // A migrated store may hold several accounts with different tokens:
        // the last login (latest expiry) resumes instead of the login form.
        let mut entries = BTreeMap::new();
        entries.insert("https://s1.cs2u.ru:8443".into(), LegacySession { token: "gs_old".into(), expires_at: 11 });
        entries.insert("https://hello.cs2u.ru".into(), LegacySession { token: "gu_new".into(), expires_at: 50 });
        let (url, session) = pick_resumable(&entries, now, &[]).unwrap();
        assert_eq!(url, "https://hello.cs2u.ru");
        assert_eq!(session.token, "gu_new");
        // Expired and untrusted origins are skipped.
        let mut entries = BTreeMap::new();
        entries.insert("https://fixture.invalid/".into(), LegacySession { token: "a".into(), expires_at: 100 });
        entries.insert("https://stale.invalid/".into(), LegacySession { token: "b".into(), expires_at: 9 });
        entries.insert("http://plain.invalid/".into(), LegacySession { token: "c".into(), expires_at: 90 });
        let (url, session) = pick_resumable(&entries, now, &[]).unwrap();
        assert_eq!(url, "https://fixture.invalid/");
        assert_eq!(session.token, "a");
        assert!(pick_resumable(&BTreeMap::new(), now, &[]).is_none());
    }

    #[test]
    fn auto_resume_redirects_legacy_keys_off_retired_origins() {
        assert_eq!(redirect_legacy_origin("https://t2.cs2u.ru:8443", "gs_key"), "https://s1.cs2u.ru:8443");
        assert_eq!(redirect_legacy_origin("https://hello.cs2u.ru", "gu_key"), "https://hello.cs2u.ru");
        assert_eq!(redirect_legacy_origin("https://s2.cs2u.ru:8443", "gs_key"), "https://s2.cs2u.ru:8443");
    }

    #[test]
    fn find_entry_tolerates_origin_format_drift() {
        let mut entries = BTreeMap::new();
        entries.insert("https://fixture.invalid".into(), LegacySession { token: "t".into(), expires_at: 11 });
        let (key, session) = find_entry(&entries, "https://fixture.invalid/").unwrap();
        assert_eq!(key, "https://fixture.invalid");
        assert_eq!(session.token, "t");
        assert!(find_entry(&entries, "https://FIXTURE.invalid").is_some());
        assert!(find_entry(&entries, "https://missing.invalid/").is_none());
    }
}
