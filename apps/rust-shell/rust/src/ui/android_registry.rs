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

#[derive(Default)]
pub(super) struct Login {
    origin: String,
    key: String,
    saved_origins: Option<Vec<String>>,
    pub(super) session: Option<Access>,
}

#[derive(Clone)]
pub(super) struct Access {
    origin: Url,
    key: Option<String>,
    ca: Option<PathBuf>,
}

#[derive(Deserialize)]
struct LegacyStore {
    version: u32,
    entries: BTreeMap<String, LegacySession>,
}

#[derive(Deserialize)]
struct LegacySession {
    token: String,
    expires_at: u64,
}

fn legacy_sessions(directory: Option<&Path>) -> BTreeMap<String, LegacySession> {
    let read = || -> Option<LegacyStore> {
        let file = std::fs::File::open(directory?.join("garlic/client.sessions.json")).ok()?;
        if file.metadata().ok()?.len() > 1024 * 1024 {
            return None;
        }
        serde_json::from_reader(file.take(1024 * 1024 + 1)).ok()
    };
    let Some(mut store) = read().filter(|s| s.version == 1) else {
        return BTreeMap::new();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    store.entries.retain(|url, s| {
        trusted_origin(url).is_ok()
            && s.expires_at > now
            && !s.token.is_empty()
            && s.token.len() <= 16_384
    });
    store.entries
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

impl Login {
    pub(super) fn enter_paired(&mut self, directory: Option<&PathBuf>) -> Result<(), &'static str> {
        self.session = Some(Access {
            origin: trusted_origin(&self.origin)?,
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
                    self.session = Some(Access {
                        origin: trusted_origin(origin)?,
                        key: Some(saved.token),
                        ca: directory.map(|p| p.join("registry-ca.pem")),
                    });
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
        self.session = Some(Access {
            origin: url,
            key: Some(key),
            ca: directory.map(|p| p.join("registry-ca.pem")),
        });
        Ok(true)
    }
}

impl Access {
    pub(super) fn can_manage(&self) -> bool {
        self.key.is_some()
    }

    pub(super) fn request(
        &self,
        operation: Operation,
        app: &winit::platform::android::activity::AndroidApp,
    ) -> Result<Subscription, &'static str> {
        let mut builder = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(12));
        if let Some(path) = &self.ca {
            match std::fs::read(path) {
                Ok(data) => {
                    let ca = reqwest::Certificate::from_pem(&data)
                        .map_err(|_| "Не удалось прочитать сертификат сервера.")?;
                    builder = builder.add_root_certificate(ca);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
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
        if matches!(operation, Operation::Read) {
            if let Some(view) = cloud.as_ref().and_then(|c| c.read()) {
                return Ok(view);
            }
        } else if let Some(cloud) = &cloud {
            cloud.forget()?;
        }
        let call = |path, body: Option<Value>| {
            let url = self
                .origin
                .join(path)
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
            match response.status().as_u16() {
                200 => Ok(response),
                401 | 403 if self.key.is_none() => {
                    Err("Подтвердите QR-код на устройстве с доступом к подписке.")
                }
                401 | 403 => Err("Сервер отклонил ключ подписки."),
                409 => Err("Проверьте срок действия кода и число свободных слотов."),
                _ => Err("Координатор не подтвердил операцию."),
            }
        };
        if self.key.is_none() && !matches!(operation, Operation::Read) {
            return Err("Для управления устройствами войдите по ключу подписки.");
        }
        match operation {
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
            call("/v1/subscription/me", None)?
        } else {
            let (proof, _) = super::pairing_qr::android_proof(
                app,
                "garlic:view:v1:",
                b"Garlic subscription view v1\0",
            )?;
            call(
                "/v1/subscription/device/view",
                Some(serde_json::json!({"proof":proof})),
            )?
        };
        response
            .take(4_194_305)
            .read_to_end(&mut data)
            .map_err(|_| "Не удалось прочитать подписку.")?;
        if data.len() > 4_194_304 {
            return Err("Слишком большой ответ сервера.");
        }
        let live: Value = serde_json::from_slice(&data)
            .map_err(|_| "Сервер вернул неизвестный формат подписки.")?;
        if let Some(cloud) = cloud {
            let _ = cloud.forget();
            if live.get("snapshot_download").is_some() {
                let _ = cloud.remember(&live);
            }
        }
        serde_json::from_value(live).map_err(|_| "Сервер вернул неизвестный формат подписки.")
    }
}
