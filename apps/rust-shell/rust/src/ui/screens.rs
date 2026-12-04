use super::*;

const PERMISSIONS: &[(&str, &str)] = &[
    ("lan", "Виртуальная сеть"),
    ("vpn", "VPN"),
    ("both", "Виртуальная сеть и VPN"),
];
const POLICIES: &[(&str, &str)] = &[("vpn", "Через Garlic"), ("direct", "Напрямую")];

#[cfg(any(windows, target_os = "android"))]
fn route_hint<'a>(country: &str, protocol: &str, hint: &'a str, maintenance: &[String]) -> (std::borrow::Cow<'a, str>, bool) {
    let nodes: &[&str] = match country {
        "de" => &["s1", "s2"],
        "nl" => &["s3"],
        "ru" if protocol == "trust" => &["t1", "t2", "s1"],
        "ru" => &["t1", "t2"],
        _ => return (hint.into(), true),
    };
    let offline = |node: &str| maintenance.iter().any(|id| id == node);
    let affected: Vec<_> = nodes.iter().filter(|node| offline(node)).map(|node| node.to_uppercase()).collect();
    if affected.is_empty() {
        return (hint.into(), true);
    }
    let unavailable = affected.len() == nodes.len() || (country == "ru" &&
        ((offline("t1") && offline("t2")) || (protocol == "trust" && offline("s1"))));
    (format!("{hint} · На обслуживании: {}", affected.join(", ")).into(), !unavailable)
}

#[cfg(all(test, any(windows, target_os = "android")))]
mod route_hint_tests {
    use super::*;
    #[test]
    fn maintenance_respects_alternative_entries_and_exits() {
        let offline = vec!["t1".into(), "s1".into()];
        let (hint, available) = route_hint("de", "trust", "", &offline);
        assert!(available && hint.contains("S1"));
        assert!(!route_hint("ru", "trust", "", &offline).1);
        assert!(route_hint("ru", "garlic", "", &offline).1);
        assert!(!route_hint("ru", "garlic", "", &["t1".into(),"t2".into()]).1);
        assert!(!route_hint("nl", "trust", "", &["s3".into()]).1);
        assert!(route_hint("nl", "trust", "", &[]).1);
    }
}

impl Demo {
    pub(super) fn show_page(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.palette;
        if self.page != Page::Vpn {
            let subtitle = match self.page {
                Page::Routes => "Выберите сеть и сервер для подключения",
                Page::Subscription => "Тариф и доступные подключения",
                Page::Devices => "Устройства текущей подписки",
                Page::External => "Резервные подключения из подписки",
                Page::Rooms => "Локальная сеть для игр и общения с друзьями",
                Page::Apps => "Доступ внешних приложений к Garlic",
                Page::Engines => "Ядро запускается при подключении по соответствующему маршруту",
                Page::Logs => "События текущего сеанса",
                Page::Profile => "Аккаунт и подписка",
                Page::Appearance => "Тема приложения",
                Page::Updates => "",
                Page::Split => "Маршруты для отдельных приложений",
                _ => "",
            };
            label(
                ui,
                self.page.title(),
                if compact { 30.0 } else { 36.0 },
                p.text,
                true,
            );
            if !subtitle.is_empty() {
                label(ui, subtitle, 14.0, p.muted, false);
            }
            ui.add_space(14.0);
        }
        #[cfg(any(windows, target_os = "android"))]
        if matches!(self.page, Page::Subscription | Page::Devices) {
            self.registry_screen(ui);
            return;
        }
        match self.page {
            Page::Vpn => self.vpn(ui, compact),
            Page::Routes => self.routes_page(ui),
            Page::Subscription => self.subscription(ui),
            Page::Devices => self.devices(ui),
            Page::External => self.external(ui),
            Page::Rooms => self.rooms(ui),
            Page::Apps => self.apps(ui),
            Page::Engines => self.engines(ui),
            Page::Logs => self.logs(ui),
            Page::Profile => self.profiles(ui),
            Page::Appearance => self.appearance(ui),
            Page::Updates => self.updates(ui),
            Page::Split => self.split(ui),
            Page::Settings => self.settings(ui),
            #[cfg(any(windows, target_os = "android"))]
            Page::Users => self.users_page(ui),
        }
    }

    fn scope_selector(&mut self, ui: &mut Ui) {
        let p = self.palette;
                let mut scope = self.text("scope").to_owned();
                if select(
                    ui,
                    p,
                    "scope",
                    "Режим подключения",
                    &mut scope,
                    &[("vpn", "Системный VPN"), ("proxy", "Локальный прокси")],
                ) {
                    self.command("scope", &scope, &[]);
                }
        #[cfg(windows)]
        {
            let proxy = self.text("scope") == "proxy";
            if self.connection.running() && proxy != self.connection.proxy_only {
                label(ui, "Режим сменится при следующем подключении.", 13.0, p.muted, false);
            }
            if proxy || (self.connection.running() && self.connection.proxy_only) {
                let address = garlic_client_logic::WINDOWS_LOCAL_PROXY.to_string();
                ui.horizontal_wrapped(|ui| {
                    label(ui, format!("HTTP / SOCKS5 · {address}"), 13.0, p.muted, false);
                    if button(ui, p, "Копировать", ButtonKind::Quiet).clicked() {
                        ui.ctx().copy_text(address);
                    }
                });
            }
        }
    }

    fn vpn(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.palette;
        if compact {
            if !self.android { self.scope_selector(ui); }
            self.connection_status(ui, true);
            ui.add_space(10.0);
            self.route_summary(ui, true);
            return;
        }
        label(ui, "VPN", 36.0, p.text, true);
        label(
            ui,
            "Состояние подключения этого компьютера",
            14.0,
            p.muted,
            false,
        );
        ui.add_space(12.0);
        ui.columns(2, |cols| {
            let top = cols[1].cursor().top();
            self.route_summary(&mut cols[1], false);
            cols[1].add_space(6.0);
            framed(&mut cols[1], p, false, 0.0, |ui| self.scope_selector(ui));
            let right_height = cols[1].min_rect().bottom() - top;
            let inner = (right_height - p.frame(false).total_margin().sum().y).max(0.0);
            framed(&mut cols[0], p, false, inner, |ui| self.connection_status(ui, false));
        });
        ui.add_space(6.0);
        ui.columns(2, |cols| {
            framed(&mut cols[0], p, false, 0.0, |ui| {
                if link(ui, p, "card", "Подписка", self.profile()).clicked() {
                    self.navigate(Page::Subscription);
                }
            });
            framed(&mut cols[1], p, false, 0.0, |ui| {
                if link(ui, p, "globe", "External Connection", "Внешние подключения").clicked()
                {
                    self.navigate(Page::External);
                }
            });
        });
    }

