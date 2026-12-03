use super::screens::{detail_row, link};
use super::*;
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
    #[serde(skip)]
    pub(super) enrollment_error: Option<&'static str>,
    display_name: String,
    device_limit: Option<u64>,
    devices: Vec<Device>,
    #[serde(default)]
    source: Option<String>,
}
#[derive(Deserialize)]
struct Device {
    id: String,
    name: String,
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
    Approve { name: String, code: String },
}

#[derive(Default)]
pub(super) struct PairingForm {
    #[cfg(windows)] origin:String,
    #[cfg(windows)] key:String,
    pub(super) qr: super::pairing_qr::PairingQr,
    name: String,
    code: String,
}

#[cfg(windows)]
fn read_subscription(operation: Operation) -> Result<Subscription, &'static str> {
    let read_only = matches!(operation, Operation::Read);
    let path = std::env::current_exe()
        .map_err(|_| "Не удалось определить путь к Garlic.")?
        .with_file_name("garlic-internal-network.exe");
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
        query.arg("view");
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
    pub(super) fn load_registry(&mut self, ctx: &Context, operation: Operation) {
        #[cfg(target_os = "android")]
        let Some(access) = self.mobile_login.session.clone() else {
            return;
        };
        #[cfg(target_os = "android")]
        let app = self.android_app.clone();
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
        self.registry = RegistryView::Loading(receive);
    }
}

impl Demo {
    pub(super) fn registry_screen(&mut self, ui: &mut Ui) {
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
            match self
                .mobile_login
                .form(ui, self.palette, self.config.as_ref())
            {
                Ok(true) => self.load_registry(ui.ctx(), Operation::Read),
                Ok(false) => (),
                Err(e) => {
                    ui.label(e);
                }
            }
            if self.page != Page::Devices {
                ui.add_space(12.0);
                self.pairing_form
                    .qr
                    .show(ui, self.palette, &self.android_app);
            }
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
        if let RegistryView::Loading(receive) = &self.registry {
            match receive.try_recv() {
                Ok(Ok(data)) => self.registry = RegistryView::Ready(data),
                Ok(Err(message)) => self.registry = RegistryView::Failed(message),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.registry = RegistryView::Failed("Не удалось прочитать подписку.")
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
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
                if let Some(error) = sub.enrollment_error { label(ui, format!("Привязка этого устройства: {error}"), 14.0, p.text, false); }
                let count = sub.devices.len();
                let panel = Color32::from_gray(34);
                let ink = Color32::from_gray(247);
                let secondary = Color32::from_gray(200);
                Frame::new()
                    .fill(panel)
                    .corner_radius(20)
                    .inner_margin(20)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        label(ui, &sub.display_name, 16.0, secondary, true);
                        ui.horizontal_wrapped(|ui| {
                            label(ui, count.to_string(), 40.0, ink, true);
                            let suffix = sub
                                .device_limit
                                .map_or_else(|| "· без лимита".to_owned(), |n| format!("из {n}"));
                            label(ui, suffix, 18.0, secondary, false);
                        });
                        if let Some(limit) = sub.device_limit.filter(|n| *n > 0) {
                            let (track, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 6.0),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(track, 3, Color32::from_gray(70));
                            let used = (count as f32 / limit as f32).min(1.0);
                            if used > 0.0 {
                                let filled = Rect::from_min_size(
                                    track.min,
                                    vec2(track.width() * used, track.height()),
                                );
                                ui.painter().rect_filled(filled, 3, ink);
                            }
                        }
                        label(ui, "Привязано устройств", 14.0, secondary, false);
                    });
                ui.add_space(12.0);
                if sub.source.as_deref() == Some("object_storage") {
                    label(ui, "Из зашифрованной копии подписки", 13.0, p.muted, false);
                }
                if self.page == Page::Devices {
                    if sub.devices.is_empty() {
                        label(ui, "Пока нет привязанных устройств", 15.0, p.muted, false);
                    }
                    for device in &sub.devices {
                        detail_row(ui, p, Some("devices"), &device.name, "", |ui| {
                            if can_manage && button(ui, p, "Отозвать", ButtonKind::Quiet).clicked()
                            {
                                self.confirm = Some(Confirm::RevokeDevice {
                                    id: device.id.clone(),
                                    description: format!(
                                        "«{}» будет удалено из списка активных устройств подписки.",
                                        device.name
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
                if ui.button("Ввести другой ключ").clicked() {
                    self.mobile_login.session = None;
                    self.registry = RegistryView::Idle;
                    return;
                }
            }
            _ => {
                ui.spinner();
                return;
            }
        }
        ui.add_space(12.0);
        #[cfg(target_os = "android")]
        if !can_manage
            && matches!(self.registry, RegistryView::Ready(_))
            && button(ui, p, "Войти по ключу подписки", ButtonKind::Secondary).clicked()
        {
            self.mobile_login.session = None;
            self.registry = RegistryView::Idle;
            return;
        }
        if can_manage
            && self.page == Page::Devices
            && matches!(self.registry, RegistryView::Ready(_))
        {
            ui.collapsing(
                "Привязать другое устройство",
                |ui| {
                    label(
                        ui,
                        "Введите имя устройства и код с его экрана.",
                        14.0,
                        p.muted,
                        false,
                    );
                    input(
                        ui,
                        p,
                        TextEdit::singleline(&mut self.pairing_form.name)
                            .hint_text("Имя устройства")
                            .char_limit(128),
                    );
                    input(
                        ui,
                        p,
                        TextEdit::singleline(&mut self.pairing_form.code)
                            .password(true)
                            .hint_text("Код привязки")
                            .char_limit(256),
                    );
                    let ready = !self.pairing_form.name.trim().is_empty()
                        && self.pairing_form.code.trim().starts_with("garlic:pair:v1:");
                    if ui
                        .add_enabled_ui(ready, |ui| button(ui, p, "Привязать", ButtonKind::Primary))
                        .inner
                        .clicked()
                    {
                        let form = std::mem::take(&mut self.pairing_form);
                        self.load_registry(
                            ui.ctx(),
                            Operation::Approve {
                                name: form.name,
                                code: form.code.trim().to_owned(),
                            },
                        );
                    }
                },
            );
        }
        if button(ui, p, "Обновить", ButtonKind::Secondary).clicked() {
            self.load_registry(ui.ctx(), Operation::Read);
        }
    }
}
