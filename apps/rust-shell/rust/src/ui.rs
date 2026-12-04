use crate::manager::{Fields, Session};
use eframe::egui::*;
use serde_json::Value;
use std::path::PathBuf;

#[cfg(target_os = "android")]
mod android_cloud;
#[cfg(target_os = "android")]
pub(crate) mod android_identity;
#[cfg(target_os = "android")]
mod android_registry;
#[cfg(target_os = "android")]
mod android_reserve_ui;
#[cfg(target_os = "android")]
mod android_ui;
#[cfg(any(windows, target_os = "android"))]
mod pairing_qr;
#[cfg(any(windows, target_os = "android"))]
mod registry;
#[cfg(any(target_os = "android", test))]
mod startup_action;
mod screens;
#[cfg(any(windows, target_os = "android"))]
mod connection_journal;
#[cfg(any(windows, target_os = "android"))]
const DEVICE_SIGN_IN_REQUIRED: &str = "Устройство не авторизовано. Войдите в подписку заново.";
#[cfg(windows)]
mod tray;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Vpn,
    Routes,
    Subscription,
    Devices,
    External,
    Rooms,
    Apps,
    Engines,
    Logs,
    Settings,
    #[cfg(any(windows, target_os = "android"))]
    Users,
    Profile,
    Appearance,
    Updates,
    Split,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Vpn => "VPN",
            Self::Routes => "Маршруты",
            Self::Subscription => "Подписка",
            Self::Devices => "Мои устройства",
            Self::External => "External Connection",
            Self::Rooms => "Виртуальные комнаты",
            Self::Apps => "Подключаемые приложения",
            Self::Engines => "Ядра подключения",
            Self::Logs => "Журнал",
            Self::Settings => "Настройки",
            #[cfg(any(windows, target_os = "android"))]
            Self::Users => "Управление пользователями",
            Self::Profile => "Профиль",
            Self::Appearance => "Оформление",
            Self::Updates => "Обновления",
            Self::Split => "Раздельное туннелирование",
        }
    }

    fn menu(self) -> &'static str {
        if self == Self::Apps {
            "Приложения Garlic"
        } else {
            self.title()
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Vpn => "power",
            Self::Routes => "route",
            Self::Subscription => "card",
            Self::Devices => "devices",
            Self::External => "globe",
            Self::Rooms => "room",
            Self::Apps => "apps",
            Self::Engines => "bolt",
            Self::Logs => "file",
            Self::Settings => "gear",
            #[cfg(any(windows, target_os = "android"))]
            Self::Users => "profile",
            Self::Profile => "profile",
            Self::Appearance => "sun",
            Self::Updates => "update",
            Self::Split => "route",
        }
    }
}

const NAV: [Page; 8] = [
    Page::Vpn,
    Page::Routes,
    Page::Subscription,
    Page::Devices,
    Page::External,
    Page::Rooms,
    Page::Apps,
    Page::Engines,
];

#[derive(Clone, Copy)]
struct Palette {
    page: Color32,
    rail: Color32,
    surface: Color32,
    hover: Color32,
    selected: Color32,
    text: Color32,
    muted: Color32,
    line: Color32,
    accent: Color32,
    on_accent: Color32,
}

impl Palette {
    fn new(dark: bool) -> Self {
        let gray = |light, night| Color32::from_gray(if dark { night } else { light });
        Self {
            page: gray(255, 23),
            rail: gray(247, 28),
            surface: gray(246, 35),
            hover: gray(240, 46),
            selected: gray(234, 52),
            text: gray(30, 240),
            muted: gray(96, 178),
            line: gray(228, 55),
            accent: gray(29, 238),
            on_accent: gray(255, 27),
        }
    }

    fn frame(self, tinted: bool) -> Frame {
        Frame::new()
            .fill(if tinted { self.surface } else { self.page })
            .stroke(Stroke::new(1.0_f32, self.line))
            .corner_radius(13)
            .inner_margin(16)
    }
}

enum Confirm {
    AddDevice,
    RemoveDevice(String),
    #[cfg(any(windows, target_os = "android"))]
    RevokeDevice {
        id: String,
        description: String,
    },
    SignOut,
    ClearLog,
    AccountEnabled { origin: String, username: String, enabled: bool },
    AccountRemove { origin: String, username: String },
}

#[cfg(windows)]
#[path = "ui/windows_connection.rs"]
mod windows_connection;
#[cfg(windows)]
mod windows_updates;
#[cfg(windows)]
mod windows_migration;

struct Demo {
    #[cfg(windows)]
    connection: windows_connection::Connection,
    #[cfg(windows)]
    updater: windows_updates::Updater,
    #[cfg(windows)]
    migration: windows_migration::Migration,
    #[cfg(any(windows, target_os = "android"))]
    registry: registry::RegistryView,
    #[cfg(any(windows, target_os = "android"))]
    infra_update: Option<std::sync::mpsc::Receiver<Result<registry::Subscription, &'static str>>>,
    pairing_form: registry::PairingForm,
    session: Session,
    state: Value,
    config: Option<PathBuf>,
    export: Option<PathBuf>,
    android: bool,
    palette: Palette,
    page: Page,
    #[cfg(target_os = "android")]
    history: Vec<Page>,
    menu: bool,
    #[cfg(any(windows, target_os = "android"))]
    route_protocol: String,
    #[cfg(target_os="android")]
    system_bars_dark: Option<bool>,
    route: String,
    manual: bool,
    logo: Option<TextureHandle>,
    notice: Option<String>,
    confirm: Option<Confirm>,
    #[cfg(target_os = "android")]
    mobile_login: android_registry::Login,
    #[cfg(target_os = "android")]
    reserve_ui: android_reserve_ui::ReserveUi,
    app_name: String,
    app_permission: String,
    rule_path: String,
    rule_policy: String,
    room_name: String,
    room_visibility: String,
    room_code: String,
    verify: Option<Verification>,
    #[cfg(windows)]
    tray: Option<tray::Tray>,
    #[cfg(windows)]
    leaving: bool,
    #[cfg(target_os = "android")]
    android_app: winit::platform::android::activity::AndroidApp,
}