    fn connection_status(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.palette;
        let connected = self.flag("connected");
        ui.vertical_centered(|ui| {
            ui.add_space(if compact { 22.0 } else { 42.0 });
            let (tile, _) = ui.allocate_exact_size(Vec2::splat(62.0), Sense::hover());
            ui.painter().rect_filled(tile, 16, p.surface);
            if let Some(logo) = self.logo.as_ref().filter(|_| !compact) {
                ui.painter().image(
                    logo.id(),
                    Rect::from_center_size(tile.center(), vec2(40.0, 40.0)),
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    p.text,
                );
            } else {
                draw_icon(ui.painter(), tile.center(), "power", 26.0, p.muted);
            }
            ui.add_space(5.0);
            #[cfg(not(any(windows,target_os="android")))]
            let title = match (connected, compact) {
                (true, true) => "VPN подключён",
                (false, true) => "VPN отключён",
                (true, false) => "Подключено",
                (false, false) => "Не подключено",
            };
            #[cfg(windows)]
            let title=self.connection.status();
            #[cfg(windows)]
            let reauthorize = self.connection.authorization_required;
            #[cfg(target_os = "android")]
            let status = self.mobile_status();
            #[cfg(target_os = "android")]
            let reauthorize = self.mobile_login.session.is_some() && (status == -2
                || matches!(self.registry, registry::RegistryView::Failed(DEVICE_SIGN_IN_REQUIRED)));
            #[cfg(not(any(windows, target_os = "android")))]
            let reauthorize = false;
            #[cfg(windows)]
            let switch_device = self.connection.device_in_use && !self.connection.running();
            #[cfg(target_os = "android")]
            let switch_device = status == -3 && self.mobile_login.session.is_some();
            #[cfg(not(any(windows, target_os = "android")))]
            let switch_device = false;
            #[cfg(target_os="android")]
            let title = if reauthorize { "Устройство не авторизовано" } else {
                match status {1=>"Разрешение Android",2=>"Подключение…",3=>"VPN подключён",4=>"Отключение…",-1=>"Сбой подключения",-3=>"Подписка используется на другом устройстве",_=>"VPN отключён"}
            };
            label(ui, title, if compact { 32.0 } else { 28.0 }, p.text, true);
            #[cfg(target_os = "android")]
            let mobile_action = self.mobile_login.primary_action(status > 0);
            #[cfg(target_os = "android")]
            let restoring = mobile_action == super::startup_action::Action::Wait;
            #[cfg(not(target_os = "android"))]
            let restoring = false;
            label(
                ui,
                if reauthorize {
                    "Требуется повторный вход в подписку.".into()
                } else if switch_device {
                    "При переключении прежнее подключение завершится.".into()
                } else if restoring {
                    "Восстанавливаем вход…".into()
                } else if connected {
                    self.route_details()
                } else if compact {
                    "Трафик идёт напрямую".into()
                } else {
                    "VPN выключен".into()
                },
                14.0,
                p.muted,
                false,
            );
            ui.add_space(8.0);
            #[cfg(not(target_os="android"))]
            let action = if connected {
                "Отключить"
            } else {
                "Подключить"
            };
            #[cfg(windows)]
            let action=if self.connection.running() {"Отключить"} else {action};
            #[cfg(target_os="android")]
            let (action, action_enabled) = mobile_action.button();
            #[cfg(not(target_os="android"))]
            let action_enabled = true;
            let width = if compact {
                ui.available_width()
            } else {
                ui.available_width().min(174.0)
            };
            let action = if reauthorize { "Войти заново" } else if switch_device {
                "Переключить на это устройство"
            } else { action };
            let response = ui
                .add_enabled(
                    reauthorize || switch_device || action_enabled,
                    Button::new(RichText::new(action).strong().color(p.on_accent))
                        .fill(p.accent)
                        .stroke(Stroke::NONE)
                        .corner_radius(24)
                        .min_size(vec2(width, 44.0)),
                );
            #[cfg(all(windows,debug_assertions))]
            if let Some(path)=std::env::var_os("GARLIC_UI_TRACE") {
                if ui.input(|i|i.pointer.any_pressed()||i.pointer.any_released()) {
                    use std::io::Write;
                    if let Ok(mut log)=std::fs::OpenOptions::new().append(true).create(true).open(path) {
                        let _=writeln!(log,"pointer={:?} button={:?} hover={} clicked={} enabled={}",ui.input(|i|i.pointer.interact_pos()),response.rect,response.hovered(),response.clicked(),response.enabled());
                    }
                }
            }
            if response.clicked() {
                if reauthorize {
                    #[cfg(target_os = "android")]
                    self.reenter_android_subscription();
                    #[cfg(windows)]
                    {
                        self.connection.authorization_required = false;
                        self.navigate(Page::Subscription);
                        self.registry = registry::RegistryView::Failed(DEVICE_SIGN_IN_REQUIRED);
                    }
                } else {
                    self.command("connect", if switch_device { "takeover" } else { "" }, &[]);
                }
            }
            ui.add_space(14.0);
        });
    }

