use super::screens::{detail_row, framed, link};
use super::*;
use garlic_client_logic::management::{InfraOperation, FLEET, operator_node};
use serde::Deserialize;
#[cfg(windows)]
use std::io::Write;
use std::sync::mpsc;
#[cfg(windows)]
use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};

#[derive(Deserialize)]
pub(super) struct Subscription {
    #[cfg(target_os = "android")]
    #[serde(default)]
    device_session: Option<String>,
    #[serde(default)]
    pub(super) manage_servers: bool,
    #[serde(default)]
    pub(super) management_origin: Option<String>,
    #[serde(default)]
    pub(super) inventory: Option<Value>,
    #[serde(default)]
    pub(super) enrollment_error: Option<String>,
    #[serde(default)]
    pub(super) current_device_id: Option<String>,
    pub(super) display_name: String,
    device_limit: Option<u64>,
    #[serde(default)]
    pub(super) premium_gb: Option<u64>,
    pub(super) devices: Vec<Device>,
    #[serde(default)]
    pub(super) maintenance_nodes: Option<Vec<String>>,
    #[serde(default)]
    pub(super) source: Option<String>,
    /// Tunnel origin from the decrypted cloud record; the login origin may be
    /// a passport-only host that carries no tunnel.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    #[serde(default)]
    pub(super) subscription_url: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct Device {
    pub(super) id: String,
    pub(super) name: String,
}

#[derive(Default)]
pub(super) enum RegistryView {
    #[default]
    Idle,
    Loading(mpsc::Receiver<Result<Subscription, &'static str>>),
    Ready(Subscription),
    Failed(&'static str),
}

pub(super) enum Operation {
    #[cfg(windows)] Login(String,String),
    Read,
    Revoke(String),
    Infra { endpoint: String, origin: String, action: InfraOperation },
    Approve { name: String, code: String },
}

#[derive(Default)]
pub(super) struct PairingForm {
    #[cfg(windows)] origin:String,
    #[cfg(windows)] key:String,
    pub(super) qr: super::pairing_qr::PairingQr,
    code: String,
}

#[cfg(windows)]
fn read_subscription(operation: Operation) -> Result<Subscription, &'static str> {
    let read_only = matches!(operation, Operation::Read);
    let path = std::env::current_exe()
        .map_err(|_| "Не удалось определить путь к Garlic.")?
        .with_file_name("garlic-internal-network.exe");
    if let Operation::Infra { endpoint, origin, action } = &operation {
        let mut query = Command::new(&path)
            .args(["infra", endpoint, origin, "--action-stdin"])
            .creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .spawn().map_err(|_| "Не удалось запустить Garlic.")?;
        let body = serde_json::to_vec(action).map_err(|_| "Не удалось подготовить запрос управления.")?;
        let mut input = query.stdin.take().ok_or("Недоступен ввод запроса.")?;
        input.write_all(&body).map_err(|_| "Не удалось передать запрос управления.")?;
        drop(input);
        let output = query.wait_with_output().map_err(|_| "Garlic не вернул результат управления.")?;
        if !output.status.success() { return Err("Не удалось получить подтверждение от сервера."); }
        return serde_json::from_slice(&output.stdout).map_err(|_| "Не удалось прочитать состояние служб.");
    }
    if let Operation::Login(origin, key) = &operation {
        if !origin.starts_with("https://") {return Err("Введите HTTPS-адрес Garlic.")}
        let mut child=Command::new(&path).args(["connect", origin,"--key-stdin"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x08000000).spawn().map_err(|_|"Не удалось запустить Garlic.")?;
        let sent=child.stdin.take().ok_or("Недоступен ввод ключа.")?.write_all(key.as_bytes());
        let status=child.wait().map_err(|_|"Не удалось получить ответ Garlic.")?;
        if sent.is_err() || !status.success(){return Err("Сервер отклонил вход. Проверьте адрес и ключ подписки.")}
    }
    if let Operation::Approve { name, code } = &operation {
        let mut child = Command::new(&path)
            .args(["subscription", "approve", name, "--code-stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .map_err(|_| "Не удалось запустить клиент Garlic.")?;
        let sent = child
            .stdin
            .take()
            .expect("piped input")
            .write_all(code.as_bytes());
        let status = child
            .wait()
            .map_err(|_| "Не удалось получить ответ клиента.")?;
        if sent.is_err() || !status.success() {
            return Err(
                "Не удалось привязать устройство. Проверьте срок действия кода и число свободных слотов.",
            );
        }
    }
    if let Operation::Revoke(id) = operation {
        let status = Command::new(&path)
            .args(["subscription", "revoke", &id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .status()
            .map_err(|_| "Не удалось запустить клиент Garlic.")?;
        if !status.success() {
            return Err("Не удалось подтвердить отзыв устройства. Обновите список.");
        }
    }
    let mut query = Command::new(path);
    query.arg("subscription");
    if read_only {
        query.arg("installation");
    }
    let output = query
        .stdin(Stdio::null())
        .creation_flags(0x08000000)
        .output()
        .map_err(|_| "Не удалось запустить клиент Garlic.")?;
    if !output.status.success() {
        return Err(
            if String::from_utf8_lossy(&output.stderr).contains("no saved session") {
                "Для просмотра устройств войдите в Garlic со своим ключом."
            } else {
                "Не удалось получить подписку. Проверьте подключение и доступ по ключу."
            },
        );
    }
    serde_json::from_slice(&output.stdout).map_err(|_| "Сервер вернул неизвестный формат подписки.")
}

pub(super) fn input(ui: &mut Ui, p: Palette, field: TextEdit<'_>) {
    let width = ui.available_width();
    Frame::new()
        .fill(p.surface)
        .corner_radius(10)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.add(
                field
                    .frame(false)
                    .desired_width((width - 24.0).max(1.0))
                    .font(FontId::proportional(16.0))
                    .text_color(p.text),
            );
        });
}

impl Demo {
    pub(super) fn poll_registry(&mut self) {
        if let Some(receiver) = self.infra_update.take() {
            match receiver.try_recv() {
                Ok(Ok(mut data)) => {
                    if let RegistryView::Ready(previous) = &mut self.registry {
                        let old = previous.inventory.take().unwrap_or_default();
                        let new = data.inventory.get_or_insert_with(|| serde_json::json!({}));
                        if new.get("services").is_none() {
                            for (name, value) in old.as_object().into_iter().flatten() {
                                if new.get(name).is_none() { new[name] = value.clone(); }
                            }
                        } else if let Some(accounts) = old.get("accounts") {
                            new["accounts"] = accounts.clone();
                        }
                        if let Some(result) = new.as_object_mut().and_then(|object| object.remove("account_change")) {
                            if let Some(users) = result.get("users") {
                                new["accounts"] = users.clone();
                            } else if result["action"] == "create" {
                                if let (Some(rows), Some(user)) = (new["accounts"].as_array_mut(), result.get("user")) {
                                    rows.push(user.clone());
                                }
                            }
                            if self.page == Page::Users {
                                if let Some(key) = result.get("token") { new["issued_account_key"] = key.clone(); }
                                self.notice = Some("Изменения сохранены.".into());
                            }
                        }
                    }
            #[cfg(target_os = "android")]
            self.mobile_login.set_tunnel(data.subscription_url.as_deref());
                    self.registry = RegistryView::Ready(data);
                }
                Ok(Err(message)) => self.notice = Some(message.into()),
                Err(mpsc::TryRecvError::Disconnected) => self.notice = Some("Сервер не ответил на запрос управления.".into()),
                Err(mpsc::TryRecvError::Empty) => self.infra_update = Some(receiver),
            }
        }
        if let RegistryView::Loading(receive) = &self.registry {
            match receive.try_recv() {
                Ok(Ok(data)) => {
                    #[cfg(target_os = "android")]
                    let data = {
                        let mut data = data;
                        if let Some(token) = data.device_session.take() {
                            self.mobile_login.apply_device_session(token);
                        }
                        self.mobile_login.set_tunnel(data.subscription_url.as_deref());
                        data
                    };
                    self.registry = RegistryView::Ready(data);
                }
                Ok(Err(message)) => self.registry = RegistryView::Failed(message),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.registry = RegistryView::Failed("Не удалось прочитать подписку.")
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
    }

    pub(super) fn server_settings(&mut self, ui: &mut Ui) {
        if self.flag("signedOut") { return; }
        if matches!(self.registry, RegistryView::Idle) { self.load_registry(ui.ctx(), Operation::Read); }
        self.poll_registry();
        let RegistryView::Ready(sub) = &self.registry else { return };
        let Some(origin) = sub.management_origin.as_ref().filter(|_| sub.manage_servers) else { return };
        let p = self.palette;
        if link(ui, p, "profile", Page::Users.title(), "Подписки и доступ пользователей").clicked() {
            self.navigate(Page::Users);
            return;
        }
        let endpoint = sub.inventory.as_ref().and_then(|v| v["endpoint"].as_str()).unwrap_or(origin);
        let mut operation = None;
        ui.add_enabled_ui(self.infra_update.is_none(), |ui| {
            ui.collapsing("Управление серверами", |ui| {
                if operator_node(origin).is_some() {
                    ui.horizontal_wrapped(|ui| {
                        for (name, node) in FLEET {
                            if ui.selectable_label(operator_node(endpoint) == operator_node(node), name).clicked() {
                                operation = Some((node, InfraOperation::Inspect));
                            }
                        }
                    });
                }
                if button(ui, p, "Обновить состояние служб", ButtonKind::Secondary).clicked() {
                    operation = Some((endpoint, InfraOperation::Inspect));
                }
                if let Some(inventory) = &sub.inventory {
                    if let Some(diagnostics) = inventory.get("diagnostics") {
                        if let Some(rss) = diagnostics["rss_kib"].as_u64() {
                            label(ui, format!("Память Garlic · {:.1} МиБ", rss as f64 / 1024.0), 14.0, p.text, false);
                        }
                        if let Some(load) = diagnostics["load_1m"].as_f64() {
                            label(ui, format!("Нагрузка за минуту · {load:.2}"), 14.0, p.muted, false);
                        }
                        if let Some(stages) = diagnostics["stages"].as_array() {
                            ui.collapsing("Запросы с запуска службы", |ui| {
                                for stage in stages.iter().filter(|stage| stage["requests"].as_u64().unwrap_or(0) > 0) {
                                    let name = match stage["stage"].as_str().unwrap_or_default() {
                                        "discovery" => "Поиск сервера", "login" => "Вход", "profile" => "Профиль",
                                        "directory" => "Список узлов", "device_claim" => "Авторизация устройства",
                                        "device_check" => "Проверка устройства", "device_renew" => "Продление доступа",
                                        "subscription" => "Подписки", "account_admin" => "Управление пользователями",
                                        "fleet_admin" => "Управление серверами", "stream_open" => "Каналы",
                                        "exchange_open" => "Подключения", _ => continue,
                                    };
                                    label(ui, format!("{name} · {} запросов · {} ответов 4xx · {} ответов 5xx · {} дольше 1 с",
                                        stage["requests"], stage["client_errors"], stage["server_errors"], stage["slow"]),
                                        14.0, p.muted, false);
                                }
                            });
                        }
                    }
                    if let Some(rows) = inventory["services"].as_array() {
                        for row in rows {
                            let state = match row["state"].as_str() {
                                Some("active") => "Работает", Some("inactive") => "Остановлена",
                                Some("failed") => "Ошибка", Some("unknown") | None => "Нет данных", Some(other) => other,
                            };
                            label(ui, format!("{} · {state}", row["name"].as_str().unwrap_or("Служба")), 14.0, p.text, false);
                        }
                    }
                    if let Some(profile) = inventory["stunnel"]["profile"].as_str() {
                        let active = inventory["stunnel"]["active"].as_bool().unwrap_or(false);
                        let title = if active {"Остановить Stunnel"} else {"Запустить Stunnel"};
                        if button(ui,p,title,ButtonKind::Secondary).clicked() {
                            operation = Some((endpoint, InfraOperation::Stunnel { profile:profile.into(), enabled:!active }));
                        }
                    }
                    if let Some(leases) = inventory["device_leases"].as_bool() {
                        label(ui, if leases {"Проверка сессий устройств включена"} else {"Поддерживаются старые клиенты без сессии устройства"}, 14.0, p.muted, false);
                    }
                }
                if let Some(nodes) = &sub.maintenance_nodes {
                    for (name, _) in FLEET {
                        let node = name.to_ascii_lowercase();
                        let active = nodes.contains(&node);
                        ui.horizontal_wrapped(|ui| {
                            label(ui, name, 15.0, p.text, true);
                            if button(ui, p, if active {"Вернуть в работу"} else {"На обслуживание"}, ButtonKind::Quiet).clicked() {
                                operation = Some((endpoint, InfraOperation::Maintenance { node, enabled:!active }));
                            }
                        });
                    }
                }
            });
        });
        if let Some((endpoint, action)) = operation {
            let op = Operation::Infra { endpoint:endpoint.into(), origin:origin.clone(), action };
            self.load_registry(ui.ctx(), op);
        }
    }

    pub(super) fn clear_account_key(&mut self) {
        if let RegistryView::Ready(sub) = &mut self.registry {
            if let Some(inventory) = sub.inventory.as_mut().and_then(Value::as_object_mut) {
                inventory.remove("issued_account_key");
            }
        }
    }

    pub(super) fn users_page(&mut self, ui: &mut Ui) {
        if self.flag("signedOut") { return; }
        if matches!(self.registry, RegistryView::Idle) { self.load_registry(ui.ctx(), Operation::Read); }
        self.poll_registry();
        let p = self.palette;
        let RegistryView::Ready(sub) = &self.registry else {
            if let RegistryView::Failed(message) = self.registry {
                label(ui, message, 14.0, p.muted, false);
                if button(ui, p, "Повторить", ButtonKind::Secondary).clicked() {
                    self.load_registry(ui.ctx(), Operation::Read);
                }
            } else {
                label(ui, "Проверяем права доступа…", 14.0, p.muted, false);
            }
            return;
        };
        let Some(origin) = sub.management_origin.clone().filter(|_| sub.manage_servers) else {
            label(ui, "Войдите с ключом аккаунта администратора.", 14.0, p.muted, false);
            return;
        };
        let inventory = sub.inventory.as_ref();
        let rows = inventory.and_then(|data| data["accounts"].as_array());
        let load_id = ui.id().with(("load-users", origin.as_str()));
        let section_id = ui.id().with("account-section");
        let mut services = ui.data(|data| data.get_temp::<bool>(section_id).unwrap_or_default());
        let mut action = None;
        let mut dismiss_key = false;
        let cloud_admin_missing = sub.source.as_deref() == Some("cloud")
            && inventory
                .map(|data| data["admin_key"].as_bool() != Some(true))
                .unwrap_or(false);
        ui.add_enabled_ui(self.infra_update.is_none(), |ui| {
            framed(ui, p, true, 0.0, |ui| {
                ui.columns(2, |columns| {
                    for (column, (value, title)) in columns.iter_mut().zip([(false, "Подписки"), (true, "Служебные")]) {
                        let (fill, ink) = if services == value { (p.accent, p.on_accent) } else { (p.page, p.text) };
                        if column.add_sized([column.available_width(), 34.0],
                            Button::new(RichText::new(title).color(ink))
                                .fill(fill)
                                .stroke(Stroke::NONE).corner_radius(17)).clicked() {
                            services = value;
                        }
                    }
                });
            });
            ui.data_mut(|data| data.insert_temp(section_id, services));
            if cloud_admin_missing {
                framed(ui, p, true, 0.0, |ui| {
                    label(ui, "Ключ администратора не задан.", 16.0, p.text, true);
                    label(ui, "Введите ключ администратора, чтобы управлять пользователями и подписками.", 13.0, p.muted, false);
                    let key_id = ui.id().with("cloud-admin-key");
                    let mut key = ui.data_mut(|data| data.get_temp::<String>(key_id)).unwrap_or_default();
                    input(ui, p, TextEdit::singleline(&mut key).hint_text("Ключ администратора").char_limit(512).password(true));
                    if ui.add_enabled_ui(!key.trim().is_empty(), |ui| {
                        button(ui, p, "Войти как администратор", ButtonKind::Primary)
                    }).inner.clicked() {
                        action = Some(InfraOperation::AdminKey { key: key.trim().to_owned() });
                        key.clear();
                    }
                    ui.data_mut(|data| data.insert_temp(key_id, key));
                });
            }
            if button(ui, p, "Обновить список", ButtonKind::Secondary).clicked()
                || (rows.is_none() && !ui.data(|data| data.get_temp::<bool>(load_id).unwrap_or(false)))
            {
                action = Some(InfraOperation::Accounts);
                ui.data_mut(|data| data.insert_temp(load_id, true));
            }
            if let Some(key) = inventory.and_then(|data| data["issued_account_key"].as_str()) {
                framed(ui, p, true, 0.0, |ui| {
                    label(ui, "Ключ входа готов", 16.0, p.text, true);
                    if button(ui, p, "Скопировать ключ", ButtonKind::Primary).clicked() {
                        ui.ctx().copy_text(key.to_owned());
                    }
                    dismiss_key = button(ui, p, "Готово", ButtonKind::Quiet).clicked();
                });
            }
            if !services {
                let name_id = ui.id().with("new-user-name");
                let mut name = ui.data_mut(|data| data.get_temp::<String>(name_id)).unwrap_or_default();
                input(ui, p, TextEdit::singleline(&mut name).hint_text("Имя новой подписки").char_limit(64));
                if ui.add_enabled_ui(!name.trim().is_empty() && name.trim().len() <= 64, |ui| {
                    button(ui, p, "Добавить подписку", ButtonKind::Primary)
                }).inner.clicked() {
                    action = Some(InfraOperation::AccountCreate { username: name.trim().into() });
                    name.clear();
                }
                ui.data_mut(|data| data.insert_temp(name_id, name));
            }
            if let Some(rows) = rows {
                let mut groups = std::collections::BTreeMap::<(&str, &str), Vec<&Value>>::new();
                for row in rows {
                    let Some(username) = row["username"].as_str() else { continue };
                    if username.starts_with("garlic-subscription-") { continue; }
                    let service = row["account_kind"] == "service" || (row["subscription_id"].is_null()
                        && (username.starts_with("svc-") || username == "sni_gateway"));
                    if services != service { continue; }
                    let group = row["subscription_id"].as_str().unwrap_or(username);
                    let title = row["subscription_name"].as_str().unwrap_or(username);
                    groups.entry((title, group)).or_default().push(row);
                }
                if groups.is_empty() { label(ui, "Список пуст", 14.0, p.muted, false); }
                for ((title, group), members) in groups {
                    let representative = members[0];
                    ui.push_id(group, |ui| framed(ui, p, true, 0.0, |ui| {
                        label(ui, title, 17.0, p.text, true);
                        if let Some(limit) = representative.get("device_limit") {
                            if let Some(count) = representative["active_devices"].as_u64() {
                                let title = limit.as_u64().map_or_else(
                                    || format!("Привязано устройств: {count} · без лимита"),
                                    |limit| format!("Привязано устройств: {count} из {limit}"),
                                );
                                match representative["devices"].as_array() {
                                    Some(devices) if !devices.is_empty() => {
                                        ui.collapsing(title, |ui| {
                                            for device in devices {
                                                let name = device["name"].as_str().unwrap_or("Устройство");
                                                label(ui, name, 14.0, p.text, false);
                                            }
                                        });
                                    }
                                    Some(_) => { label(ui, title, 14.0, p.muted, false); }
                                    None => {
                                        label(ui, title, 14.0, p.muted, false);
                                        label(ui, "Список устройств недоступен", 13.0, p.muted, false);
                                    }
                                }
                            }
                            if let Some(legacy) = representative["legacy_online"].as_array().filter(|rows| !rows.is_empty()) {
                                ui.collapsing(format!("Старые клиенты онлайн: {}", legacy.len()), |ui| {
                                    for device in legacy {
                                        let alias = device["alias"].as_str().unwrap_or("Старый клиент");
                                        let id = device["id"].as_str().and_then(|id| id.get(..8)).unwrap_or_default();
                                        label(ui, format!("{alias} · {id}"), 14.0, p.text, false);
                                    }
                                });
                            }
                        }
                        if let Some(id) = representative["subscription_id"].as_str().filter(|_| !services) {
                            let enabled = members.iter().any(|row| row["enabled"] == true);
                            let admin = members.iter().any(|row| row["role"] == "admin");
                            ui.horizontal_wrapped(|ui| {
                                if enabled && button(ui, p, "Ключ подписки", ButtonKind::Secondary).clicked() {
                                    action = Some(InfraOperation::SubscriptionKey { id: id.into() });
                                }
                                if !admin && button(ui, p, if enabled { "Отключить подписку" } else { "Включить подписку" }, ButtonKind::Quiet).clicked() {
                                    action = Some(InfraOperation::SubscriptionEnabled { id: id.into(), enabled: !enabled });
                                }
                            });
                            if !admin {
                                ui.collapsing("Срок подписки", |ui| {
                                    let key = ui.id().with("group-expiry");
                                    let mut expiry = ui.data_mut(|data| data.get_temp::<String>(key))
                                        .unwrap_or_else(|| representative["subscription_expires_utc"].as_str().unwrap_or("unlimited").into());
                                    input(ui, p, TextEdit::singleline(&mut expiry).hint_text("Дата UTC или unlimited").char_limit(64));
                                    ui.data_mut(|data| data.insert_temp(key, expiry.clone()));
                                    if !expiry.trim().is_empty() && button(ui, p, "Сохранить срок", ButtonKind::Secondary).clicked() {
                                        action = Some(InfraOperation::SubscriptionExpiry { id: id.into(), expires: expiry.trim().into() });
                                    }
                                });
                            }
                            let active = representative["premium_gb"].as_u64();
                            let title = active.map_or("Выдать премиум".into(), |quota| format!("★ Премиум · {quota} ГБ"));
                            ui.collapsing(title, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for (name, quota) in [("Light · 5 ГБ", 5), ("Premium · 20 ГБ", 20), ("Max · 100 ГБ", 100)] {
                                        if button(ui, p, name, ButtonKind::Secondary).clicked() {
                                            action = Some(InfraOperation::SubscriptionPremium { id: id.into(), quota_gb: quota });
                                        }
                                    }
                                });
                                let quota_id = ui.id().with("premium-quota");
                                let mut quota = ui.data_mut(|data| data.get_temp::<String>(quota_id)).unwrap_or_default();
                                input(ui, p, TextEdit::singleline(&mut quota).hint_text("Свой лимит, ГБ").char_limit(7));
                                ui.data_mut(|data| data.insert_temp(quota_id, quota.clone()));
                                if let Ok(value) = quota.parse::<u32>() {
                                    if (1..=1_000_000).contains(&value) && button(ui, p, "Сохранить лимит", ButtonKind::Secondary).clicked() {
                                        action = Some(InfraOperation::SubscriptionPremium { id: id.into(), quota_gb: value });
                                    }
                                }
                                if active.is_some() && button(ui, p, "Снять премиум", ButtonKind::Quiet).clicked() {
                                    action = Some(InfraOperation::SubscriptionPremium { id: id.into(), quota_gb: 0 });
                                }
                            });
                            return;
                        }
                        let multiple = members.len() > 1;
                        let show_members = |ui: &mut Ui| {
                            for row in members {
                                let Some(username) = row["username"].as_str() else { continue };
                                let admin = row["role"] == "admin";
                                let enabled = row["enabled"] == true;
                                ui.push_id(username, |ui| {
                                    if multiple || username != title { label(ui, username, 14.0, p.text, true); }
                                    let status = if admin { "Администратор" } else if !enabled { "Отключён" }
                                        else if row["status"] == "expired" { "Подписка истекла" } else { "Активен" };
                                    label(ui, status, 14.0, p.muted, false);
                                    let expires = row["subscription_expires_utc"].as_str();
                                    if let Some(value) = expires { label(ui, format!("Подписка до {value}"), 14.0, p.muted, false); }
                                    if !admin {
                                        ui.horizontal_wrapped(|ui| {
                                            if enabled && button(ui, p, "Выпустить ключ", ButtonKind::Quiet).clicked() {
                                                action = Some(InfraOperation::AccountIssueKey { username: username.into() });
                                            }
                                            if button(ui, p, if enabled { "Отключить" } else { "Включить" }, ButtonKind::Quiet).clicked() {
                                                self.confirm = Some(Confirm::AccountEnabled {
                                                    origin: origin.clone(), username: username.into(), enabled: !enabled,
                                                });
                                            }
                                            if button(ui, p, "Удалить", ButtonKind::Quiet).clicked() {
                                                self.confirm = Some(Confirm::AccountRemove { origin: origin.clone(), username: username.into() });
                                            }
                                        });
                                        if !services {
                                            ui.collapsing("Изменить срок доступа", |ui| {
                                                let key = ui.id().with("subscription-expiry");
                                                let mut value = ui.data_mut(|data| data.get_temp::<String>(key))
                                                    .unwrap_or_else(|| expires.unwrap_or("unlimited").into());
                                                input(ui, p, TextEdit::singleline(&mut value).hint_text("Дата UTC или unlimited").char_limit(64));
                                                ui.data_mut(|data| data.insert_temp(key, value.clone()));
                                                if !value.trim().is_empty() && button(ui, p, "Сохранить срок", ButtonKind::Secondary).clicked() {
                                                    action = Some(InfraOperation::AccountSubscription {
                                                        username: username.into(), subscription: value.trim().into(),
                                                    });
                                                }
                                            });
                                        }
                                    }
                                });
                            }
                        };
                        if multiple { ui.collapsing("Старые ключи", show_members); } else { show_members(ui); }
                    }));
                    ui.add_space(6.0);
                }
            }
        });
        if dismiss_key { self.clear_account_key(); }
        if let Some(action) = action {
            self.load_registry(ui.ctx(), Operation::Infra { endpoint: origin.clone(), origin, action });
        }
    }

    pub(super) fn load_registry(&mut self, ctx: &Context, operation: Operation) {
        #[cfg(target_os = "android")]
        let Some(access) = self.mobile_login.session.clone() else {
            return;
        };
        #[cfg(target_os = "android")]
        let app = self.android_app.clone();
        let administrative = matches!(operation, Operation::Infra { .. });
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            let result = read_subscription(operation);
            #[cfg(target_os = "android")]
            let result = access.request(operation, &app);
            let _ = send.send(result);
            ctx.request_repaint();
        });
        if administrative {
            self.infra_update = Some(receive);
        } else {
            self.infra_update = None;
            self.registry = RegistryView::Loading(receive);
        }
    }
}

impl Demo {
    pub(super) fn registry_screen(&mut self, ui: &mut Ui) {
        #[cfg(windows)]
        if self.page == Page::Devices {
            self.pairing_form.qr.show(
                ui,
                self.palette,
                #[cfg(target_os = "android")]
                &self.android_app,
            );
            ui.add_space(8.0);
        }
        if self.flag("signedOut") {
            label(
                ui,
                "Войдите в Garlic, чтобы посмотреть подписку.",
                14.0,
                self.palette.muted,
                false,
            );
            return;
        }
        #[cfg(target_os = "android")]
        if self.mobile_login.session.is_none() {
            let paste = button(ui, self.palette, "Вставить ключ подписки", ButtonKind::Secondary).clicked()
                .then(|| self.clipboard_text().unwrap_or_default());
            match self
                .mobile_login
                .form(ui, self.palette, self.config.as_ref(), paste.as_deref())
            {
                Ok(true) => self.load_registry(ui.ctx(), Operation::Read),
                Ok(false) => (),
                Err(e) => {
                    ui.label(e);
                }
            }
            ui.add_space(12.0);
            self.pairing_form.qr.show(ui, self.palette, &self.android_app);
            if button(
                ui,
                self.palette,
                "Войти после привязки",
                ButtonKind::Secondary,
            )
            .clicked()
            {
                match self.mobile_login.enter_paired(self.config.as_ref()) {
                    Ok(()) => self.load_registry(ui.ctx(), Operation::Read),
                    Err(message) => {
                        ui.label(message);
                    }
                }
            }
            return;
        }
        let p = self.palette;
        if matches!(self.registry, RegistryView::Idle) {
            self.load_registry(ui.ctx(), Operation::Read);
        }
        self.poll_registry();
        #[cfg(target_os = "android")]
        let can_manage = self
            .mobile_login
            .session
            .as_ref()
            .is_some_and(|s| s.can_manage());
        #[cfg(windows)]
        let can_manage = true;
        match &self.registry {
            RegistryView::Ready(sub) => {
                if let Some(error) = sub.enrollment_error.as_deref() { label(ui, format!("Привязка этого устройства: {error}"), 14.0, p.text, false); }
                let count = sub.devices.len();
                let devices_page = self.page == Page::Devices;
                let usage = match sub.device_limit {
                    Some(limit) => format!("{count} из {limit} устройств"),
                    None => format!("Устройства: {count} · без лимита"),
                };
                Frame::new().fill(p.surface).corner_radius(14).inner_margin(16).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if devices_page {
                        label(ui, &usage, 17.0, p.text, true);
                        if let Some(limit) = sub.device_limit.filter(|n| *n > 0) {
                            let (track, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                            ui.painter().rect_filled(track, 2, p.line);
                            let fraction = (count as f32 / limit as f32).min(1.0);
                            if fraction > 0.0 {
                                let filled = Rect::from_min_size(track.min, vec2(track.width() * fraction, 4.0));
                                ui.painter().rect_filled(filled, 2, p.accent);
                            }
                        }
                    } else {
                        label(ui, "Профиль подписки", 13.0, p.muted, false);
                        label(ui, &sub.display_name, 22.0, p.text, true);
                        label(ui, &usage, 14.0, p.muted, false);
                    }
                });
                ui.add_space(12.0);
                if sub.source.as_deref() == Some("object_storage") {
                    label(ui, "Из зашифрованной копии подписки", 13.0, p.muted, false);
                }
                if let Some(nodes) = sub.maintenance_nodes.as_ref().filter(|nodes| self.page == Page::Subscription && !nodes.is_empty()) {
                    let names = nodes.join(", ").to_uppercase();
                    label(ui, format!("На обслуживании: {names}"), 14.0, p.text, false);
                }
                if self.page == Page::Devices {
                    if sub.devices.is_empty() {
                        label(ui, "Пока нет привязанных устройств", 15.0, p.muted, false);
                    }
                    for device in &sub.devices {
                        let current = sub.current_device_id.as_deref() == Some(device.id.as_str());
                        let suffix: String = device.id.chars().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
                        let hint = if current { "Это устройство".to_owned() } else if device.name == "Garlic Legacy" {
                            format!("Ожидает данных клиента · {suffix}")
                        } else { String::new() };
                        detail_row(ui, p, Some("devices"), &device.name, &hint, |ui| {
                            if can_manage && button(ui, p, "Отозвать", ButtonKind::Quiet).clicked()
                            {
                                self.confirm = Some(Confirm::RevokeDevice {
                                    id: device.id.clone(),
                                    description: format!(
                                        "Устройство «{}» (ID …{}) будет отвязано от подписки.",
                                        device.name, suffix
                                    ),
                                });
                            }
                        });
                        divider(ui, p);
                    }
                } else if link(
                    ui,
                    p,
                    "devices",
                    "Мои устройства",
                    "Список устройств подписки",
                )
                .clicked()
                {
                    self.navigate(Page::Devices);
                }
            }
            RegistryView::Failed(message) => {
                label(ui, *message, 14.0, p.muted, false);
                #[cfg(windows)]
                {
                    if self.pairing_form.origin.is_empty(){self.pairing_form.origin="https://s1.cs2u.ru:8443".into();}
                    input(ui,p,TextEdit::singleline(&mut self.pairing_form.origin).hint_text("Адрес сервера"));
                    input(ui,p,TextEdit::singleline(&mut self.pairing_form.key).password(true).hint_text("Ключ подписки"));
                    if !self.pairing_form.key.is_empty() && button(ui,p,"Войти по ключу",ButtonKind::Primary).clicked(){
                        let key=std::mem::take(&mut self.pairing_form.key);
                        self.load_registry(ui.ctx(),Operation::Login(self.pairing_form.origin.clone(),key));
                        return;
                    }
                }
                #[cfg(target_os = "android")]
                {
                    if *message == DEVICE_SIGN_IN_REQUIRED {
                        if button(ui, p, "Войти заново", ButtonKind::Primary).clicked() {
                            self.reenter_android_subscription();
                            return;
                        }
                    } else if ui.button("Ввести другой ключ").clicked() {
                        self.mobile_login.session = None;
                        self.registry = RegistryView::Idle;
                        return;
                    }
                }
            }
            _ => {
                ui.spinner();
                return;
            }
        }
        ui.add_space(12.0);
        if can_manage
            && self.page == Page::Devices
            && matches!(self.registry, RegistryView::Ready(_))
        {
            #[cfg(target_os = "android")]
            if let Ok(Some(code)) = self.vpn_activity(|env, activity| {
                let value = env.call_method(activity, "takePairingScan", "()Ljava/lang/String;", &[])?.l()?;
                if value.is_null() { return Ok(None); }
                let value = jni::objects::JString::from(value);
                Ok(Some(String::from(env.get_string(&value)?)))
            }) {
                self.pairing_form.code = code;
            }
            let bind_id = ui.id().with("pair-device-form");
            let mut open = ui.data(|data| data.get_temp::<bool>(bind_id).unwrap_or_default());
            if link(ui, p, "devices", "Привязать другое устройство", "QR-код или код привязки").clicked() {
                open = !open;
                ui.data_mut(|data| data.insert_temp(bind_id, open));
            }
            if open {
                framed(ui, p, true, 0.0, |ui| {
                    #[cfg(target_os = "android")]
                    if button(ui, p, "Сканировать QR-код", ButtonKind::Secondary).clicked()
                        && self.vpn_activity(|env, activity| {
                            env.call_method(activity, "scanPairingCode", "()V", &[])?.v()
                        }).is_err()
                    {
                        self.notice = Some("Не удалось открыть сканирование QR-кода.".into());
                    }
                    label(
                        ui,
                        "Введите код с экрана устройства.",
                        14.0,
                        p.muted,
                        false,
                    );
                    input(
                        ui,
                        p,
                        TextEdit::singleline(&mut self.pairing_form.code)
                            .password(true)
                            .hint_text("Код привязки")
                            .char_limit(256),
                    );
                    #[cfg(target_os = "android")]
                    if button(ui, p, "Вставить код", ButtonKind::Secondary).clicked() {
                        let code = self.clipboard_text().unwrap_or_default();
                        let code = code.trim();
                        if code.starts_with("garlic:pair:v1:") && code.len() <= 256 {
                            self.pairing_form.code = code.into();
                        } else {
                            self.notice = Some("В буфере обмена нет кода привязки Garlic.".into());
                        }
                    }
                    let ready = self.pairing_form.code.trim().starts_with("garlic:pair:v1:");
                    if ui
                        .add_enabled_ui(ready, |ui| button(ui, p, "Привязать", ButtonKind::Primary))
                        .inner
                        .clicked()
                    {
                        let form = std::mem::take(&mut self.pairing_form);
                        self.load_registry(
                            ui.ctx(),
                            Operation::Approve {
                                name: "Garlic".into(),
                                code: form.code.trim().to_owned(),
                            },
                        );
                    }
                });
            }
        }
        if button(ui, p, "Обновить", ButtonKind::Secondary).clicked() {
            self.load_registry(ui.ctx(), Operation::Read);
        }
    }
}
