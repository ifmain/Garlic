use super::{screens::{framed, section}, *};
use garlic_internal_network::AndroidReserveApproval;
use jni::objects::{JByteArray, JString, JValue};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub(super) struct ReserveUi {
    serial: i32,
    requested: Option<(i32, String)>,
    preview: Option<(String, AndroidReserveApproval)>,
}

impl ReserveUi {
    pub(super) fn cancel(&mut self) {
        self.requested = None;
        self.preview = None;
    }
}

impl Demo {
    pub(super) fn android_reserve_files(&self) -> jni::errors::Result<PathBuf> {
        self.vpn_activity(|env, activity| {
            let dir = env.call_method(activity, "getFilesDir", "()Ljava/io/File;", &[])?.l()?;
            let path = JString::from(env.call_method(&dir, "getAbsolutePath", "()Ljava/lang/String;", &[])?.l()?);
            let path: String = env.get_string(&path)?.into();
            Ok(PathBuf::from(path))
        })
    }

    pub(super) fn android_reserve_settings(&mut self, ui: &mut Ui) {
        let primary = self.mobile_login.session.as_ref().and_then(|s| s.tunnel_login())
            .map(|(origin, _)| origin.to_owned());
        if self.reserve_ui.preview.as_ref().is_some_and(|(origin, _)| Some(origin) != primary.as_ref()) {
            self.reserve_ui.cancel();
        }
        if let Some((token, origin)) = self.reserve_ui.requested.clone() {
            if Some(&origin) != primary.as_ref() {
                self.reserve_ui.cancel();
            } else {
                let picked: jni::errors::Result<Option<Vec<u8>>> = self.vpn_activity(|env, activity| {
                    let bytes = env.call_method(activity, "takeReserveApproval", "(I)[B", &[JValue::Int(token)])?.l()?;
                    if bytes.is_null() { return Ok(None); }
                    let bytes = JByteArray::from(bytes);
                    if !(1..=24 * 1024).contains(&env.get_array_length(&bytes)?) {
                        return Ok(Some(Vec::new()));
                    }
                    Ok(Some(env.convert_byte_array(&bytes)?))
                });
                match picked {
                    Ok(None) => ui.ctx().request_repaint_after(Duration::from_millis(200)),
                    Ok(Some(bytes)) => {
                        self.reserve_ui.requested = None;
                        if bytes.is_empty() {
                            self.notice = Some("Файл не выбран или не удалось его прочитать.".into());
                        } else if let Ok(approval) = AndroidReserveApproval::preview(bytes, &origin) {
                            self.reserve_ui.preview = Some((origin, approval));
                        } else {
                            self.notice = Some("Резерв не принят: проверьте подпись, основной сервер и срок действия.".into());
                        }
                    }
                    Err(_) => {
                        self.reserve_ui.requested = None;
                        self.notice = Some("Не удалось прочитать файл резерва.".into());
                    }
                }
            }
        }

        let p = self.palette;
        let files = self.android_reserve_files().ok();
        ui.add_space(8.0);
        framed(ui, p, false, 0.0, |ui| {
            section(ui, p, "Резерв HTTPS");
            label(ui, "Выберите Dev Connection, чтобы использовать резерв вручную. TrustTunnel может перейти на него при обрыве связи.", 13.0, p.muted, false);
            let can_pick = primary.is_some() && files.is_some() && self.reserve_ui.requested.is_none() && self.reserve_ui.preview.is_none();
            if ui.add_enabled_ui(can_pick, |ui| button(ui, p, "Выбрать подписанный файл", ButtonKind::Secondary)).inner.clicked() {
                if let Some(origin) = &primary {
                    self.reserve_ui.serial = self.reserve_ui.serial.checked_add(1).unwrap_or(1);
                    let token = self.reserve_ui.serial;
                    match self.vpn_activity(|env, activity| {
                        env.call_method(activity, "pickReserveApproval", "(I)V", &[JValue::Int(token)])?.v()
                    }) {
                        Ok(()) => {
                            self.reserve_ui.requested = Some((token, origin.clone()));
                            ui.ctx().request_repaint_after(Duration::from_millis(200));
                        }
                        Err(_) => self.notice = Some("Не удалось открыть выбор файла.".into()),
                    }
                }
            }
            if let Some((_, approval)) = &self.reserve_ui.preview {
                label(ui, &format!("Основной: {}", approval.ordinary_origin()), 13.0, p.text, false);
                label(ui, &format!("Резерв: {}", approval.reserve_origin()), 13.0, p.text, false);
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                let minutes = approval.expires_at().saturating_sub(now).div_ceil(60);
                label(ui, &format!("Действует ещё: {} ч {} мин.", minutes / 60, minutes % 60), 13.0, p.muted, false);
                if button(ui, p, "Разрешить этот резерв", ButtonKind::Primary).clicked() {
                    let staged = self.reserve_ui.preview.take();
                    let saved = match (staged, &files, &primary) {
                        (Some((origin, approval)), Some(files), Some(current)) if &origin == current => approval.install(files, current).is_ok(),
                        _ => false,
                    };
                    self.notice = Some(if saved {
                        "Резерв разрешён. Он станет доступен при следующем подключении."
                    } else {
                        "Не удалось разрешить резерв. Проверьте выбранный сервер и срок действия."
                    }.into());
                }
                if button(ui, p, "Не разрешать", ButtonKind::Secondary).clicked() {
                    self.reserve_ui.preview = None;
                }
            }
            if let Some(files) = &files {
                if AndroidReserveApproval::is_installed(files)
                    && button(ui, p, "Удалить разрешение резерва", ButtonKind::Secondary).clicked()
                {
                    self.reserve_ui.cancel();
                    self.notice = Some(if AndroidReserveApproval::withdraw(files).is_ok() {
                        "Разрешение удалено. Резерв больше не используется."
                    } else {
                        "Не удалось удалить разрешение резерва."
                    }.into());
                }
            }
        });
    }
}