pub fn run(
    session: Session,
    mut options: eframe::NativeOptions,
    config: Option<PathBuf>,
    export: Option<PathBuf>,
    verification: Option<PathBuf>,
    android: bool,
) -> eframe::Result {
    #[cfg(target_os = "android")]
    let android_app = options.android_app.clone().expect("Android activity");
    #[cfg(windows)]
    if let Some(icon) = logo_image() {
        options.viewport = options.viewport.with_icon(IconData { rgba: icon.as_raw().to_vec(), width: icon.width() as u32, height: icon.height() as u32 });
    }
    eframe::run_native(
        if cfg!(windows) { "Garlic Beta" } else { "Garlic" },
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            if let Some(folder) = config.as_deref() {
                crate::windows_instance::register(cc, folder)?;
            }
            let ctx = &cc.egui_ctx;
            let mut fonts = FontDefinitions::default();
            let system_font = if android {
                "/system/fonts/Roboto-Regular.ttf".into()
            } else {
                std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())
                    + "/Fonts/segoeui.ttf"
            };
            if let Ok(data) = std::fs::read(system_font) {
                fonts
                    .font_data
                    .insert("system".into(), FontData::from_owned(data).into());
                fonts
                    .families
                    .get_mut(&FontFamily::Proportional)
                    .unwrap()
                    .insert(0, "system".into());
            }
            {
                let heading = if android { "/system/fonts/Roboto-Bold.ttf".to_owned() } else {
                let heading = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into())
                    + "/Fonts/seguisb.ttf"; heading };
                if let Ok(data) = std::fs::read(heading) {
                    fonts
                        .font_data
                        .insert("heading".into(), FontData::from_owned(data).into());
                    fonts.families.insert(
                        FontFamily::Name("heading".into()),
                        vec!["heading".into(), "system".into()],
                    );
                }
            }
            if !fonts
                .families
                .contains_key(&FontFamily::Name("heading".into()))
            {
                let heading = fonts.families[&FontFamily::Proportional].clone();
                fonts
                    .families
                    .insert(FontFamily::Name("heading".into()), heading);
            }
            ctx.set_fonts(fonts);
            let logo_image = logo_image();
            if let Some(image) = &logo_image {
                ctx.send_viewport_cmd(ViewportCommand::Icon(Some(std::sync::Arc::new(IconData {
                    rgba: image.as_raw().to_vec(),
                    width: image.width() as u32,
                    height: image.height() as u32,
                }))));
            }
            let logo = logo_image
                .as_ref()
                .map(|image| ctx.load_texture("Garlic", image.clone(), TextureOptions::LINEAR));
            let mut demo = Demo {
                #[cfg(windows)]
                connection: Default::default(),
                #[cfg(windows)]
                updater: Default::default(),
                #[cfg(windows)]
                migration: if verification.is_none() {
                    windows_migration::Migration::start(ctx, config.as_deref())
                } else {
                    Default::default()
                },
                #[cfg(any(windows, target_os = "android"))]
                registry: Default::default(),
                #[cfg(any(windows, target_os = "android"))]
                pairing_form: Default::default(),
                infra_update: None,
                state: session
                    .request("/api/state", None)
                    .map_err(std::io::Error::other)?,
                session,
                config,
                export,
                android,
                palette: Palette::new(false),
                page: Page::Vpn,
                #[cfg(target_os = "android")]
                history: Vec::new(),
                menu: false,
                #[cfg(any(windows, target_os = "android"))]
                route_protocol: "garlic".into(),
                #[cfg(target_os="android")]
                system_bars_dark: None,
                route: "garlic".into(),
                manual: false,
                logo,
                notice: None,
                confirm: None,
                #[cfg(target_os = "android")]
                mobile_login: Default::default(),
                #[cfg(target_os = "android")]
                reserve_ui: Default::default(),
                app_name: String::new(),
                app_permission: "lan".into(),
                rule_path: String::new(),
                rule_policy: "vpn".into(),
                room_name: String::new(),
                room_visibility: "private".into(),
                room_code: String::new(),
                verify: verification.map(Verification::new),
                #[cfg(windows)]
                tray: if verification_enabled() {
                    None
                } else {
                    logo_image.and_then(|image| tray::Tray::new(image, cc).ok())
                },
                #[cfg(windows)]
                leaving: false,
                #[cfg(target_os = "android")]
                android_app,
            };
            #[cfg(windows)]
            {
                let saved = demo.config.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("update-channel")).ok());
                demo.command("channel", if saved.as_deref() == Some("stable") { "stable" } else { "preview" }, &[]);
            }
            #[cfg(windows)]
            if std::env::args_os().any(|arg|arg=="--local-proxy"){demo.command("scope","proxy",&[]);}
            #[cfg(any(windows, target_os = "android"))]
            if let Some(country) = demo.config.as_ref().and_then(|d| std::fs::read_to_string(d.join("route-country")).ok()) {
                if matches!(country.as_str(), "de" | "nl" | "ru") { demo.route = country; demo.manual = true; }
            }
            #[cfg(any(windows, target_os="android"))]
            if let Some(id) = demo.config.as_ref().and_then(|d| std::fs::read_to_string(d.join("route-protocol")).ok()) {
                if matches!(id.as_str(), "garlic" | "trust" | "dev") { demo.route_protocol = id; }
            }
            if demo.verify.is_none() {
                if let Some(theme) = demo
                    .config
                    .as_ref()
                    .and_then(|p| std::fs::read_to_string(p.join("theme")).ok())
                {
                    if ["auto", "light", "dark"].contains(&theme.as_str()) {
                        demo.command("theme", &theme, &[]);
                    }
                }
            }
            #[cfg(windows)]
            if std::env::args_os().any(|arg|arg=="--connect-system" || arg=="--connect-proxy"){
                let proxy=std::env::args_os().any(|arg|arg=="--connect-proxy");
                demo.command("scope", if proxy { "proxy" } else { "vpn" }, &[]);
                let takeover = std::env::args_os().any(|arg| arg == "--takeover");
                if let Err(e)=demo.connection.toggle(proxy, &demo.route_protocol, if demo.manual { &demo.route } else { "auto" }, &demo.state["rules"], takeover){demo.notice=Some(e.to_string());}
            }
            #[cfg(windows)]
            if demo.verify.is_none() && !demo.flag("signedOut") {
                demo.load_registry(ctx, registry::Operation::Read);
            }
            Ok(Box::new(demo))
        }),
    )
}