    fn route_summary(&mut self, ui: &mut Ui, compact: bool) {
        let p = self.palette;
        framed(ui, p, true, if compact { 0.0 } else { 162.0 }, |ui| {
            #[cfg(any(windows,target_os="android"))]
            let auto = !self.manual;
            #[cfg(not(any(windows,target_os="android")))]
            let auto = self.text("mode") == "auto";
            ui.horizontal(|ui| {
                label(ui, "Маршрут", 13.0, p.muted, false);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    label(ui, if auto { "Автоматический" } else { "Вручную" }, 12.0, p.muted, true);
                });
            });
            #[cfg(any(windows,target_os="android"))]
            let preferred = match self.route_protocol.as_str() {
                "garlic" => "Garlic",
                "dev" => "Dev Connection",
                _ => "TrustTunnel",
            };
            #[cfg(not(any(windows,target_os="android")))]
            let preferred = "Garlic";
            let heading = if self.flag("connected") {
                self.route_details()
            } else if auto {
                "Ожидает подключения".to_owned()
            } else {
                preferred.to_owned()
            };
            let text = RichText::new(&heading)
                .font(FontId::new(18.0, FontFamily::Name("heading".into())))
                .color(p.text);
            if ui.add(Label::new(text).truncate().sense(Sense::click()))
                .on_hover_text(format!("{heading} · Настроить маршруты")).clicked() {
                self.navigate(Page::Routes);
            }
            ui.add_space(6.0);
            let mode_button = |ui: &mut Ui, title: &str, active: bool| {
                let fill = if active { p.accent } else { p.page };
                let text = if active { p.on_accent } else { p.text };
                ui.add_sized(vec2(ui.available_width(), 40.0),
                    Button::new(RichText::new(title).color(text)).fill(fill).stroke(Stroke::NONE).corner_radius(22))
            };
            ui.columns(2, |cols| {
                if mode_button(&mut cols[0], "Авто", auto).clicked() {
                    #[cfg(any(windows,target_os="android"))]
                    self.select_route_country("auto");
                    #[cfg(not(any(windows,target_os="android")))]
                    { self.manual = false; self.command("auto", "", &[]); }
                }
                if mode_button(&mut cols[1], "Вручную", !auto).clicked() {
                    self.navigate(Page::Routes);
                }
            });
            if !compact {
                divider(ui, p);
                if link(ui, p, "route", "Настроить маршруты", "").clicked() {
                    self.navigate(Page::Routes);
                }
            }
        });
    }

    fn route_details(&self) -> String {
        #[cfg(windows)]
        if let Some(host)=self.connection.host.as_ref(){return format!("{} · {host}", self.connection.protocol)}
        #[cfg(target_os="android")]
        if self.mobile_status()==3 {
            if let Some((origin,_))=self.mobile_login.session.as_ref().and_then(|s|s.tunnel_login()){
                return format!("{}", self.vpn_activity(|env,a| { let value=env.call_method(a,"connectedOrigin","()Ljava/lang/String;",&[])?.l()?; let text:String=env.get_string(&jni::objects::JString::from(value))?.into(); Ok(text) }).unwrap_or_else(|_| origin.to_owned()).trim_end_matches('/'));
            }
            return "TrustTunnel".into();
        }
        for row in entries(&self.state["routes"]) {
            if s(&row[0]) == self.text("engine") {
                for node in entries(&row[3]) {
                    if s(&node[0]) == self.text("server") {
                        return format!("{} · {} · {} мс", s(&row[1]), s(&node[1]), node[2]);
                    }
                }
            }
        }
        String::new()
    }

    fn routes_page(&mut self, ui: &mut Ui) {
        #[cfg(any(windows,target_os="android"))]
        if self.verify.is_none() {
            let p = self.palette;
            if !self.flag("signedOut") && matches!(self.registry, registry::RegistryView::Idle) {
                self.load_registry(ui.ctx(), registry::Operation::Read);
            }
            self.poll_registry();
            if self.route_protocol != "dev" {
                section(ui, p, "Страна");
                for (id, name, hint) in [("auto","Автоматически","Сервер подписки"),("de","Германия","Вход напрямую"),("nl","Нидерланды","Вход напрямую"),("ru","Россия","Через T1/T2 с зарубежным выходом")] {
                    let maintenance = match &self.registry {
                        registry::RegistryView::Ready(sub) => sub.maintenance_nodes.as_deref().unwrap_or_default(),
                        _ => &[],
                    };
                    let (hint, enabled) = route_hint(id, &self.route_protocol, hint, maintenance);
                    let selected = if id == "auto" { !self.manual } else { self.manual && self.route == id };
                    if ui.add_enabled_ui(enabled, |ui| radio(ui, p, selected, name, &hint)).inner.clicked() {
                        self.select_route_country(id);
                    }
                    divider(ui, p);
                }
            }
            section(ui, p, "Протокол");
            for (id, name, hint) in [
                ("trust","TrustTunnel","HTTP/2"),
                ("garlic","Garlic","GEX4 с поддержкой GEX3"),
                ("dev","Dev Connection","Резерв HTTPS этого устройства · TCP"),
            ] {
                if radio(ui, p, self.route_protocol == id, name, hint).clicked() {
                    if self.config.as_ref().is_some_and(|d| std::fs::create_dir_all(d).and_then(|_| std::fs::write(d.join("route-protocol"), id)).is_ok()) {
                        self.route_protocol = id.into();
                    } else { self.notice = Some("Не удалось сохранить протокол.".into()); }
                }
            }
            if let registry::RegistryView::Ready(sub) = &self.registry {
                if let Some(quota) = sub.premium_gb {
                    ui.add_space(8.0);
                    framed(ui, p, true, 0.0, |ui| {
                        section(ui, p, "★ Белый список");
                        label(ui, format!("В разработке · лимит {quota} ГБ"), 14.0, p.muted, false);
                    });
                }
            }
            #[cfg(windows)]
            if self.route_protocol == "dev" {
                self.windows_reserve_settings(ui);
            }
            return;
        }
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, "Режим выбора");
            if radio(
                ui,
                p,
                self.text("mode") == "auto" && !self.manual,
                "Автоматически",
                "Garlic выбирает доступный маршрут",
            )
            .clicked()
            {
                self.manual = false;
                self.command("auto", "", &[]);
            }
            divider(ui, p);
            if radio(
                ui,
                p,
                self.manual || self.text("mode") == "manual",
                "Вручную",
                "Выберите сеть и сервер",
            )
            .clicked()
            {
                if self.text("mode") == "manual" {
                    self.manual = true;
                } else {
                    self.manual = !self.manual;
                }
            }
            animated(
                ui,
                "manual-accordion",
                self.manual || self.text("mode") == "manual",
                |ui| {
                    let routes = self.state["routes"].clone();
                    for route in entries(&routes) {
                        let id = s(&route[0]);
                        if self.text("profile") == "work" && id != "garlic" {
                            continue;
                        }
                        let open = self.route == id;
                        if link(
                            ui,
                            p,
                            if open { "down" } else { "chevron" },
                            s(&route[1]),
                            s(&route[2]),
                        )
                        .clicked()
                        {
                            self.route = if open { String::new() } else { id.into() };
                        }
                        animated(ui, id, open, |ui| {
                            ui.indent(id, |ui| {
                                for server in entries(&route[3]) {
                                    let node = s(&server[0]);
                                    let ms = server[2].as_u64().unwrap_or(0);
                                    let hint = if ms == 0 {
                                        "Недоступен".into()
                                    } else {
                                        format!("{ms} мс")
                                    };
                                    let selected = self.text("mode") == "manual"
                                        && self.text("engine") == id
                                        && self.text("server") == node;
                                    if ui
                                        .add_enabled_ui(ms != 0, |ui| {
                                            radio(ui, p, selected, s(&server[1]), &hint)
                                        })
                                        .inner
                                        .clicked()
                                    {
                                        self.command("route", id, &[("server", node)]);
                                    }
                                }
                            });
                        });
                    }
                },
            );
        });
        ui.add_space(8.0);
        framed(ui, p, false, 0.0, |ui| {
            if link(
                ui,
                p,
                "globe",
                "External Connection",
                "Резервные подключения",
            )
            .clicked()
            {
                self.navigate(Page::External);
            }
            divider(ui, p);
            if !self.android && link(
                ui,
                p,
                "route",
                "Раздельное туннелирование",
                "Правила приложений",
            )
            .clicked()
            {
                self.navigate(Page::Split);
            }
        });
    }

    fn subscription(&mut self, ui: &mut Ui) {
        let p = self.palette;
        if self.flag("signedOut") {
            if button(ui, p, "Выбрать профиль", ButtonKind::Primary).clicked() {
                self.navigate(Page::Profile);
            }
            return;
        }
        let count = entries(&self.state["devices"][self.text("profile")]).len();
        pair(
            ui,
            p,
            175.0,
            self,
            |app, ui| {
                section(ui, p, app.profile());
                label(ui, "Подписка активна", 20.0, p.text, true);
                label(ui, format!("{count} из 3 устройств"), 14.0, p.muted, false);
            },
            |app, ui| {
                section(ui, p, "Подключения");
                if link(
                    ui,
                    p,
                    "devices",
                    "Мои устройства",
                    "Управление устройствами",
                )
                .clicked()
                {
                    app.navigate(Page::Devices);
                }
                divider(ui, p);
                if link(ui, p, "globe", "External Connection", "Резервные маршруты").clicked()
                {
                    app.navigate(Page::External);
                }
            },
        );
    }

    fn devices(&mut self, ui: &mut Ui) {
        let p = self.palette;
        let devices = self.state["devices"][self.text("profile")].clone();
        let count = entries(&devices).len();
        let active_id = if self.android { "phone" } else { "windows" };
        let height = if count > 2 { 222.0 } else { 164.0 };
        pair(
            ui,
            p,
            height,
            self,
            |app, ui| {
                ui.horizontal(|ui| {
                    section(ui, p, app.profile());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        badge(ui, p, &format!("{count} из 3 устройств"))
                    });
                });
                ui.spacing_mut().item_spacing.y = 5.0;
                for (index, device) in entries(&devices).iter().enumerate() {
                    if index > 0 {
                        divider(ui, p);
                    }
                    detail_row(ui, p, None, s(&device[1]), s(&device[2]), |ui| {
                        if device[0] == active_id {
                            badge(ui, p, "Текущее");
                        } else if button(ui, p, "Удалить", ButtonKind::Secondary).clicked() {
                            app.confirm = Some(Confirm::RemoveDevice(s(&device[0]).into()));
                        }
                    });
                }
            },
            |app, ui| {
                section(ui, p, "Подключить устройство");
                label(
                    ui,
                    if count >= 3 {
                        "Все три слота заняты. Освободите слот, чтобы подключить другое устройство."
                    } else {
                        "Войдите на новом устройстве в эту же подписку. Оно займёт один свободный слот."
                    },
                    14.0,
                    p.muted,
                    false,
                );
                let enabled = count < 3 && !app.flag("signedOut");
                if ui
                    .add_enabled_ui(enabled, |ui| {
                        button(ui, p, "＋  Подключить устройство", ButtonKind::Primary)
                    })
                    .inner
                    .clicked()
                {
                    app.confirm = Some(Confirm::AddDevice);
                }
            },
        );
    }

    #[cfg(windows)]
    fn windows_reserve_settings(&mut self, ui: &mut Ui) {
        if button(ui, self.palette, "Загрузить профиль HTTPS", ButtonKind::Secondary).clicked() {
            if let Some(path) = tray::choose_reserve() {
                self.notice = Some(match windows_connection::install_reserve(&path) {
                    Ok(host) => format!("Резерв готов к подключению · {host}"),
                    Err(error) => error.to_string(),
                });
            }
        }
    }

    fn external(&mut self, ui: &mut Ui) {
        let p = self.palette;
        #[cfg(target_os = "android")]
        self.android_reserve_settings(ui);
        #[cfg(not(target_os = "android"))]
        pair(ui, p, 164.0, self, |app, ui| {
            section(ui, p, "Подключения");
            #[cfg(windows)]
            if let Some(host) = app.connection.host.as_deref() {
                detail_row(ui, p, Some("route"), &app.connection.protocol, host, |_| {});
            } else {
                label(ui, app.connection.status(), 16.0, p.text, true);
            }
            divider(ui, p);
            label(ui, "Dev Connection", 16.0, p.text, true);
            #[cfg(windows)]
            app.windows_reserve_settings(ui);
        }, |app, ui| {
            section(ui, p, "Маршрут");
            if link(ui, p, "route", "Выбрать вручную", "Страна и протокол").clicked() {
                app.navigate(Page::Routes);
            }
        });
    }

    fn apps(&mut self, ui: &mut Ui) {
        let p = self.palette;
        let mut permissions = self.state["apps"].as_object().cloned().unwrap_or_default();
        if let Some(rules) = self.state["rules"].as_object() {
            for (path, policy) in rules {
                if policy == "vpn" {
                    let entry = permissions.entry(path.clone()).or_insert_with(|| Value::from("vpn"));
                    if *entry == "lan" { *entry = Value::from("both"); }
                }
            }
        }
        let app_count = permissions.len();
        let visible_rows = app_count.clamp(2, 4);
        pair(
            ui,
            p,
            188.0_f32.max(visible_rows as f32 * 64.0 + 28.0),
            self,
            |app, ui| {
                section(ui, p, "Подключить приложение");
                field(
                    ui,
                    p,
                    "app-name",
                    if cfg!(windows) { "Путь к EXE" } else { "Название приложения" },
                    if cfg!(windows) { "Полный путь к приложению" } else { "Имя внешнего приложения" },
                    &mut app.app_name,
                );
                #[cfg(windows)]
                if button(ui, p, "Выбрать EXE…", ButtonKind::Secondary).clicked() {
                    if let Some(path) = super::tray::choose_exe() { app.app_name = path; }
                }
                select(
                    ui,
                    p,
                    "app-scope",
                    "Разрешения приложения",
                    &mut app.app_permission,
                    PERMISSIONS,
                );
                let available = !app.app_name.trim().is_empty();
                if ui
                    .add_enabled_ui(available, |ui| {
                        button(ui, p, "Разрешить доступ", ButtonKind::Primary)
                    })
                    .inner
                    .clicked()
                {
                    let name = app.app_name.clone();
                    let permission = app.app_permission.clone();
                    #[cfg(windows)]
                    let success = match permission.as_str() {
                        "vpn" | "both" => app.command("rule", &name, &[("policy", "vpn")])
                            && if permission == "both" { app.command("app-grant", &name, &[("permission", "lan")]) }
                               else if app.state["apps"].get(&name).is_some() { app.command("app-revoke", &name, &[]) }
                               else { true },
                        _ => app.command("app-grant", &name, &[("permission", "lan")])
                            && (app.state["rules"].get(&name).is_none() || app.command("remove-rule", &name, &[])),
                    };
                    #[cfg(not(windows))]
                    let success = app.command("app-grant", &name, &[("permission", &permission)]);
                    if success {
                        app.app_name.clear();
                    }
                }
            },
            |app, ui| {
                section(ui, p, "Разрешённые приложения");
                if app_count == 0 {
                    label(ui, "Пока приложений нет", 14.0, p.muted, false);
                    return;
                }
                ScrollArea::vertical()
                    .id_salt("permitted")
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for (index, (name, value)) in permissions.iter().enumerate() {
                            if index != 0 {
                                divider(ui, p);
                            }
                            detail_row(
                                ui,
                                p,
                                Some("apps"),
                                name.rsplit(['\\', '/']).next().unwrap_or(name),
                                option(PERMISSIONS, s(value)),
                                |ui| {
                                    if button(ui, p, "Отозвать", ButtonKind::Secondary).clicked()
                                    {
                                        if app.state["rules"].get(name).is_some() {
                                            app.command("remove-rule", name, &[]);
                                        }
                                        if app.state["apps"].get(name).is_some() {
                                            app.command("app-revoke", name, &[]);
                                        }
                                    }
                                },
                            );
                            if name.contains(['\\', '/']) {
                                ui.add(Label::new(RichText::new(name).small().color(p.muted)).truncate())
                                    .on_hover_text(name);
                            }
                        }
                    });
            },
        );
    }

    fn engines(&mut self, ui: &mut Ui) {
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            for (index, (key, name, desc)) in [
                ("garlic", "Garlic GEX4", "Основное подключение"),
                ("trust", "TrustTunnel", "HTTP/2"),
                ("dev", "Dev Connection", "External Connection"),
            ]
            .into_iter()
            .enumerate()
            {
                if index != 0 {
                    divider(ui, p);
                }
                detail_row(ui, p, Some("bolt"), name, desc, |ui| {
                    #[cfg(windows)]
                    let selected = matches!(
                        (key, self.connection.protocol.as_str()),
                        ("garlic", "Garlic") | ("trust", "TrustTunnel") | ("dev", "Dev Connection" | "Резерв HTTPS")
                    );
                    #[cfg(windows)]
                    let active = selected && self.connection.host.is_some();
                    #[cfg(not(windows))]
                    let active = self.flag("connected") && self.text("engine") == key;
                    #[cfg(target_os = "android")]
                    let failed = self.mobile_status() == -1 && self.route_protocol == key;
                    #[cfg(windows)]
                    let failed = selected && self.connection.failed;
                    #[cfg(not(any(windows, target_os = "android")))]
                    let failed = false;
                    let (status, dot) = if active { ("Работает", Color32::from_rgb(39, 139, 94)) }
                        else if failed { ("Ошибка", Color32::from_rgb(193, 65, 62)) }
                        else { ("Не подключён", p.muted) };
                    ui.horizontal(|ui| {
                        let (mark, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(mark.center(), 4.0, dot);
                        label(ui, status, 13.0, p.text, false);
                    });
                });
            }
        });
    }

    fn rooms(&mut self, ui: &mut Ui) {
        let p = self.palette;
        let active = self.text("roomCode").to_owned();
        let room_name = self.text("roomName").to_owned();
        let subnet = self.text("subnet").to_owned();
        let mut next_subnet = subnet.clone();
        let joined = self.state["joinedRooms"].clone();
        let public = self.state["publicRooms"].clone();
        framed(ui, p, false, 0.0, |ui| {
            section(
                ui,
                p,
                if active.is_empty() {
                    "Мои комнаты"
                } else {
                    &room_name
                },
            );
            label(
                ui,
                format!("{} из 5 комнат · {}", entries(&joined).len(), if active.is_empty() { "нет активной комнаты" } else { "одна активная" }),
                13.0,
                p.muted,
                false,
            );
            if !active.is_empty() {
                label(
                    ui,
                    format!("Код приглашения  {active}"),
                    14.0,
                    p.text,
                    false,
                );
                if button(ui, p, "Скопировать код", ButtonKind::Quiet).clicked() {
                    ui.ctx().copy_text(active.clone());
                }
            }
            for row in entries(&joined) {
                let code = s(&row[0]);
                divider(ui, p);
                detail_row(
                    ui,
                    p,
                    Some("room"),
                    s(&row[1]),
                    if active == code {
                        "Активная"
                    } else {
                        code
                    },
                    |ui| {
                        if button(ui, p, "Выйти", ButtonKind::Quiet).clicked() {
                            self.command("room-leave", code, &[]);
                        }
                        if active != code
                            && button(ui, p, "Переключиться", ButtonKind::Secondary).clicked()
                        {
                            self.command("room-switch", code, &[]);
                        }
                    },
                );
            }
        });
        ui.add_space(8.0);
        pair(
            ui,
            p,
            190.0,
            self,
            |app, ui| {
                section(ui, p, "Создать комнату");
                field(
                    ui,
                    p,
                    "room-name",
                    "Название комнаты",
                    "Например, Игровая",
                    &mut app.room_name,
                );
                select(
                    ui,
                    p,
                    "visibility",
                    "Видимость комнаты",
                    &mut app.room_visibility,
                    &[("private", "Частная"), ("public", "Публичная")],
                );
                if button(ui, p, "Создать", ButtonKind::Primary).clicked() {
                    let (name, visibility) = (app.room_name.clone(), app.room_visibility.clone());
                    if app.command("room-create", &visibility, &[("name", &name)]) {
                        app.room_name.clear();
                    }
                }
            },
            |app, ui| {
                section(ui, p, "Войти в комнату");
                field(
                    ui,
                    p,
                    "room-code",
                    "Код приглашения",
                    "LAN-…",
                    &mut app.room_code,
                );
                if button(ui, p, "Войти по коду", ButtonKind::Secondary).clicked() {
                    let code = app.room_code.clone();
                    if app.command("room-join", &code, &[]) {
                        app.room_code.clear();
                    }
                }
                label(ui, "Здесь видны публичные комнаты, созданные в этом сеансе на устройстве.", 13.0, p.muted, false);
                for room in entries(&public) {
                    if link(ui, p, "room", s(&room[1]), "Публичная комната").clicked()
                    {
                        app.command("room-join", s(&room[0]), &[]);
                    }
                }
            },
        );
        ui.add_space(8.0);
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, "Подсеть комнаты");
            let options = &[
                ("auto", "Автоматически · 10.42.0.0/24"),
                ("10.42.0.0/24", "10.42.0.0/24"),
                ("10.43.0.0/24", "10.43.0.0/24"),
                ("10.0.0.0/24", "10.0.0.0/24 · занята"),
            ];
            if select(ui, p, "subnet", "Подсеть", &mut next_subnet, options) {
                self.command("subnet", &next_subnet, &[]);
            }
        });
    }

    fn split(&mut self, ui: &mut Ui) {
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, "Правила приложений");
            label(
                ui,
                "В режиме «Локальный прокси» выбранные приложения идут через Garlic. Остальные подключаются напрямую. Правила применяются при следующем подключении.",
                14.0,
                p.muted,
                false,
            );
            let saved = self.state["rules"].clone();
            for (name, value) in saved.as_object().into_iter().flatten() {
                divider(ui, p);
                detail_row(
                    ui,
                    p,
                    Some("apps"),
                    name,
                    option(POLICIES, s(value)),
                    |ui| {
                        if button(ui, p, "Удалить", ButtonKind::Quiet).clicked() {
                            self.command("remove-rule", name, &[]);
                        }
                    },
                );
            }
        });
        ui.add_space(8.0);
        framed(ui, p, true, 0.0, |ui| {
            section(ui, p, "Добавить приложение");
            let hint = if self.android {
                ""
            } else {
                r"C:\Apps\Example\example.exe"
            };
            field(
                ui,
                p,
                "rule-path",
                if self.android {
                    "Имя пакета Android"
                } else {
                    "Путь к EXE"
                },
                hint,
                &mut self.rule_path,
            );
            if !self.android {
                #[cfg(windows)]
                if button(ui, p, "Выбрать EXE…", ButtonKind::Secondary).clicked() {
                    if let Some(path) = super::tray::choose_exe() {
                        self.rule_path = path;
                    }
                }
            }
            select(
                ui,
                p,
                "rule-policy",
                "Маршрут приложения",
                &mut self.rule_policy,
                POLICIES,
            );
            if button(ui, p, "Добавить правило", ButtonKind::Primary).clicked() {
                let (path, policy) = (self.rule_path.clone(), self.rule_policy.clone());
                if self.command("rule", &path, &[("policy", &policy)]) {
                    self.rule_path.clear();
                }
            }
        });
        ui.add_space(8.0);
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, "Прямое подключение");
            label(
                ui,
                "127.0.0.1:10999 · обычное подключение устройства",
                14.0,
                p.muted,
                false,
            );
            if button(ui, p, "Скопировать адрес", ButtonKind::Quiet).clicked() {
                ui.ctx().copy_text("127.0.0.1:10999".into());
            }
            label(
                ui,
                "В демо порт не открывается. Виртуальные комнаты работают по отдельному маршруту.",
                13.0,
                p.muted,
                false,
            );
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        #[cfg(any(windows, target_os = "android"))]
        self.server_settings(ui);
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            for (index, (page, detail)) in [
                (Page::Appearance, "Системная, светлая и тёмная темы"),
                (Page::Updates, "Источник обновлений"),
                (Page::Split, "Правила приложений"),
            ]
            .into_iter()
            .enumerate()
            {
                if self.android && page == Page::Split { continue; }
                if index != 0 {
                    divider(ui, p);
                }
                if link(ui, p, page.glyph(), page.title(), detail).clicked() {
                    self.navigate(page);
                }
            }
        });
        ui.add_space(8.0);
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, "Подключение");
            for (index, (key, action, title, desc)) in [
                (
                    "autoResume",
                    "auto-resume",
                    "Восстанавливать подключение",
                    "При возврате в сеть",
                ),
                (
                    "statistics",
                    "statistics",
                    "Показывать статистику",
                    "Скорость и отклик",
                ),
                ("tray", "tray", "Оставлять в трее", "При закрытии окна"),
            ]
            .into_iter()
            .enumerate()
            {
                if self.android && key == "tray" {
                    continue;
                }
                if index != 0 {
                    divider(ui, p);
                }
                detail_row(ui, p, None, title, desc, |ui| {
                    if toggle(ui, p, self.flag(key), title).clicked() {
                        self.command(action, "", &[]);
                    }
                });
            }
            if !self.android {
                divider(ui, p);
                self.scope_selector(ui);
            }
        });
        #[cfg(target_os = "android")]
        self.android_reserve_settings(ui);
    }

    fn profiles(&mut self, ui: &mut Ui) {
        #[cfg(target_os="android")]
        if self.android {
            let p = self.palette;
            for (page, icon, title, caption) in [
                (Page::Subscription, "card", "Подписка", "Текущая подписка и доступ"),
                (Page::Devices, "devices", "Мои устройства", "Устройства подписки"),
                (Page::Settings, "gear", "Настройки", "Подключение и оформление"),
                (Page::Updates, "update", "Обновления", "Проверить версию Garlic"),
                (Page::Logs, "file", "Журнал", "Диагностика и экспорт"),
            ] {
                if link(ui, p, icon, title, caption).clicked() { self.navigate(page); }
                divider(ui, p);
            }
            return;
        }
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, self.profile());
            if !self.flag("signedOut") {
                divider(ui, p);
                if link(ui, p, "exit", "Выйти из профиля", "").clicked() {
                    self.confirm = Some(Confirm::SignOut);
                }
            }
        });
    }

    fn appearance(&mut self, ui: &mut Ui) {
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            for (i, (id, title, detail)) in [
                (
                    "auto",
                    "Как в системе",
                    "Переключается вместе с устройством",
                ),
                ("light", "Светлая", "Белый фон и чёрные акценты"),
                ("dark", "Тёмная", "Тёмный фон и белые акценты"),
            ]
            .into_iter()
            .enumerate()
            {
                if i != 0 {
                    divider(ui, p);
                }
                if radio(ui, p, self.text("theme") == id, title, detail).clicked()
                    && self.command("theme", id, &[])
                {
                    if let Some(directory) = &self.config {
                        let result = std::fs::create_dir_all(directory)
                            .and_then(|()| std::fs::write(directory.join("theme"), id));
                        if let Err(error) = result {
                            self.notice = Some(format!("Не удалось сохранить тему. {error}"));
                        }
                    }
                    ui.ctx().request_repaint();
                }
            }
        });
    }

    fn updates(&mut self, ui: &mut Ui) {
        #[cfg(target_os="android")]
        {
            let palette = self.palette;
            label(ui, concat!("Установлена версия ", env!("CARGO_PKG_VERSION")), 14.0, palette.muted, false);
            let include = self.vpn_activity(|env, activity| {
                env.call_method(activity, "includePrereleases", "()Z", &[])?.z()
            }).unwrap_or(true);
            for (enabled, title, detail) in [
                (false, "Стабильные версии", "Только опубликованные релизы"),
                (true, "Стабильные и пререлизы", "Для тестирования новых версий"),
            ] {
                divider(ui, palette);
                if row_button(ui, palette, title, detail, |painter, rect| {
                    draw_icon(painter, pos2(rect.left() + 19.0, rect.center().y),
                        if enabled { "bolt" } else { "check" }, 16.0, palette.text);
                    let center = pos2(rect.right() - 19.0, rect.center().y);
                    painter.circle_stroke(center, 8.0, Stroke::new(1.35, palette.muted));
                    if include == enabled { painter.circle_filled(center, 4.0, palette.text); }
                }).clicked() {
                    let result = self.vpn_activity(|env, activity| {
                        env.call_method(activity, "setIncludePrereleases", "(Z)V",
                            &[jni::objects::JValue::Bool(enabled.into())])?.v()
                    });
                    if result.is_err() { self.notice = Some("Не удалось сохранить канал обновлений.".into()); }
                }
            }
            divider(ui, palette);
            if ui.add_sized(vec2(ui.available_width(), 44.0), Button::new(
                RichText::new("Проверить обновления").strong().color(palette.text))
                .fill(palette.surface).stroke(Stroke::NONE).corner_radius(24)).clicked() {
                if self.vpn_activity(|env,a| env.call_method(a,"openUpdates","()V",&[])?.v()).is_err() {
                    self.notice=Some("Не удалось открыть GitHub.".into());
                }
            }
            return;
        }
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            for (i, (id, title, detail)) in [
                ("stable", "Релизы", "Только стабильные версии"),
                ("preview", "Пререлизы", "Стабильные и тестовые версии"),
            ]
            .into_iter()
            .enumerate()
            {
                if i != 0 {
                    divider(ui, p);
                }
                #[cfg(windows)]
                let enabled = !self.updater.busy();
                #[cfg(not(windows))]
                let enabled = true;
                if ui.add_enabled_ui(enabled, |ui| radio(ui, p, self.text("channel") == id, title, detail)).inner.clicked() {
                    if self.command("channel", id, &[]) {
                        #[cfg(windows)]
                        if let Some(dir) = &self.config {
                            if std::fs::create_dir_all(dir).and_then(|_| std::fs::write(dir.join("update-channel"), id)).is_err() {
                                self.notice = Some("Не удалось сохранить канал обновлений.".into());
                            }
                        }
                    }
                }
            }
            divider(ui, p);
            #[cfg(windows)]
            {
                let previews = self.text("channel") == "preview";
                self.updater.show(ui, p, previews, self.export.as_deref());
            }
        });
    }

    fn logs(&mut self, ui: &mut Ui) {
        #[cfg(windows)]
        {
            let Some(directory) = self.config.as_deref() else { return };
            let rows = super::connection_journal::recent(ui.ctx(), directory);
            let p = self.palette;
            framed(ui, p, false, 0.0, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled_ui(!rows.is_empty(), |ui| {
                        if button(ui, p, "Экспорт журнала", ButtonKind::Primary).clicked() {
                            let result = self.export.as_deref().and_then(super::tray::save_log)
                                .map(|path| super::connection_journal::export(directory, &path).map(|_| path));
                            if let Some(result) = result {
                                self.notice = Some(match result {
                                    Ok(path) => format!("Журнал сохранён. {}", path.display()),
                                    Err(error) => format!("Не удалось сохранить журнал. {error}"),
                                });
                            }
                        }
                        if button(ui, p, "Очистить журнал", ButtonKind::Secondary).clicked() {
                            self.confirm = Some(Confirm::ClearLog);
                        }
                    });
                });
                if rows.is_empty() {
                    label(ui, "Пока нет событий подключения", 14.0, p.muted, false);
                }
                for row in rows.iter().rev() {
                    divider(ui, p);
                    label(ui, super::connection_journal::line(row), 13.0, p.text, false);
                }
            });
        }
        #[cfg(target_os="android")]
        {
            let rows = self.config.as_deref()
                .map(|directory| super::connection_journal::recent(ui.ctx(), directory)).unwrap_or_default();
            let text = self.config.as_ref()
                .and_then(|d| std::fs::read_to_string(d.join("vpn-events.log")).ok()).unwrap_or_default();
            let p = self.palette;
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!text.is_empty() || !rows.is_empty(), |ui| {
                    if button(ui, p, "Отправить файл", ButtonKind::Primary).clicked() {
                        self.share_log();
                    }
                    if button(ui, p, "Очистить журнал", ButtonKind::Secondary).clicked() {
                        self.confirm = Some(Confirm::ClearLog);
                    }
                });
            });
            if text.is_empty() && rows.is_empty() {
                ui.label("Пока нет событий подключения");
            }
            if rows.is_empty() {
                for line in text.lines().rev() { ui.label(line); }
            } else {
                for row in rows.iter().rev() { ui.label(super::connection_journal::line(row)); }
            }
        }
        #[cfg(not(any(windows, target_os = "android")))]
        {
        let p = self.palette;
        framed(ui, p, false, 0.0, |ui| {
            ui.horizontal_wrapped(|ui| {
                if button(ui, p, "Экспорт журнала", ButtonKind::Primary).clicked() {
                    self.export_log();
                }
                if button(ui, p, "Очистить", ButtonKind::Secondary).clicked() {
                    self.confirm = Some(Confirm::ClearLog);
                }
            });
            let journal = entries(&self.state["journal"]);
            if journal.is_empty() {
                label(ui, "Журнал пуст", 14.0, p.muted, false);
            }
            for row in journal.iter().rev() {
                divider(ui, p);
                label(
                    ui,
                    format!("{} UTC · {}", log_time(&row[0]), log_action(s(&row[1]))),
                    13.0,
                    p.text,
                    false,
                );
            }
        });
        }
    }

    #[cfg(not(any(windows, target_os = "android")))]
    fn export_log(&mut self) {
        let result = (|| {
            let data = self.session.request("/api/log", None)?;
            let mut output = String::from("Garlic · журнал\n");
            for row in entries(&data["journal"]) {
                output.push_str(&format!(
                    "{} UTC · {}\n",
                    log_time(&row[0]),
                    log_action(s(&row[1]))
                ));
            }
            let directory = self.export.as_ref().ok_or("Папка экспорта недоступна")?;
            #[cfg(windows)]
            let path = super::tray::save_log(directory).ok_or("")?;
            #[cfg(not(windows))]
            let path = directory.join("garlic-demo-log.txt");
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, output.as_bytes()).map_err(|e| e.to_string())?;
            Ok::<_, String>((output, path))
        })();
        match result {
            Ok((_, path)) => {
                self.notice = Some(format!("Журнал сохранён. {}", path.display()));
            }
            Err(error) if !error.is_empty() => {
                self.notice = Some(format!("Не удалось экспортировать журнал. {error}"))
            }
            Err(_) => {}
        }
    }
}

