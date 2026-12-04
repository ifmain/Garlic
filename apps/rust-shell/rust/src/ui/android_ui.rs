use super::*;
use jni::JavaVM;
use jni::objects::{JObject, JValue};
use ndk::configuration::UiModeNight;

impl Demo {
    pub(super) fn android_update_banner(&self, ui: &mut Ui) {
        use std::time::{Duration, Instant};

        let id = Id::new("android-update-banner");
        let interval = Duration::from_secs(1);
        ui.ctx().request_repaint_after(interval);
        let cached = ui.data_mut(|data| data.get_temp::<(Instant, String)>(id));
        let text = match cached {
            Some((read_at, text)) if read_at.elapsed() < interval => text,
            _ => {
                let text = self.vpn_activity(|env, activity| {
                    let value = env.call_method(activity, "updateBanner", "()Ljava/lang/String;", &[])?.l()?;
                    let text: String = env.get_string(&jni::objects::JString::from(value))?.into();
                    Ok(text)
                }).unwrap_or_default();
                ui.data_mut(|data| data.insert_temp(id, (Instant::now(), text.clone())));
                text
            }
        };
        if text.is_empty() {
            return;
        }
        let p = self.palette;
        p.frame(true).show(ui, |ui| {
            ui.set_width(ui.available_width());
            label(ui, text, 14.0, p.text, true);
            if button(ui, p, "Подробнее", ButtonKind::Secondary).clicked() {
                let _ = self.vpn_activity(|env, activity| env.call_method(activity, "openUpdates", "()V", &[])?.v());
            }
        });
        ui.add_space(8.0);
    }

    pub(super) fn android_theme(&self) -> ThemePreference {
        if self.android_app.config().ui_mode_night() == UiModeNight::Yes {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        }
    }

    pub(super) fn share_log(&mut self) {
        if self.vpn_activity(|env, activity| {
            env.call_method(activity, "shareVpnJournal", "()V", &[])?.v()
        }).is_err() {
            self.notice = Some("Не удалось открыть отправку журнала.".into());
        }
    }

    pub(super) fn clear_vpn_log(&mut self) {
        if !self.vpn_activity(|env, activity| {
            env.call_method(activity, "clearVpnJournal", "()Z", &[])?.z()
        }).unwrap_or(false) {
            self.notice = Some("Не удалось очистить журнал подключения.".into());
        }
    }

}

pub(super) fn copy_text(
    app: &winit::platform::android::activity::AndroidApp,
    text: &str,
) -> jni::errors::Result<()> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast())? };
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let mut env = vm.attach_current_thread()?;
    let result = env.with_local_frame(12, |env| {
        let service_name = env.new_string("clipboard")?;
        let clipboard = env
            .call_method(
                &activity,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[JValue::Object(&service_name)],
            )?
            .l()?;
        let caption = env.new_string("Garlic")?;
        let body = env.new_string(text)?;
        let clip = env
            .call_static_method(
                "android/content/ClipData",
                "newPlainText",
                "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;",
                &[JValue::Object(&caption), JValue::Object(&body)],
            )?
            .l()?;
        env.call_method(
            clipboard,
            "setPrimaryClip",
            "(Landroid/content/ClipData;)V",
            &[JValue::Object(&clip)],
        )?;
        Ok(())
    });
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result
}

impl Demo {
    pub(super) fn vpn_activity<T>(&self, call: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<T>) -> jni::errors::Result<T> {
        let vm = unsafe {JavaVM::from_raw(self.android_app.vm_as_ptr().cast())?};
        let activity = unsafe {JObject::from_raw(self.android_app.activity_as_ptr().cast())};
        let mut env=vm.attach_current_thread()?;
        env.with_local_frame(8,|env|call(env,&activity))
    }
    pub(super) fn mobile_status(&self) -> i32 {
        self.vpn_activity(|env,a|env.call_method(a,"tunnelStatus","()I",&[])?.i()).unwrap_or(-1)
    }
    pub(super) fn reenter_android_subscription(&mut self) {
        let _ = self.vpn_activity(|env, activity| {
            env.call_method(activity, "acknowledgeAuthorization", "()V", &[])?.v()
        });
        self.mobile_login.reenter();
        self.registry = registry::RegistryView::Idle;
        self.navigate(Page::Subscription);
    }

