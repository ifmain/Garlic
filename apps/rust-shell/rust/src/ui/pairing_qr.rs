use super::*;
use qrcode::{Color, QrCode};
use serde::Deserialize;
#[cfg(windows)]
use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};
use std::{
    sync::mpsc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
struct Payload {
    code: String,
    expires_at: u64,
}

fn image(code: &str) -> Result<ColorImage, &'static str> {
    let qr = QrCode::new(code.as_bytes()).map_err(|_| "Не удалось создать QR-код.")?;
    let size = qr.width() + 8;
    let mut image = ColorImage::filled([size, size], Color32::WHITE);
    for y in 0..qr.width() {
        for x in 0..qr.width() {
            if qr[(x, y)] == Color::Dark {
                image[(x + 4, y + 4)] = Color32::BLACK;
            }
        }
    }
    Ok(image)
}

#[cfg(windows)]
fn generate() -> Result<(Payload, ColorImage), &'static str> {
    let core = std::env::current_exe()
        .map_err(|_| "Не удалось найти Garlic.")?
        .with_file_name("garlic-internal-network.exe");
    let result = Command::new(core)
        .args(["subscription", "pair-code"])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "Не удалось запустить клиент Garlic.")?;
    if !result.status.success() {
        return Err("Не удалось создать код привязки.");
    }
    let payload: Payload =
        serde_json::from_slice(&result.stdout).map_err(|_| "Не удалось прочитать код.")?;
    let image = image(&payload.code)?;
    Ok((payload, image))
}

#[cfg(target_os = "android")]
fn generate(
    app: &winit::platform::android::activity::AndroidApp,
) -> Result<(Payload, ColorImage), &'static str> {
    let (code, expires_at) =
        android_proof(app, "garlic:pair:v1:", b"Garlic subscription pairing v1\0")?;
    let qr = image(&code)?;
    Ok((Payload { code, expires_at }, qr))
}

#[cfg(target_os = "android")]
pub(super) fn android_proof(
    app: &winit::platform::android::activity::AndroidApp,
    prefix: &str,
    domain: &[u8],
) -> Result<(String, u64), &'static str> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use ed25519_dalek::Signer;
    let key = super::android_identity::signing_key(app)?;
    let expires_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "Проверьте время на устройстве.")?
        .as_secs()
        + 90;
    let mut body = [0; 72];
    body[..32].copy_from_slice(key.verifying_key().as_bytes());
    getrandom::fill(&mut body[32..64]).map_err(|_| "Не удалось создать код.")?;
    use sha2::{Digest, Sha256};
    let name = super::android_identity::model_name(app);
    let digest = Sha256::new().chain_update(b"Garlic device name v1\0").chain_update(&body[..48]).chain_update(name.as_bytes()).finalize();
    body[48..64].copy_from_slice(&digest[..16]);
    body[64..].copy_from_slice(&expires_at.to_be_bytes());
    let signature = key.sign(&[domain, &body].concat());
    let encoded = URL_SAFE_NO_PAD.encode([body.as_slice(), &signature.to_bytes()].concat());
    Ok((format!("{prefix}{encoded}"), expires_at))
}

#[derive(Default)]
pub(super) struct PairingQr {
    receiver: Option<mpsc::Receiver<Result<(Payload, ColorImage), &'static str>>>,
    display: Option<(Payload, TextureHandle)>,
    message: Option<&'static str>,
}

impl PairingQr {
    #[cfg(windows)]
    pub(super) fn pending(&self) -> bool {
        self.receiver.is_some()
    }
    pub(super) fn start(
        &mut self,
        ctx: Context,
        #[cfg(target_os = "android")] app: winit::platform::android::activity::AndroidApp,
    ) {
        let (send, receive) = mpsc::channel();
        self.receiver = Some(receive);
        self.message = None;
        std::thread::spawn(move || {
            #[cfg(windows)]
            let result = generate();
            #[cfg(target_os = "android")]
            let result = generate(&app);
            let _ = send.send(result);
            ctx.request_repaint();
        });
    }
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        p: Palette,
        #[cfg(target_os = "android")] app: &winit::platform::android::activity::AndroidApp,
    ) {
        let ctx = ui.ctx().clone();
        if let Some(rx) = &self.receiver {
            match rx.try_recv() {
                Ok(Ok((payload, image))) => {
                    self.display = Some((
                        payload,
                        ctx.load_texture("device-pairing", image, TextureOptions::NEAREST),
                    ));
                    self.receiver = None;
                }
                Ok(Err(message)) => {
                    self.message = Some(message);
                    self.receiver = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.message = Some("Не удалось создать код.");
                    self.receiver = None;
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if self
            .display
            .as_ref()
            .is_some_and(|(p, _)| p.expires_at <= now)
        {
            self.display = None;
            self.message = Some("Срок действия кода истёк.");
        }
        if let Some((payload, texture)) = &self.display {
            let modules = texture.size()[0] as f32;
            let scale = (ui.available_width().min(300.0) / modules).floor().max(1.0);
            ui.image((texture.id(), Vec2::splat(modules * scale)));
            ui.label("Отсканируйте код на телефоне с подпиской.");
            ui.label(format!("Код действует ещё {} с", payload.expires_at - now));
            if button(ui, p, "Скопировать код", ButtonKind::Quiet).clicked() {
                #[cfg(windows)]
                ctx.copy_text(payload.code.clone());
                #[cfg(target_os = "android")]
                if super::android_ui::copy_text(app, &payload.code).is_err() {
                    self.message = Some("Не удалось скопировать код.");
                }
            }
            if let Some(message) = self.message {
                ui.label(message);
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        } else if self.receiver.is_some() {
            ui.spinner();
        } else {
            if let Some(message) = self.message {
                ui.label(message);
            }
            if button(ui, p, "Показать код для привязки", ButtonKind::Secondary).clicked()
            {
                self.start(
                    ctx,
                    #[cfg(target_os = "android")]
                    app.clone(),
                );
            }
        }
    }
}