fn entries(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn s(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

#[cfg(not(any(windows, target_os = "android")))]
fn log_time(value: &Value) -> String {
    let seconds = value.as_u64().unwrap_or(0) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(not(any(windows, target_os = "android")))]
fn log_action(value: &str) -> &str {
    match value {
        "theme" => "Изменена тема",
        "scope" => "Изменён режим подключения",
        "statistics" => "Изменён показ статистики",
        "tray" => "Изменена настройка трея",
        "auto-resume" => "Изменено восстановление подключения",
        "route" => "Выбран сервер",
        "auto" => "Автоматический выбор маршрута",
        "reserve" => "Изменён резервный маршрут",
        "connect" => "Изменено состояние VPN",
        "profile" | "sign-in" => "Вход в профиль",
        "sign-out" => "Выход из профиля",
        "channel" => "Изменён источник обновлений",
        "add-device" => "Подключено устройство",
        "remove-device" => "Удалено устройство",
        "rule" => "Изменено правило приложения",
        "remove-rule" => "Удалено правило приложения",
        "subnet" => "Изменена подсеть",
        "room-create" => "Создана комната",
        "room-join" => "Вход в комнату",
        "room-switch" => "Смена комнаты",
        "room-leave" => "Выход из комнаты",
        "app-grant" => "Доступ приложения разрешён",
        "app-revoke" => "Доступ приложения отозван",
        _ => value,
    }
}

pub(super) fn section(ui: &mut Ui, p: Palette, title: &str) -> Response {
    label(ui, title, 18.0, p.text, true)
}

pub(super) fn framed<R>(
    ui: &mut Ui,
    p: Palette,
    tinted: bool,
    height: f32,
    inner: impl FnOnce(&mut Ui) -> R,
) -> R {
    let frame = p.frame(tinted);
    let room = ui.available_width() - frame.total_margin().sum().x;
    frame
        .show(ui, |ui| {
            ui.set_width(room.max(0.0));
            ui.set_min_height(height);
            inner(ui)
        })
        .inner
}

fn pair(
    ui: &mut Ui,
    p: Palette,
    height: f32,
    app: &mut Demo,
    left: impl FnOnce(&mut Demo, &mut Ui),
    right: impl FnOnce(&mut Demo, &mut Ui),
) {
    if ui.available_width() < 530.0 {
        framed(ui, p, false, 0.0, |ui| left(app, ui));
        ui.add_space(7.0);
        framed(ui, p, true, 0.0, |ui| right(app, ui));
    } else {
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.columns(2, |cols| {
                let left_painter = cols[0].painter().clone();
                let right_painter = cols[1].painter().clone();
                let left_fill = left_painter.add(Shape::Noop);
                let right_fill = right_painter.add(Shape::Noop);
                let left_rect = card_content(&mut cols[0], height, |ui| left(app, ui));
                let right_rect = card_content(&mut cols[1], height, |ui| right(app, ui));
                let bottom = left_rect.bottom().max(right_rect.bottom());
                for (painter, slot, rect, color) in [
                    (left_painter, left_fill, left_rect, p.page),
                    (right_painter, right_fill, right_rect, p.surface),
                ] {
                    let rect = Rect::from_min_max(rect.min, pos2(rect.right(), bottom));
                    painter.set(
                        slot,
                        epaint::RectShape::new(
                            rect,
                            13,
                            color,
                            Stroke::new(1.0_f32, p.line),
                            StrokeKind::Inside,
                        ),
                    );
                }
            });
        });
    }
}