#[cfg(windows)]
fn verification_enabled() -> bool {
    std::env::args_os().any(|arg| arg == "--verify-ui")
}

fn logo_image() -> Option<ColorImage> {
    let data = include_bytes!("../assets/garlic-mark.png");
    let mut png = png::Decoder::new(std::io::Cursor::new(data));
    png.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = png.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let size = [info.width as usize, info.height as usize];
    let pixels = &buffer[..info.buffer_size()];
    match info.color_type {
        png::ColorType::Rgba => Some(ColorImage::from_rgba_unmultiplied(size, pixels)),
        png::ColorType::Rgb => Some(ColorImage::from_rgb(size, pixels)),
        _ => None,
    }
}

impl Demo {
    #[cfg(any(windows, target_os="android"))]
    pub(super) fn select_route_country(&mut self, id: &str) {
        let Some(dir) = self.config.as_ref() else { return };
        if std::fs::create_dir_all(dir).and_then(|_| std::fs::write(dir.join("route-country"), id)).is_err() {
            self.notice = Some("Не удалось сохранить маршрут.".into());
            return;
        }
        self.manual = id != "auto";
        self.route = id.into();
    }

    fn command(&mut self, action: &str, value: &str, extra: &[(&str, &str)]) -> bool {
        #[cfg(target_os = "android")]
        if action=="connect" {return self.toggle_mobile(value == "takeover")}
        #[cfg(windows)]
        if action == "connect" {
            if !self.connection.running() {
                if let Ok(state) = self.session.request("/api/state", None) { self.state = state; }
            }
            let proxy_only = self.text("scope") != "vpn";
            let takeover = value == "takeover";
            let needs_adapter = !proxy_only || windows_connection::has_application_routes(proxy_only, &self.state["rules"]);
            if needs_adapter && !self.connection.running() {
                match windows_connection::elevate_for_adapter(proxy_only, takeover) {
                    Ok(true)=>{self.leaving=true;return true},
                    Ok(false)=>{},
                    Err(e)=>{self.notice=Some(e.to_string());return false},
                }
            }
            if let Err(error) = self.connection.toggle(proxy_only, &self.route_protocol, if self.manual { &self.route } else { "auto" }, &self.state["rules"], takeover) {self.notice=Some(error.to_string()); return false}
            return true
        }
        let mut fields = Fields::from([
            ("action".into(), action.into()),
            ("value".into(), value.into()),
        ]);
        fields.extend(
            extra
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string())),
        );
        match self.session.request("/api/command", Some(&fields)) {
            Ok(state) => {
                #[cfg(target_os = "android")]
                if matches!(action, "sign-out" | "profile") {
                    self.mobile_login.reset_after_profile_change();
                    self.reserve_ui.cancel();
                    self.registry = Default::default();
                    self.pairing_form = Default::default();
                    self.infra_update = None;
                }
                self.state = state;
                true
            }
            Err(error) => {
                self.notice = Some(error);
                false
            }
        }
    }

    fn navigate(&mut self, page: Page) {
        #[cfg(target_os = "android")]
        if self.page != page {
            self.history.retain(|previous| *previous != self.page);
            self.history.push(self.page);
        }
        self.show_destination(page);
    }

    fn show_destination(&mut self, page: Page) {
        #[cfg(windows)]
        if matches!(page, Page::Apps | Page::Split) {
            if let Ok(state) = self.session.request("/api/state", None) { self.state = state; }
        }
        #[cfg(any(windows, target_os = "android"))]
        {
            if self.page == Page::Users && page != Page::Users {
                self.clear_account_key();
            }
            self.pairing_form = Default::default();
        }
        self.page = page;
        self.menu = false;
        self.notice = None;
    }

    fn text(&self, key: &str) -> &str {
        self.state[key].as_str().unwrap_or("")
    }
    fn flag(&self, key: &str) -> bool {
        #[cfg(target_os = "android")]
        if key=="connected" {return self.mobile_status()==3}
        #[cfg(windows)]
        if key=="connected" {return self.connection.host.is_some()}
        self.state[key] == true
    }
    fn profile(&self) -> &str {
        if self.flag("signedOut") {
            return "Вход";
        }
        #[cfg(any(windows, target_os = "android"))]
        if let registry::RegistryView::Ready(subscription) = &self.registry {
            return subscription.display_name.split_whitespace().next().unwrap_or("Аккаунт");
        }
        "Аккаунт"
    }

    fn apply_palette(&mut self, ctx: &Context) {
        let mode = match self.text("theme") {
            "light" => ThemePreference::Light,
            "dark" => ThemePreference::Dark,
            _ => {
                #[cfg(target_os = "android")]
                {
                    self.android_theme()
                }
                #[cfg(not(target_os = "android"))]
                {
                    ThemePreference::System
                }
            }
        };
        ctx.set_theme(mode);
        let dark = ctx.theme() == Theme::Dark;
        #[cfg(target_os="android")]
        if self.system_bars_dark != Some(dark) && self.vpn_activity(|env, activity| {
            env.call_method(activity, "setDarkThemeBars", "(Z)V", &[jni::objects::JValue::Bool(dark as u8)])?.v()
        }).is_ok() { self.system_bars_dark = Some(dark); }
        let p = Palette::new(dark);
        self.palette = p;
        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = vec2(8.0, 9.0);
        style.spacing.button_padding = vec2(12.0, 8.0);
        style.spacing.interact_size.y = 40.0;
        style.animation_time = 0.14;
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(14.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(14.0));
        style.visuals.override_text_color = Some(p.text);
        style.visuals.extreme_bg_color = p.page;
        style.visuals.panel_fill = p.page;
        style.visuals.window_fill = p.page;
        style.visuals.window_stroke = Stroke::new(1.0_f32, p.line);
        style.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
        style.visuals.selection.bg_fill = p.selected;
        for (widgets, fill) in [
            (&mut style.visuals.widgets.inactive, p.surface),
            (&mut style.visuals.widgets.hovered, p.hover),
            (&mut style.visuals.widgets.active, p.selected),
            (&mut style.visuals.widgets.open, p.selected),
        ] {
            widgets.corner_radius = CornerRadius::same(11);
            widgets.bg_fill = fill;
            widgets.weak_bg_fill = fill;
            widgets.bg_stroke = Stroke::new(1.0_f32, p.line);
            widgets.fg_stroke = Stroke::new(1.0_f32, p.text);
            widgets.expansion = 0.0;
        }
        ctx.set_style(style);
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let p = self.palette;
        ui.spacing_mut().item_spacing.y = 4.0;
        let width = ui.available_width();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if let Some(logo) = &self.logo {
                ui.add(Image::new((logo.id(), vec2(32.0, 32.0))).tint(p.text));
            }
            label(ui, "Garlic Beta", 22.0, p.text, true);
        });
        ui.add_space(18.0);
        for page in NAV {
            if nav_item(ui, p, page.glyph(), page.menu(), self.page == page, width).clicked() {
                self.navigate(page);
            }
        }
        let bottom_space = ui.clip_rect().bottom() - ui.cursor().top() - 148.0;
        ui.add_space(bottom_space.max(12.0));
        for page in [Page::Logs, Page::Settings] {
            let active = self.page == page
                || (page == Page::Settings
                    && matches!(self.page, Page::Appearance | Page::Updates | Page::Split));
            if nav_item(ui, p, page.glyph(), page.menu(), active, width).clicked() {
                self.navigate(page);
            }
        }
        divider(ui, p);
        if profile_item(ui, p, self.profile(), self.page == Page::Profile).clicked() {
            self.navigate(Page::Profile);
        }
    }

    fn body(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.palette;
        if compact && self.menu {
            for page in NAV
                .into_iter()
                .chain([Page::Logs, Page::Settings, Page::Profile])
            {
                if self.android && !matches!(page,Page::Vpn|Page::Subscription|Page::Devices|Page::Settings|Page::Logs|Page::Routes|Page::Profile) {continue;}
                if nav_item(
                    ui,
                    p,
                    page.glyph(),
                    page.menu(),
                    self.page == page,
                    ui.available_width(),
                )
                .clicked()
                {
                    self.navigate(page);
                }
            }
            return;
        }
        if let Some(notice) = self.notice.clone() {
            p.frame(true).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 42.0).max(1.0);
                    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| { label(ui, notice, 13.0, p.text, false); });
                    if ui.button("×").on_hover_text("Закрыть").clicked() { self.notice = None; }
                });
            });
            ui.add_space(8.0);
        }
        #[cfg(target_os = "android")]
        self.android_update_banner(ui);
        self.show_page(ui, compact);
    }

    fn dialog(&mut self, ctx: &Context) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let (heading, description, primary) = match confirm {
            Confirm::AddDevice => (
                "Подключить устройство",
                "В демо будет занят один свободный слот.",
                "Подключить",
            ),
            #[cfg(any(windows, target_os = "android"))]
            Confirm::RevokeDevice {
                ref description, ..
            } => ("Отозвать устройство?", description.as_str(), "Отозвать"),
            Confirm::RemoveDevice(_) => (
                "Удалить устройство?",
                "В подписке освободится один слот.",
                "Удалить",
            ),
            Confirm::SignOut => (
                "Выйти из профиля?",
                "Активное подключение этого профиля завершится.",
                "Выйти",
            ),
            Confirm::AccountEnabled { enabled, .. } => if enabled {
                ("Включить аккаунт?", "Ранее отозванные ключи потребуется выпустить заново.", "Включить")
            } else {
                ("Отключить аккаунт?", "Действующие ключи и подключения этого аккаунта будут отозваны.", "Отключить")
            },
            Confirm::AccountRemove { ref username, .. } => (
                "Удалить пользователя?",
                username.as_str(),
                "Удалить",
            ),
            Confirm::ClearLog => (
                "Очистить журнал?",
                "Записи этого сеанса будут удалены.",
                "Очистить",
            ),
        };
        let p = self.palette;
        let modal = Modal::new(Id::new("confirmation"))
            .frame(p.frame(false))
            .show(ctx, |ui| {
                ui.set_max_width(320.0);
                label(ui, heading, 20.0, p.text, true);
                label(ui, description, 14.0, p.muted, false);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let apply = button(ui, p, primary, ButtonKind::Primary).clicked();
                    let cancel = button(ui, p, "Отмена", ButtonKind::Quiet).clicked();
                    (apply, cancel)
                })
                .inner
            });
        if modal.inner.0 {
            match confirm {
                Confirm::AddDevice => {
                    self.command("add-device", "", &[]);
                }
                #[cfg(any(windows, target_os = "android"))]
                Confirm::RevokeDevice { id, .. } => {
                    self.load_registry(ctx, registry::Operation::Revoke(id))
                }
                Confirm::RemoveDevice(id) => {
                    self.command("remove-device", &id, &[]);
                }
                Confirm::SignOut => {
                    self.command("sign-out", "", &[]);
                }
                Confirm::AccountEnabled { origin, username, enabled } => {
                    self.load_registry(ctx, registry::Operation::Infra {
                        endpoint: origin.clone(), origin,
                        action: garlic_client_logic::management::InfraOperation::AccountEnabled { username, enabled },
                    });
                }
                Confirm::AccountRemove { origin, username } => {
                    self.load_registry(ctx, registry::Operation::Infra {
                        endpoint: origin.clone(), origin,
                        action: garlic_client_logic::management::InfraOperation::AccountRemove { username },
                    });
                }
                Confirm::ClearLog => {
                    #[cfg(target_os = "android")]
                    self.clear_vpn_log();
                    #[cfg(windows)]
                    if let Some(directory) = self.config.as_deref() {
                        if let Err(error) = connection_journal::clear(ctx, directory) {
                            self.notice = Some(format!("Не удалось очистить журнал. {error}"));
                        }
                    }
                    #[cfg(not(any(windows, target_os = "android")))]
                    self.command("clear-log", "", &[]);
                }
            }
        } else if !modal.inner.1 && !modal.should_close() {
            self.confirm = Some(confirm);
        }
    }
}

