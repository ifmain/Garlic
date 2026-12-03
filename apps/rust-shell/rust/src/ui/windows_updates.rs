use super::*;
use reqwest::blocking::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    time::Duration,
};

const INDEX: &str = "https://api.github.com/repos/ifmain/Garlic/releases?per_page=50";
fn version_parts(value: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = value
        .split('.')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    parts.try_into().ok()
}
const MAX_ARCHIVE: u64 = 256 << 20;

#[derive(Clone, Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}
#[derive(Clone)]
struct Candidate {
    tag: String,
    asset: Asset,
}

fn select(releases: Vec<Release>, previews: bool) -> Option<Candidate> {
    releases
        .into_iter()
        .filter(|r| !r.draft && (previews || !r.prerelease))
        .filter_map(|r| {
            let version = r.tag_name.strip_prefix("alpha-")?;
            let parts = version_parts(version)?;
            if parts <= version_parts(env!("CARGO_PKG_VERSION"))?
                || version != format!("{}.{}.{}", parts[0], parts[1], parts[2])
            {
                return None;
            }
            let name = format!("Garlic-{version}-alpha-Windows-x64.zip");
            let asset = r.assets.into_iter().find(|a| {
                a.name == name
                    && (1..=MAX_ARCHIVE).contains(&a.size)
                    && a.digest
                        .as_deref()
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .is_some_and(|d| d.len() == 64 && d.bytes().all(|c| c.is_ascii_hexdigit()))
            })?;
            Some((
                parts,
                Candidate {
                    tag: r.tag_name,
                    asset,
                },
            ))
        })
        .max_by_key(|(parts, _)| *parts)
        .map(|(_, candidate)| candidate)
}

type Result<T> = std::result::Result<T, String>;
fn http() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .user_agent("Garlic-Windows-Updater")
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())
}
enum View {
    Idle,
    Current,
    Offer(Candidate),
    Saved(PathBuf),
    Error(String),
}
impl Default for View {
    fn default() -> Self {
        Self::Idle
    }
}
#[derive(Default)]
pub(super) struct Updater {
    view: View,
    pending: Option<mpsc::Receiver<Result<View>>>,
    channel: Option<bool>,
}
fn check(previews: bool) -> Result<View> {
    let resp = http()?
        .get(INDEX)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    resp.take((4 << 20) + 1)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    if raw.len() > (4 << 20) {
        return Err("Слишком большой каталог релизов".into());
    }
    let rows = serde_json::from_slice(&raw).map_err(|_| "Неверный формат каталога релизов")?;
    Ok(select(rows, previews).map_or(View::Current, View::Offer))
}
fn download(c: Candidate, folder: PathBuf) -> Result<View> {
    let url = format!(
        "https://github.com/ifmain/Garlic/releases/download/{}/{}",
        c.tag, c.asset.name
    );
    let response = http()?
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    save_download(c, &folder, response)
}

