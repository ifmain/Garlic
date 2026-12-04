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
    #[serde(default)]
    body: Option<String>,
    assets: Vec<Asset>,
}
#[derive(Clone)]
struct Candidate {
    tag: String,
    asset: Asset,
    important: bool,
}

fn select(releases: Vec<Release>, previews: bool) -> Option<Candidate> {
    let candidates = releases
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
            let name = "Garlic-Alpha-Windows-x64.exe";
            if !r.assets.iter().any(|a| a.name == "Garlic-Alpha-Windows-x64.exe.sig" && a.size <= 8192) { return None; }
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
                    important: r.body.as_deref().unwrap_or("").lines().any(|l| l.trim() == "<!-- garlic:update-required -->"),
                },
            ))
        })
        .collect::<Vec<_>>();
    let important = candidates.iter().any(|(_, c)| c.important);
    let (_, mut latest) = candidates.into_iter().max_by_key(|(v, _)| *v)?;
    latest.important = important;
    Some(latest)
}

type Result<T> = std::result::Result<T, String>;
fn http(proxy: bool, download: bool) -> Result<Client> {
    let mut builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .user_agent("Garlic-Windows-Updater")
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(if download { 180 } else { 10 }));
    if proxy {
        builder = builder.proxy(reqwest::Proxy::https("http://127.0.0.1:10888").map_err(|e| e.to_string())?);
    }
    builder.build().map_err(|e| e.to_string())
}