    pub(super) fn clipboard_text(&self) -> Option<String> {
        self.vpn_activity(|env, activity| {
            let value = env.call_method(activity, "clipboardText", "()Ljava/lang/String;", &[])?.l()?;
            if value.is_null() { return Ok(None); }
            let text: String = env.get_string(&jni::objects::JString::from(value))?.into();
            Ok(Some(text))
        }).ok().flatten()
    }
    pub(super) fn toggle_mobile(&mut self, takeover: bool) -> bool {
        let status=self.mobile_status();
        let result=if status>0 {
            self.vpn_activity(|env,a| env.call_method(a,"disconnectTunnel","()V",&[])?.v())
        } else if let Some((origin,key))=self.mobile_login.session.as_ref().and_then(|s|s.tunnel_login()){
            let origin = origin.trim_end_matches('/');
            let fleet = matches!(origin, "https://s1.cs2u.ru:8443" | "https://s2.cs2u.ru:8443" |
                "https://s3.cs2u.ru:8443" | "https://212.34.147.227:8443" | "https://t1.cs2u.ru:8443" |
                "https://t2.cs2u.ru:8443" | "https://w3.cs2u.ru:8443" | "https://194.87.111.169:8443" |
                "https://80.64.31.193:8443");
            if self.route_protocol != "dev" && self.manual && !fleet {
                self.notice = Some("Для этой подписки доступен автоматический маршрут её сервера.".into());
                return false;
            }
            if self.route_protocol == "dev" && !self.android_reserve_files().is_ok_and(|dir|
                garlic_internal_network::AndroidReserveApproval::is_installed(&dir)) {
                self.navigate(Page::External);
                self.notice = Some("Для Dev Connection добавьте подписанный резерв этого устройства.".into());
                return false;
            }
            let garlic = self.route_protocol == "garlic";
            let russian_login = matches!(origin, "https://t1.cs2u.ru:8443" | "https://t2.cs2u.ru:8443" |
                "https://w3.cs2u.ru:8443" | "https://194.87.111.169:8443" | "https://80.64.31.193:8443");
            let (origin, mode) = match (self.manual, self.route.as_str(), garlic) {
                _ if self.route_protocol == "dev" => (origin, "dev"),
                (true, "ru", false) => ("https://s1.cs2u.ru:8443", "trust-ru"),
                (true, "ru", true) => ("https://t1.cs2u.ru:8443", "garlic-ru"),
                (true, "de", _) => ("https://s1.cs2u.ru:8443", self.route_protocol.as_str()),
                (true, "nl", _) => ("https://212.34.147.227:8443", self.route_protocol.as_str()),
                (false, _, true) if russian_login => (origin, "garlic-ru"),
                (false, _, false) if russian_login => ("https://s1.cs2u.ru:8443", "trust"),
                _ => (origin, self.route_protocol.as_str()),
            };
            let cached = self.config.as_ref().and_then(|dir| std::fs::read(dir.join("node-maintenance.json")).ok());
            let nodes = cached.as_deref().and_then(|data| serde_json::from_slice::<Vec<String>>(data).ok()).unwrap_or_default();
            let alternate;
            let origin = if mode == "trust" && !garlic_internal_network::maintenance::origin_available(origin, &nodes) {
                alternate = super::android_registry::available_exit(self.config.as_deref(), key, &nodes,
                    self.manual.then_some(self.route.as_str()));
                match alternate.as_deref() {
                    Some(url) => url,
                    None => {
                        self.notice = Some("Узел на обслуживании. Для этого маршрута нет другого доступного выхода с сохранённым входом.".into());
                        return false;
                    }
                }
            } else { origin };
            self.vpn_activity(|env,a|{
                let origin=env.new_string(origin)?;
                let key=env.new_string(key)?;
                let mode=env.new_string(if takeover { format!("takeover-{mode}") } else { mode.to_owned() })?;
                env.call_method(a,"connectTunnel","(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
                    &[JValue::Object(&origin),JValue::Object(&key),JValue::Object(&mode)])?.v()
            })
        } else {
            self.navigate(Page::Subscription);
            return false
        };
        if result.is_err(){self.notice=Some("Не удалось открыть службу подключения Android.".into());}
        result.is_ok()
    }
}