fn save_download(c: Candidate, folder: &Path, response: impl Read) -> Result<View> {
    let mut response = response.take(c.asset.size + 1);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(&folder).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = response.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > c.asset.size {
            return Err("Размер загрузки отличается".into());
        }
        tmp.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        hash.update(&buf[..n]);
    }
    let digest = format!("sha256:{:x}", hash.finalize());
    if total != c.asset.size
        || !c
            .asset
            .digest
            .is_some_and(|d| d.eq_ignore_ascii_case(&digest))
    {
        return Err("Не совпали размер или SHA-256 архива".into());
    }
    let path = folder.join(c.asset.name);
    if let Err(failure) = tmp.persist_noclobber(&path) {
        if failure.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(failure.error.to_string());
        }
        let existing = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        let mut existing_hash = Sha256::new();
        let size = std::io::copy(&mut existing.take(c.asset.size + 1), &mut existing_hash)
            .map_err(|e| e.to_string())?;
        if size != total || format!("sha256:{:x}", existing_hash.finalize()) != digest {
            return Err("В папке загрузок уже есть другой файл с таким именем.".into());
        }
    }
    Ok(View::Saved(path))
}
impl Updater {
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    fn start(&mut self, ctx: &Context, task: impl FnOnce() -> Result<View> + Send + 'static) {
        let (send, recv) = mpsc::channel();
        let ctx = ctx.clone();
        self.pending = Some(recv);
        std::thread::spawn(move || {
            let _ = send.send(task());
            ctx.request_repaint();
        });
    }
    pub(super) fn show(&mut self, ui: &mut Ui, p: Palette, previews: bool, folder: Option<&Path>) {
        if self.channel != Some(previews) {
            self.channel = Some(previews);
            if self.pending.is_none() {
                self.view = View::Idle;
            }
        }
        if let Some(recv) = &self.pending {
            match recv.try_recv() {
                Ok(result) => {
                    self.view = result.unwrap_or_else(View::Error);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.view = View::Error("Проверка прервана".into());
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.spinner();
                    return;
                }
            }
        }
        match &self.view {
            View::Offer(c) => {
                if button(
                    ui,
                    p,
                    &format!("Скачать {}", c.asset.name),
                    ButtonKind::Primary,
                )
                .clicked()
                {
                    let c = c.clone();
                    if let Some(dir) = folder {
                        let dir = dir.to_owned();
                        self.start(ui.ctx(), move || download(c, dir));
                    } else {
                        self.view = View::Error("Не удалось определить папку загрузок".into());
                    }
                }
            }
            View::Current => {
                label(
                    ui,
                    "Для этого канала новых сборок Windows нет.",
                    14.0,
                    p.muted,
                    false,
                );
            }
            View::Saved(path) => {
                label(
                    ui,
                    format!("Сохранено в {}", path.display()),
                    14.0,
                    p.text,
                    false,
                );
            }
            View::Error(msg) => {
                label(ui, msg, 14.0, p.text, false);
            }
            View::Idle => {}
        }
        if button(ui, p, "Проверить обновления", ButtonKind::Secondary).clicked()
        {
            self.start(ui.ctx(), move || check(previews));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str, prerelease: bool) -> Release {
        Release {
            tag_name: format!("alpha-{version}"),
            draft: false,
            prerelease,
            assets: vec![Asset {
                name: format!("Garlic-{version}-alpha-Windows-x64.zip"),
                size: 1024,
                digest: Some(format!("sha256:{}", "ab".repeat(32))),
            }],
        }
    }

    #[test]
    fn selects_newest_windows_archive_for_channel() {
        let releases = || {
            let mut android = release("99.2.0", false);
            android.assets[0].name = "garlic-alpha.apk".into();
            let mut draft = release("99.3.0", false);
            draft.draft = true;
            vec![
                release("99.0.10", true),
                android,
                draft,
                release("99.0.2", false),
            ]
        };
        assert_eq!(select(releases(), true).unwrap().tag, "alpha-99.0.10");
        assert_eq!(select(releases(), false).unwrap().tag, "alpha-99.0.2");
        assert!(select(vec![release(env!("CARGO_PKG_VERSION"), true)], true).is_none());
    }
    #[test]
    fn download_checks_bytes_before_exposing_an_update() {
        let directory = tempfile::tempdir().unwrap();
        let data = b"candidate archive";
        let bytes = data.as_slice();
        let mut candidate = select(vec![release("99.0.1", true)], true).unwrap();
        candidate.asset.size = bytes.len() as u64;
        candidate.asset.digest = Some(format!("sha256:{:x}", Sha256::digest(bytes)));
        let file = directory.path().join(&candidate.asset.name);
        for bad in [&bytes[1..], b"candidate archivE".as_slice(), b"candidate archive!".as_slice()] {
            assert!(save_download(candidate.clone(), directory.path(), bad).is_err());
            assert!(!file.exists());
        }
        for _ in 0..2 {
            assert!(matches!(save_download(candidate.clone(), directory.path(), bytes), Ok(View::Saved(path)) if path == file));
        }
        std::fs::write(&file, b"existing file").unwrap();
        assert!(save_download(candidate, directory.path(), bytes).is_err());
        assert_eq!(std::fs::read(file).unwrap(), b"existing file");
    }

}