impl eframe::App for Demo {
    fn clear_color(&self, _: &Visuals) -> [f32; 4] {
        Rgba::from(self.palette.page).to_array()
    }

    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        #[cfg(target_os = "android")]
        {
            let back = self.vpn_activity(|env, activity| {
                env.call_method(activity, "takeBackRequests", "()I", &[])?.i()
            }).unwrap_or(0);
            let native_back = ctx.input(|input| input.key_released(Key::BrowserBack));
            for _ in 0..back.max(i32::from(native_back)) {
                if self.confirm.take().is_some() { continue; }
                if self.notice.take().is_some() { continue; }
                if let Some(page) = self.history.pop() { self.show_destination(page); }
                else if self.page != Page::Vpn { self.show_destination(Page::Vpn); }
                else {
                    let _ = self.vpn_activity(|env, activity| env.call_method(activity, "backgroundClient", "()V", &[])?.v());
                    break;
                }
            }
            self.tick_android_resume(ctx);
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
        }
        #[cfg(windows)]
        if self.leaving {ctx.send_viewport_cmd(ViewportCommand::Close);}
        #[cfg(windows)]
        if self.connection.running() {
            if let Some(error)=self.connection.poll(){self.notice=Some(error)}
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        if let Some(mut verification) = self.verify.take() {
            verification.tick(self, ctx);
            self.verify = Some(verification);
        }
        #[cfg(windows)]
        self.tray_events(ctx);
        self.apply_palette(ctx);
        let p = self.palette;
        let compact = self.android || ctx.content_rect().width() < 680.0;
        if !compact {
            let rail_width = if ctx.content_rect().width() < 1000.0 {
                188.0
            } else {
                216.0
            };
            SidePanel::left("navigation")
                .resizable(false)
                .show_separator_line(false)
                .exact_width(rail_width)
                .frame(
                    Frame::new()
                        .fill(p.rail)
                        .inner_margin(Margin::symmetric(13, 17)),
                )
                .show(ctx, |ui| {
                    let rect = ui.max_rect().expand2(vec2(13.0, 17.0));
                    ui.painter().vline(
                        rect.right() - 0.5,
                        rect.y_range(),
                        Stroke::new(1.0_f32, p.line),
                    );
                    ScrollArea::vertical()
                        .id_salt("sidebar-scroll")
                        .show(ui, |ui| self.sidebar(ui));
                });
        }
        #[cfg(target_os="android")]
        {
            let bars=self.vpn_activity(|env,a|env.call_method(a,"overlappedBars","()J",&[])?.j()).unwrap_or(0) as u64;
            let unit=ctx.pixels_per_point();
            let top=(bars>>32) as f32/unit;
            let bottom=(bars as u32) as f32/unit;
            if top>0.0 { TopBottomPanel::top("status_bar").show_separator_line(false).exact_height(top).frame(Frame::new().fill(p.page)).show(ctx,|_|{}); }
            if bottom>0.0 { TopBottomPanel::bottom("navigation_bar").show_separator_line(false).exact_height(bottom).frame(Frame::new().fill(p.rail)).show(ctx,|_|{}); }
        }
        TopBottomPanel::top("toolbar")
            .exact_height(55.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(p.page)
                    .inner_margin(Margin::symmetric(if compact { 16 } else { 24 }, 0)),
            )
            .show(ctx, |ui| {
                let rect = ui
                    .max_rect()
                    .expand2(vec2(if compact { 16.0 } else { 24.0 }, 0.0));
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() - 0.5,
                    Stroke::new(1.0_f32, p.line),
                );
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 54.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        if compact && !self.android && glyph_button(ui, p, "menu", "Разделы").clicked() {
                            self.menu = !self.menu;
                        }
                        if !compact {
                            label(ui, "Garlic", 13.0, p.muted, false);
                            icon(ui, "chevron", 11.0, p.muted);
                        }
                        if compact {
                            if let Some(logo) = &self.logo {
                                ui.add(Image::new((logo.id(), vec2(32.0, 32.0))).tint(p.text));
                            }
                            label(ui, "Garlic", 21.0, p.text, true);
                        } else {
                            label(ui, self.page.title(), 13.0, p.text, true);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if compact {
                                if glyph_button(ui, p, "profile", "Профиль").clicked() {
                                    self.navigate(Page::Profile);
                                }
                            } else if glyph_button(ui, p, "sun", "Оформление").clicked() {
                                self.navigate(Page::Appearance);
                            }

                        });
                    },
                );
            });
        if compact {
            TopBottomPanel::bottom("tabs")
                .exact_height(60.0)
                .show_separator_line(false)
                .frame(
                    Frame::new()
                        .fill(p.rail)
                        .inner_margin(Margin::symmetric(8, 0)),
                )
                .show(ctx, |ui| {
                    let rect = ui.max_rect().expand2(vec2(8.0, 0.0));
                    ui.painter().hline(
                        rect.x_range(),
                        rect.top() + 0.5,
                        Stroke::new(1.0_f32, p.line),
                    );
                    let tabs = [Page::Vpn, Page::Routes, Page::Subscription, Page::Profile];
                    ui.columns(tabs.len(), |columns| {
                        for (ui, page) in columns.iter_mut().zip(tabs) {
                            let title = if page == Page::Profile {
                                "Профиль"
                            } else {
                                page.title()
                            };
                            if tab_item(ui, p, page.glyph(), title, self.page == page).clicked() {
                                self.navigate(page);
                            }
                        }
                    });
                });
        }
        CentralPanel::default()
            .frame(Frame::new().fill(if p.page == Color32::WHITE {
                Color32::from_rgb(248, 248, 246)
            } else {
                p.page
            }))
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .id_salt(self.page.title())
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::new()
                            .inner_margin(Margin::symmetric(if compact { 18 } else { 24 }, 24))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width().min(1060.0));
                                self.body(ui, compact);
                            });
                    });
            });
        self.dialog(ctx);
        #[cfg(windows)]
        if self.verify.is_none() && !self.leaving {
            let previews = self.text("channel") == "preview";
            self.updater.tick(ctx, previews, self.config.as_deref(), self.connection.proxy_only && self.connection.host.is_some());
            if let Some(error) = self.migration.prompt(ctx, p) {
                self.notice = Some(error);
            }
            if !self.migration.showing()
                && let Some(path) = self.updater.prompt(ctx, p, self.connection.running())
            {
                let resume = self.connection.running().then_some(self.connection.proxy_only);
                if self.connection.running() { let _ = self.connection.toggle(false, "", "", &Value::Null, false); }
                self.updater.restart = Some((path, resume));
                ctx.request_repaint();
            }
            if !self.connection.running() {
                if let Some((path, resume)) = self.updater.restart.take() {
                    let mut run = std::process::Command::new(&path);
                    run.arg("--wait-for-instance");
                    if let Some(proxy) = resume { run.arg(if proxy {"--connect-proxy"} else {"--connect-system"}); }
                    match run.spawn() {
                        Ok(_) => { self.leaving = true; ctx.send_viewport_cmd(ViewportCommand::Close); }
                        Err(e) => { self.notice = Some(format!("Не удалось открыть новую версию: {e}")); }
                    }
                }
            }
        }
    }
}