fn get(url: &str, proxy_available: bool, download: bool) -> Result<reqwest::blocking::Response> {
    let request = |proxy| {
        http(proxy, download)?.get(url).send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())
    };
    if proxy_available {
        return request(true).or_else(|_| request(false));
    }
    request(false).map_err(|error| format!("GitHub недоступен. Подключите Garlic и повторите проверку. {error}"))
}
enum View {
    Idle,
    Current,
    Offer(Candidate),
    Saved(PathBuf),
    Ready(PathBuf, Vec<u8>, String, bool),
    Downloading(u64),
    Installing,
    Installed(PathBuf, String, bool),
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
    bytes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    directory: Option<PathBuf>,
    last: Option<std::time::Instant>,
    later: bool,
    proxy_available: bool,
    pub(super) restart: Option<(PathBuf, Option<bool>)>,
}
fn check(previews: bool, proxy_available: bool) -> Result<View> {
    let resp = get(INDEX, proxy_available, false)?;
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
fn download(c: Candidate, folder: PathBuf, progress: std::sync::Arc<std::sync::atomic::AtomicU64>, proxy_available: bool) -> Result<View> {
    let url = format!(
        "https://github.com/ifmain/Garlic/releases/download/{}/{}",
        c.tag, c.asset.name
    );
    let response = get(&url, proxy_available, true)?;
    let version = c.tag.trim_start_matches("alpha-").to_owned();
    let important = c.important;
    let sig_url = format!("{url}.sig");
    let View::Saved(path) = save_with_progress(c, &folder, response, |n| progress.store(n, std::sync::atomic::Ordering::Relaxed))? else { unreachable!() };
    let mut sig = Vec::new();
    get(&sig_url, proxy_available, false)?
        .take(8193).read_to_end(&mut sig).map_err(|e| e.to_string())?;
    if sig.is_empty() || sig.len() > 8192 { return Err("Не удалось проверить установщик.".into()); }
    Ok(View::Ready(path, sig, version, important))
}

fn install(path: PathBuf, sig: Vec<u8>, version: String, important: bool) -> Result<View> {
    use std::os::windows::{process::CommandExt, fs::OpenOptionsExt};
    // Keep the verified file immutable until the installer has exited.
    let _locked = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).map_err(|e| e.to_string())?;
    let script = r#"$ErrorActionPreference='Stop'
$r=[Security.Cryptography.RSA]::Create()
$r.FromXmlString($env:GARLIC_UPDATE_PUBLIC)
$b=[IO.File]::ReadAllBytes($env:GARLIC_UPDATE_EXE)
$s=[byte[]]$(for ($i=0;$i -lt $env:GARLIC_UPDATE_SIG.Length;$i+=2){[Convert]::ToByte($env:GARLIC_UPDATE_SIG.Substring($i,2),16)})
if (!$r.VerifyData($b,$s,[Security.Cryptography.HashAlgorithmName]::SHA256,[Security.Cryptography.RSASignaturePadding]::Pkcs1)) {exit 2}
if ([Diagnostics.FileVersionInfo]::GetVersionInfo($env:GARLIC_UPDATE_EXE).ProductVersion -cne $env:GARLIC_UPDATE_VERSION) {exit 3}
$p=Start-Process -FilePath $env:GARLIC_UPDATE_EXE -ArgumentList '--install-only' -Verb RunAs -Wait -PassThru
exit $p.ExitCode"#;
    let system = std::env::var_os("SystemRoot").ok_or("Недоступен системный каталог Windows")?;
    let result = std::process::Command::new(PathBuf::from(system).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
        .args(["-NoProfile","-NonInteractive","-Command",script])
        .env("GARLIC_UPDATE_PUBLIC", include_str!("../../../../windows/release-public.xml"))
        .env("GARLIC_UPDATE_EXE",&path).env("GARLIC_UPDATE_SIG",sig.iter().map(|b|format!("{b:02x}")).collect::<String>()).env("GARLIC_UPDATE_VERSION",&version)
        .creation_flags(0x08000000).output().map_err(|e| e.to_string())?;
    if !result.status.success() { return Err(format!("Установка не завершена ({}). {}",result.status,String::from_utf8_lossy(&result.stderr).lines().next().unwrap_or("Проверьте разрешение Windows."))); }
    let exe = PathBuf::from(std::env::var_os("ProgramFiles").ok_or("Недоступен каталог программ")?).join("Garlic Alpha").join(&version).join("Garlic.exe");
    if !exe.is_file() { return Err("Windows не подтвердила установку новой версии.".into()); }
    Ok(View::Installed(exe, version, important))
}

#[cfg(test)]
fn save_download(c: Candidate, folder: &Path, response: impl Read) -> Result<View> {
    save_with_progress(c,folder,response,|_| {})
}
fn save_with_progress(c: Candidate, folder: &Path, response: impl Read, progress: impl Fn(u64)) -> Result<View> {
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
        progress(total);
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
    pub(super) fn tick(&mut self, ctx: &Context, previews: bool, dir: Option<&Path>, proxy_available: bool) {
        if self.proxy_available != proxy_available { self.last = None; }
        self.proxy_available = proxy_available;
        if self.channel != Some(previews) && self.pending.is_none() {
            self.channel = Some(previews); self.last = None; self.view = View::Idle; self.later = false;
        }
        if let Some(recv) = &self.pending {
            match recv.try_recv() {
                Ok(result) => { self.view = result.unwrap_or_else(View::Error); self.pending = None; }
                Err(mpsc::TryRecvError::Disconnected) => { self.view = View::Error("Проверка прервана".into()); self.pending = None; }
                Err(mpsc::TryRecvError::Empty) => return,
            }
        }
        self.directory=dir.map(Path::to_owned);
        if matches!(self.view,View::Ready(..)|View::Offer(_)|View::Installed(..)) && self.last.is_some(){ return; }
        let interval = Duration::from_secs(3600);
        if !matches!(self.view, View::Installed(..)) && self.last.is_none_or(|t| t.elapsed() >= interval) {
            self.last = Some(std::time::Instant::now()); self.start(ctx, move || check(previews, proxy_available));
        }
        ctx.request_repaint_after(interval.saturating_sub(self.last.map_or(Duration::ZERO, |t| t.elapsed())).max(Duration::from_secs(1)));
    }
    pub(super) fn show(&mut self, ui: &mut Ui, p: Palette, _previews: bool, _folder: Option<&Path>) {
        let detail = match &self.view {
            View::Offer(_) | View::Ready(..) => {
                if button(ui,p,"Открыть обновление",ButtonKind::Primary).clicked(){self.later=false;}
                return;
            }
            View::Downloading(_) => "Скачиваем обновление…",
            View::Installing => "Устанавливаем обновление…",
            View::Installed(_,version,_) => {
                label(ui, format!("Garlic {version} установлен"), 17.0, p.text, true);
                if button(ui,p,"Перейти к перезапуску",ButtonKind::Primary).clicked() { self.later=false; }
                return;
            }
            View::Error(msg) => msg,
            _ if self.busy() => "Проверяем обновления…",
            _ => "Установлена актуальная версия",
        };
        label(ui, detail,14.0,p.muted,false);
        if !self.busy() && button(ui,p,"Проверить обновления",ButtonKind::Secondary).clicked() { self.last=None; ui.ctx().request_repaint(); }
    }
    pub(super) fn prompt(&mut self,ctx:&Context,p:Palette,connected:bool) -> Option<PathBuf> {
        if self.later {return None}
        let mut accept=false;
        if let View::Offer(c)=&self.view {
            let c=c.clone();
            Modal::new(Id::new("garlic-download")).frame(p.frame(false)).show(ctx,|ui|{
                label(ui,format!("Доступно обновление {}",c.tag.trim_start_matches("alpha-")),20.0,p.text,true);
                accept=button(ui,p,"Скачать",ButtonKind::Primary).clicked();
                if !c.important && button(ui,p,"Позже",ButtonKind::Quiet).clicked(){self.later=true;}
            });
            if accept {
                let Some(dir)=self.directory.as_ref() else {self.view=View::Error("Недоступен каталог обновлений".into());return None};
                let folder=dir.join("updates").join(&c.tag);
                self.bytes.store(0,std::sync::atomic::Ordering::Relaxed);
                let progress=self.bytes.clone();
                self.view=View::Downloading(c.asset.size);
                let proxy_available = self.proxy_available;
                self.start(ctx, move || download(c,folder,progress,proxy_available));
            }
            return None;
        }
        if let View::Downloading(total)=self.view {
            let amount = self.bytes.load(std::sync::atomic::Ordering::Relaxed).min(total);
            let fraction = amount as f32 / total.max(1) as f32;
            Modal::new(Id::new("garlic-progress"))
                .frame(p.frame(false).inner_margin(Margin::symmetric(16, 11)))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        label(ui, "Скачиваем обновление", 16.0, p.text, true);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            label(ui, format!("{:.0} %", fraction * 100.0), 13.0, p.muted, false);
                        });
                    });
                    ui.add_space(3.0);
                    let (track, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), Sense::hover());
                    ui.painter().rect_filled(track, 3, p.selected);
                    if amount > 0 {
                        let fill = Rect::from_min_size(track.min, vec2(track.width() * fraction, track.height()));
                        ui.painter().rect_filled(fill, 3, p.accent);
                    }
            });
            ctx.request_repaint_after(Duration::from_millis(100));
            return None;
        }
        if let View::Ready(_,_,v,important)=&self.view {
            Modal::new(Id::new("garlic-install")).frame(p.frame(false)).show(ctx,|ui|{
                label(ui,format!("Garlic {v} загружен"),20.0,p.text,true);
                accept=button(ui,p,"Установить",ButtonKind::Primary).clicked();
                if !important && button(ui,p,"Позже",ButtonKind::Quiet).clicked(){self.later=true;}
            });
            if accept {
                if let View::Ready(path,sig,v,important)=std::mem::replace(&mut self.view,View::Installing){
                    self.start(ctx,move || install(path,sig,v,important));
                }
            }
            return None;
        }
        let View::Installed(path,version,important)=&self.view else {return None};
        if self.later || self.restart.is_some() {return None}
        let mut restart=false;
        Modal::new(Id::new("garlic-update")).frame(p.frame(false)).show(ctx,|ui|{
            ui.set_max_width(320.0);
            label(ui,if *important {"Важное обновление установлено"} else {"Обновление установлено"},20.0,p.text,true);
            label(ui,format!("Garlic {} → {version}",env!("CARGO_PKG_VERSION")),14.0,p.muted,false);
            if connected { label(ui,"При перезапуске Garlic переподключит туннель.",14.0,p.muted,false); }
            ui.add_space(8.0);
            restart=button(ui,p,"Перезапустить",ButtonKind::Primary).clicked();
            if !important && button(ui,p,"Позже",ButtonKind::Quiet).clicked(){self.later=true;}
        });
        restart.then(|| path.clone())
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
            body: None,
            assets: vec![Asset {
                name: "Garlic-Alpha-Windows-x64.exe".into(),
                size: 1024,
                digest: Some(format!("sha256:{}", "ab".repeat(32))),
            }, Asset {name:"Garlic-Alpha-Windows-x64.exe.sig".into(),size:384,digest:None}],
        }
    }

    #[test]
    fn selects_newest_windows_installer_for_channel() {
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
    fn zip_only_is_skipped_and_required_update_follows_its_channel() {
        let mut zip=release("99.2.0",false);
        zip.assets[0].name="Garlic-99.2.0-alpha-Windows-x64.zip".into();
        assert!(select(vec![zip],true).is_none());
        let make=|| {
            let mut required=release("99.0.1",true);
            required.body=Some("<!-- garlic:update-required -->".into());
            vec![required, release("99.0.2", false)]
        };
        assert!(!select(make(),false).unwrap().important);
        assert!(select(make(),true).unwrap().important);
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
