#![windows_subsystem = "windows"]
use std::{env, fs, io, path::Path, path::PathBuf, process::Command};

const VERSION: &str = env!("GARLIC_INSTALL_VERSION");
const FILES: &[(&str, &[u8])] = include!(env!("GARLIC_INSTALL_FILES"));

fn program_files() -> io::Result<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetFolderPathW(hwnd: usize, csidl: i32, token: usize, flags: u32, dest: *mut u16) -> i32;
    }
    let mut buffer = [0u16; 260];
    // CSIDL_PROGRAM_FILES uses the same system folder as the original 64-bit updater.
    let result = unsafe { SHGetFolderPathW(0, 0x26, 0, 0, buffer.as_mut_ptr()) };
    if result < 0 { return Err(io::Error::from_raw_os_error(result)); }
    let len = buffer.iter().position(|&x| x == 0).unwrap_or(buffer.len());
    Ok(PathBuf::from(OsString::from_wide(&buffer[..len])))
}

fn verify(folder: &Path) -> io::Result<()> {
    for &(relative, bytes) in FILES {
        if fs::read(folder.join(relative))? != bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, relative));
        }
    }
    Ok(())
}

fn install() -> io::Result<()> {
    let root = program_files()?.join("Garlic Alpha");
    let dest = root.join(VERSION);
    fs::create_dir_all(&root)?;
    if dest.exists() {
        verify(&dest)?;
    } else {
        let stage = root.join(format!(".install-{}-{}", VERSION, std::process::id()));
        fs::create_dir(&stage)?;
        let result = (|| {
            for &(relative, bytes) in FILES {
                let path = stage.join(relative);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, bytes)?;
            }
            match fs::rename(&stage, &dest) {
                Ok(()) => Ok(()),
                Err(_) if dest.is_dir() => verify(&dest),
                Err(err) => Err(err),
            }
        })();
        if stage.exists() { fs::remove_dir_all(&stage)?; }
        result?;
    }
    let app = dest.join("Garlic.exe");
    // Install-only updates also register the Beta shortcut. The running app
    // retries this in the current user's profile on its first normal launch.
    let _ = Command::new(&app).arg("--register-beta-shortcut").current_dir(&dest).status();
    if !env::args_os().skip(1).any(|arg| arg == "--install-only") {
        Command::new(&app).current_dir(dest).spawn()?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let result = install();
    if let Err(error) = &result {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBoxW(owner: *mut std::ffi::c_void, text: *const u16, title: *const u16, flags: u32) -> i32;
        }
        let body: Vec<_> = format!("Не удалось установить Garlic.\n{error}").encode_utf16().chain([0]).collect();
        let title: Vec<_> = "Garlic Beta".encode_utf16().chain([0]).collect();
        unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), 0x10); }
    }
    result
}