fn label(ui: &mut Ui, value: impl Into<String>, size: f32, color: Color32, bold: bool) -> Response {
    let family = if bold {
        FontFamily::Name("heading".into())
    } else {
        FontFamily::Proportional
    };
    ui.label(
        RichText::new(value.into())
            .font(FontId::new(size, family))
            .color(color),
    )
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Quiet,
}

fn button(ui: &mut Ui, p: Palette, title: &str, kind: ButtonKind) -> Response {
    let (fill, stroke, text) = match kind {
        ButtonKind::Primary => (p.accent, Stroke::NONE, p.on_accent),
        ButtonKind::Secondary => (p.page, Stroke::new(1.0_f32, p.line), p.text),
        ButtonKind::Quiet => (Color32::TRANSPARENT, Stroke::NONE, p.muted),
    };
    let control = Button::new(RichText::new(title).color(text))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(20)
        .min_size(vec2(0.0, 40.0));
    if ui.layout().is_vertical() {
        ui.horizontal(|ui| ui.add(control)).inner
    } else {
        ui.add(control)
    }
}

fn divider(ui: &mut Ui, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, p.line),
    );
}

fn nav_item(
    ui: &mut Ui,
    p: Palette,
    name: &str,
    title: &str,
    selected: bool,
    width: f32,
) -> Response {
    let available = width - 35.0;
    let galley = ui
        .painter()
        .layout(title.into(), FontId::proportional(14.0), p.text, available);
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, (galley.size().y + 14.0).max(40.0)),
        Sense::click(),
    );
    if selected || response.hovered() {
        ui.painter()
            .rect_filled(rect, 9, if selected { p.selected } else { p.hover });
    }
    draw_icon(
        ui.painter(),
        pos2(rect.min.x + 17.0, rect.center().y),
        name,
        16.0,
        p.text,
    );
    ui.painter().galley(
        pos2(rect.min.x + 32.0, rect.center().y - galley.size().y / 2.0),
        galley,
        p.text,
    );
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, title));
    response
}