fn card_content(ui: &mut Ui, height: f32, content: impl FnOnce(&mut Ui)) -> Rect {
    let width = ui.available_width();
    Frame::new()
        .inner_margin(17)
        .show(ui, |ui| {
            ui.set_width((width - 34.0).max(0.0));
            ui.set_min_height(height);
            content(ui);
        })
        .response
        .rect
}

fn badge(ui: &mut Ui, p: Palette, text: &str) {
    Frame::new()
        .fill(p.surface)
        .corner_radius(14)
        .inner_margin(Margin::symmetric(9, 5))
        .show(ui, |ui| label(ui, text, 12.0, p.muted, false));
}

pub(super) fn detail_row(
    ui: &mut Ui,
    p: Palette,
    glyph: Option<&str>,
    title: &str,
    hint: &str,
    trailing: impl FnOnce(&mut Ui),
) {
    let width = ui.available_width();
    let icon_space = if glyph.is_some() { 29.0 } else { 0.0 };
    let action_width = (width * 0.35).min(194.0);
    let text_width = (width - icon_space - action_width - 10.0).max(30.0);
    let painter = ui.painter();
    let title = painter.layout(
        title.into(),
        FontId::new(14.0, FontFamily::Name("heading".into())),
        p.text,
        text_width,
    );
    let hint = painter.layout(hint.into(), FontId::proportional(12.0), p.muted, text_width);
    let text_height = title.size().y
        + if hint.is_empty() {
            0.0
        } else {
            3.0 + hint.size().y
        };
    let (rect, _) =
        ui.allocate_exact_size(vec2(width, (text_height + 8.0).max(69.0)), Sense::hover());
    if let Some(glyph) = glyph {
        draw_icon(
            ui.painter(),
            pos2(rect.left() + 9.0, rect.center().y),
            glyph,
            17.0,
            p.text,
        );
    }
    let title_at = pos2(
        rect.left() + icon_space,
        rect.center().y - text_height / 2.0,
    );
    let hint_at = title_at + vec2(0.0, title.size().y + 3.0);
    ui.painter().galley(title_at, title, p.text);
    if !hint.is_empty() {
        ui.painter().galley(hint_at, hint, p.muted);
    }
    let actions = Rect::from_min_max(pos2(rect.right() - action_width, rect.top()), rect.max);
    let mut action_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(actions)
            .layout(Layout::right_to_left(Align::Center)),
    );
    trailing(&mut action_ui);
}

