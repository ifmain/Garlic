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
        [command, version] if command == "--remove-old-installation" => {
            std::process::exit(garlic_demo::windows_install::remove_old_installation(version));
        }
        _ => {}
    }
    let manager = std::env::current_exe()?.with_file_name("GarlicManager.exe");
    let mut process = Command::new(manager)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut startup = String::new();
    BufReader::new(process.stdout.take().unwrap()).read_line(&mut startup)?;
    let (address, token) = startup
        .trim()
        .split_once(' ')
        .ok_or_else(|| io::Error::other("Manager startup failed"))?;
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