fn tab_item(ui: &mut Ui, p: Palette, name: &str, title: &str, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 59.0), Sense::click());
    let center = pos2(rect.center().x, rect.min.y + 21.0);
    if selected {
        ui.painter().rect_filled(
            Rect::from_center_size(center, vec2(46.0, 28.0)),
            14,
            p.selected,
        );
    }
    draw_icon(ui.painter(), center, name, 16.0, p.text);
    ui.painter().text(
        pos2(center.x, rect.min.y + 41.0),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(11.0),
        if selected { p.text } else { p.muted },
    );
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, title));
    response
}

fn profile_item(ui: &mut Ui, p: Palette, title: &str, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::click());
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 9, p.hover);
    }
    let avatar = pos2(rect.left() + 24.0, rect.center().y);
    ui.painter().circle_filled(avatar, 16.0, p.selected);
    let initial: String = title.chars().take(1).collect();
    ui.painter().text(
        avatar,
        Align2::CENTER_CENTER,
        initial,
        FontId::new(14.0, FontFamily::Name("heading".into())),
        p.text,
    );
    let left = rect.left() + 48.0;
    ui.painter().text(
        pos2(left, rect.center().y - 7.0),
        Align2::LEFT_CENTER,
        title,
        FontId::new(13.0, FontFamily::Name("heading".into())),
        p.text,
    );
    ui.painter().text(
        pos2(left, rect.center().y + 9.0),
        Align2::LEFT_CENTER,
        concat!("Версия ", env!("CARGO_PKG_VERSION")),
        FontId::proportional(12.0),
        p.muted,
    );
    draw_icon(
        ui.painter(),
        pos2(rect.right() - 12.0, rect.center().y),
        "chevron",
        13.0,
        p.muted,
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, "Профиль"));
    response
}