pub(super) fn link(ui: &mut Ui, p: Palette, glyph: &str, title: &str, hint: &str) -> Response {
    row_button(ui, p, title, hint, |painter, rect| {
        draw_icon(
            painter,
            pos2(rect.min.x + 20.0, rect.center().y),
            glyph,
            17.0,
            p.text,
        );
        draw_icon(
            painter,
            pos2(rect.max.x - 14.0, rect.center().y),
            "chevron",
            13.0,
            p.muted,
        );
    })
}

fn radio(ui: &mut Ui, p: Palette, selected: bool, title: &str, hint: &str) -> Response {
    row_button(ui, p, title, hint, |painter, rect| {
        let center = pos2(rect.min.x + 20.0, rect.center().y);
        painter.circle_stroke(
            center,
            8.0,
            Stroke::new(1.35_f32, if selected { p.accent } else { p.muted }),
        );
        if selected {
            painter.circle_filled(center, 4.0, p.accent);
        }
    })
}

fn row_button(
    ui: &mut Ui,
    p: Palette,
    title: &str,
    hint: &str,
    ornament: impl FnOnce(&Painter, Rect),
) -> Response {
    let width = ui.available_width();
    let font = FontId::new(14.0, FontFamily::Name("heading".into()));
    let title_text = ui
        .painter()
        .layout(title.into(), font, p.text, (width - 66.0).max(40.0));
    let hint_text = ui.painter().layout(
        hint.into(),
        FontId::proportional(12.0),
        p.muted,
        (width - 66.0).max(40.0),
    );
    let height = if hint.is_empty() {
        title_text.size().y
    } else {
        title_text.size().y + 3.0 + hint_text.size().y
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, (height + 17.0).max(42.0)), Sense::click());
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 9, p.hover);
    }
    ornament(ui.painter(), rect);
    let top = rect.center().y - height / 2.0;
    let hint_y = top + title_text.size().y + 3.0;
    ui.painter()
        .galley(pos2(rect.min.x + 40.0, top), title_text, p.text);
    if !hint.is_empty() {
        ui.painter()
            .galley(pos2(rect.min.x + 40.0, hint_y), hint_text, p.muted);
    }
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, title));
    response
}

