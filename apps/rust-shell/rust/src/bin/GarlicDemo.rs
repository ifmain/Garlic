#![cfg_attr(windows, windows_subsystem = "windows")]

use garlic_demo::{manager::Session, ui};
use std::io::{self, BufRead, BufReader};
use std::process::{Command, Stdio};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [command] if command == "--register-beta-shortcut" => {
            garlic_demo::windows_install::prepare()?;
            return Ok(());
        }
        [command, versions @ ..] if command == "--remove-old-installations" => {
            std::process::exit(garlic_demo::windows_install::remove_old_installations(versions));
        }
        _ => {}
    }
    let result = run();
    #[cfg(windows)]
    if let Err(error) = &result {
        report_startup_error(error.as_ref());
    }
    result
}

#[cfg(windows)]
fn report_startup_error(error: &dyn std::error::Error) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    let message = format!("Не удалось открыть Garlic.\n{error}");
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        let config = std::path::PathBuf::from(base).join("Garlic Demo");
        if std::fs::create_dir_all(&config).is_ok() {
            let _ = std::fs::write(config.join("startup-error.log"),
                format!("Garlic {}\n{message}\n", env!("CARGO_PKG_VERSION")));
        }
    }
    let body: Vec<_> = message.encode_utf16().chain([0]).collect();
    let title: Vec<_> = "Garlic Beta".encode_utf16().chain([0]).collect();
    unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_ICONERROR); }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let manager = std::env::current_exe()?.with_file_name("GarlicManager.exe");
    let mut process = Command::new(&manager)
        .current_dir(manager.parent().ok_or_else(|| io::Error::other("Путь к GarlicManager недоступен"))?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut startup = String::new();
    BufReader::new(process.stdout.take().unwrap()).read_line(&mut startup)?;
    let (address, token) = startup
        .trim()
        .split_once(' ')
        .ok_or_else(|| {
            let code = process.try_wait().ok().flatten().map(|state| state.to_string());
            io::Error::other(match code {
                Some(code) => format!("Служба GarlicManager завершилась при запуске ({code})"),
                None => "Служба GarlicManager не подтвердила запуск".into(),
            })
        })?;
    let session = Session {
        address: address.parse()?,
        token: token.into(),
    };
    let user = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from);
    let config = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .map(|p| p.join("Garlic Demo"));
    let export = user.map(|p| p.join("Downloads"));
    let args: Vec<_> = std::env::args_os().collect();
    let verify = args
        .windows(2)
        .find(|pair| pair[0] == "--verify-ui")
        .map(|pair| pair[1].clone().into());
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([930.0, 740.0])
            .with_min_inner_size([450.0, 460.0]),
        ..Default::default()
    };
    let result = ui::run(session, options, config, export, verify, false);
    drop(process.stdin.take());
    let _ = process.wait();
    result.map_err(Into::into)
}