fn glyph_button(ui: &mut Ui, p: Palette, name: &str, title: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click());
    if response.hovered() || response.has_focus() {
        ui.painter().circle_filled(rect.center(), 17.0, p.hover);
    }
    draw_icon(ui.painter(), rect.center(), name, 17.0, p.text);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, title));
    response.on_hover_text(title)
}

fn icon(ui: &mut Ui, name: &str, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    draw_icon(ui.painter(), rect.center(), name, size, color);
}

fn draw_icon(p: &Painter, at: Pos2, name: &str, scale: f32, color: Color32) {
    let scale = scale / 16.0;
    let point = |x, y| at + vec2(x, y) * scale;
    let stroke = Stroke::new(1.15_f32, color);
    let line = |points: &[(f32, f32)]| {
        p.add(Shape::line(
            points.iter().map(|&(x, y)| point(x, y)).collect(),
            stroke,
        ))
    };
    let circle = |x, y, radius: f32| p.circle_stroke(point(x, y), radius * scale, stroke);
    let rect = |x1, y1, x2, y2| {
        p.rect_stroke(
            Rect::from_two_pos(point(x1, y1), point(x2, y2)),
            1,
            stroke,
            StrokeKind::Middle,
        )
    };
    match name {
        "power" => {
            let arc = (0..=20)
                .map(|i| {
                    let angle = -0.97 + (i as f32 / 20.0) * 5.08;
                    point(6.0 * angle.cos(), 6.0 * angle.sin())
                })
                .collect();
            p.add(Shape::line(arc, stroke));
            line(&[(0., -7.), (0., -1.)]);
        }
        "route" => {
            circle(-4., -4., 2.2);
            line(&[
                (-4., -2.),
                (-4., 5.),
                (6., 5.),
                (6., 1.),
                (2., -2.),
                (0., 1.),
                (0., 4.),
            ]);
        }
        "card" => {
            rect(-7., -4.5, 7., 4.5);
            line(&[(-7., -1.5), (7., -1.5)]);
            line(&[(-5., 2.), (-2., 2.)]);
        }
        "devices" => {
            rect(-6., -5., 6., 3.);
            line(&[(-6., 3.), (-8., 6.), (8., 6.), (6., 3.)]);
        }
        "room" | "globe" => {
            circle(0., 0., 7.);
            line(&[(-6.5, 0.), (6.5, 0.)]);
            for s in [-1., 1.] {
                line(&[
                    (0., -7.),
                    (2.4 * s, -4.),
                    (3.2 * s, 0.),
                    (2.4 * s, 4.),
                    (0., 7.),
                ]);
            }
        }
        "apps" => {
            rect(-6., -6., 1., 1.);
            rect(1., -6., 7., 0.);
            rect(-6., 1., 0., 7.);
        }
        "bolt" => {
            line(&[
                (1., -8.),
                (-5., 1.),
                (-0.5, 1.),
                (-2., 8.),
                (5., -2.),
                (0.5, -2.),
                (1., -8.),
            ]);
        }
        "file" => {
            line(&[
                (-5., -7.),
                (1., -7.),
                (5., -3.),
                (5., 7.),
                (-5., 7.),
                (-5., -7.),
            ]);
            line(&[(1., -7.), (1., -3.), (5., -3.)]);
        }
        "gear" | "sun" => {
            circle(0., 0., if name == "sun" { 3.5 } else { 4.4 });
            if name == "gear" {
                circle(0., 0., 1.4);
            }
            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::FRAC_PI_4;
                line(&[
                    (angle.cos() * 5.8, angle.sin() * 5.8),
                    (angle.cos() * 7.7, angle.sin() * 7.7),
                ]);
            }
        }
        "profile" => {
            circle(0., -3.2, 3.2);
            line(&[
                (-6., 7.),
                (-5., 4.),
                (-2.5, 2.),
                (2.5, 2.),
                (5., 4.),
                (6., 7.),
            ]);
        }
        "exit" => {
            line(&[(1., -6.), (-6., -7.), (-6., 7.), (1., 6.)]);
            line(&[(-2., 0.), (7., 0.), (4., -3.)]);
            line(&[(7., 0.), (4., 3.)]);
        }
        "menu" => {
            for y in [-4., 0., 4.] {
                line(&[(-6., y), (6., y)]);
            }
        }
        "chevron" => {
            line(&[(-2., -4.), (2., 0.), (-2., 4.)]);
        }
        "down" => {
            line(&[(-4., -2.), (0., 2.), (4., -2.)]);
        }
        "check" => { line(&[(-6., 0.), (-2., 4.), (6., -5.)]); }
        "update" => {
            line(&[(0., -7.), (0., 3.), (-3., 0.)]);
            line(&[(0., 3.), (3., 0.)]);
            line(&[(-6., 3.), (-6., 7.), (6., 7.), (6., 3.)]);
        }
        _ => {}
    }
}