fn toggle(ui: &mut Ui, p: Palette, active: bool, title: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(39.0, 24.0), Sense::click());
    let color = if active { p.accent } else { p.line };
    ui.painter().rect_filled(rect, 12, color);
    let x = if active {
        rect.max.x - 12.0
    } else {
        rect.min.x + 12.0
    };
    ui.painter().circle_filled(
        pos2(x, rect.center().y),
        7.0,
        if active { p.on_accent } else { p.page },
    );
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, active, title));
    response
}

fn option<'a>(choices: &'a [(&str, &str)], selected: &str) -> &'a str {
    choices
        .iter()
        .find(|&&(id, _)| id == selected)
        .map(|&(_, name)| name)
        .unwrap_or("Выбрать…")
}

fn field(ui: &mut Ui, p: Palette, id: &str, title: &str, hint: &str, value: &mut String) {
    label(ui, title, 13.0, p.muted, false);
    ui.add(
        TextEdit::singleline(value)
            .id_salt(id)
            .hint_text(hint)
            .margin(Margin::symmetric(11, 7))
            .min_size(vec2(0.0, 40.0))
            .desired_width(f32::INFINITY),
    );
}

fn select(
    ui: &mut Ui,
    p: Palette,
    id: &str,
    title: &str,
    selected: &mut String,
    choices: &[(&str, &str)],
) -> bool {
    let name = option(choices, selected);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    ui.painter().rect(
        rect,
        12,
        if response.hovered() { p.hover } else { p.page },
        Stroke::new(1.0_f32, p.line),
        StrokeKind::Inside,
    );
    ui.painter().text(
        pos2(rect.min.x + 12.0, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        FontId::proportional(14.0),
        p.text,
    );
    draw_icon(
        ui.painter(),
        pos2(rect.max.x - 16.0, rect.center().y),
        "down",
        15.0,
        p.muted,
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::ComboBox, true, title));
    let mut changed = false;
    Popup::from_toggle_button_response(&response)
        .id(ui.make_persistent_id(id))
        .width(rect.width())
        .frame(p.frame(false).inner_margin(5))
        .show(|ui| {
            ui.set_width((rect.width() - 12.0).max(0.0));
            for &(value, title) in choices {
                if radio(ui, p, selected == value, title, "").clicked() {
                    changed = *selected != value;
                    *selected = value.into();
                    ui.close();
                }
            }
        });
    changed
}