struct Verification {
    destination: PathBuf,
    step: usize,
    frame: usize,
}

impl Verification {
    fn new(destination: PathBuf) -> Self {
        Self {
            destination,
            step: 0,
            frame: 0,
        }
    }

    fn tick(&mut self, app: &mut Demo, ctx: &Context) {
        let scenarios = [
            ("light", Page::Vpn, "home"),
            ("light", Page::Routes, "routes"),
            ("light", Page::Devices, "devices"),
            ("light", Page::External, "external"),
            ("light", Page::Apps, "apps"),
            ("light", Page::Engines, "engines"),
            ("light", Page::Split, "split"),
            ("light", Page::Rooms, "rooms"),
            ("light", Page::Logs, "logs"),
            ("light", Page::Profile, "profile"),
            ("dark", Page::Vpn, "home"),
            ("dark", Page::Apps, "apps"),
            ("dark", Page::Devices, "devices"),
            ("dark", Page::External, "external"),
            ("dark", Page::Settings, "settings"),
            ("light", Page::Vpn, "compact-home"),
            ("dark", Page::Vpn, "compact-home"),
        ];
        let Some(&(theme, page, name)) = scenarios.get(self.step) else {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        };
        for event in ctx.input(|input| input.events.clone()) {
            if let Event::Screenshot { image, .. } = event {
                if let Err(error) = save_png(
                    &self.destination.join(format!("{theme}-{name}.png")),
                    &image,
                ) {
                    let _ = std::fs::write(self.destination.join("error.txt"), error);
                }
                self.step += 1;
                self.frame = 0;
                ctx.request_repaint();
                return;
            }
        }
        if self.frame == 0 {
            if name == "compact-home" {
                ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(vec2(320.0, 460.0)));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(376.0, 802.0)));
            }
            app.navigate(page);
            #[cfg(windows)]
            if page == Page::Devices && std::env::var_os("GARLIC_TEST_PAIRING_UI").is_some() {
                app.pairing_form.qr.start(ctx.clone());
            }
            app.command("theme", theme, &[]);
        } else if self.frame == 5 {
            #[cfg(windows)]
            if page == Page::Devices
                && (app.pairing_form.qr.pending()
                    || matches!(
                        app.registry,
                        registry::RegistryView::Idle | registry::RegistryView::Loading(_)
                    ))
            {
                ctx.request_repaint_after(std::time::Duration::from_millis(25));
                return;
            }
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::default()));
        }
        self.frame += 1;
        ctx.request_repaint_after(std::time::Duration::from_millis(25));
    }
}

fn save_png(path: &std::path::Path, image: &ColorImage) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(file, image.width() as u32, image.height() as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(image.as_raw()))
        .map_err(|e| e.to_string())
}