fn animated(ui: &mut Ui, key: &str, open: bool, content: impl FnOnce(&mut Ui)) {
    let id = ui.make_persistent_id(key);
    let amount = ui.ctx().animate_bool_with_time(id, open, 0.15);
    if amount <= 0.0 {
        return;
    }
    if amount >= 1.0 {
        content(ui);
        return;
    }
    let start = ui.next_widget_position();
    let remembered = ui
        .data_mut(|data| data.get_temp::<f32>(id))
        .unwrap_or(182.0);
    let bounds = Rect::from_min_size(start, vec2(ui.available_width(), remembered * amount));
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(id)
            .max_rect(bounds)
            .layout(Layout::top_down(Align::Min)),
    );
    child.set_clip_rect(bounds.intersect(ui.clip_rect()));
    content(&mut child);
    let height = child.min_rect().height();
    ui.data_mut(|data| data.insert_temp(id, height));
    ui.advance_cursor_after_rect(Rect::from_min_size(
        start,
        vec2(ui.available_width(), height * amount),
    ));
}
#[cfg(all(test, windows))]
#[test]
fn desktop_vpn_card_positions_survive_disconnect() {
    fn positions(host: Option<&str>, width: f32) -> [Pos2; 4] {
        let ctx = Context::default();
        let mut fonts = FontDefinitions::default();
        fonts.families.insert(FontFamily::Name("heading".into()), fonts.families[&FontFamily::Proportional].clone());
        ctx.set_fonts(fonts);
        let mut demo = Demo {
            connection: Default::default(), updater: Default::default(), migration: Default::default(), registry: Default::default(),
            pairing_form: Default::default(), infra_update: None, session: Session {address: "127.0.0.1:1".parse().unwrap(), token: String::new()},
            state: serde_json::json!({"scope":"vpn"}), config: None, export: None, android: false,
            palette: Palette::new(false), page: Page::Vpn, menu: false, route_protocol: "trust".into(),
            route: String::new(), manual: false, logo: None, notice: None, confirm: None,
            app_name: String::new(), app_permission: String::new(), rule_path: String::new(),
            rule_policy: String::new(), room_name: String::new(), room_visibility: String::new(),
            room_code: String::new(), verify: None, tray: None, leaving: false,
        };
        demo.connection.host = host.map(str::to_owned);
        demo.connection.protocol = "TrustTunnel".into();
        let output = ctx.run(RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 660.0))), ..Default::default()
        }, |ctx| { CentralPanel::default().show(ctx, |ui| demo.vpn(ui, false)); });
        ["Авто", "Настроить маршруты", "Подписка", "External Connection"].map(|label| {
            output.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == label => Some(t.pos), _ => None
            }).unwrap_or_else(|| panic!("missing {label}"))
        })
    }
    for width in [690.0, 900.0] {
        let connected = positions(Some("s2.cs2u.ru"), width);
        assert_eq!(connected, positions(None, width));
        assert_eq!(connected[2].y, connected[3].y);
    }
}
