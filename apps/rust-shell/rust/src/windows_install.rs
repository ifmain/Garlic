use std::{
    fs::{self, OpenOptions},
    io,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

const EXE: &str = "Garlic.exe";
const FILES: &[&str] = &[
    EXE,
    "GarlicManager.exe",
    "garlic-internal-network.exe",
    "garlic-snapshot-reader.exe",
    "wintun.dll",
    "vcruntime140.dll",
];
const LICENSES: &[&str] = &[
    "Device-Stack-NOTICE.txt",
    "Ipstack.txt",
    "Traffic-Profile.txt",
    "Tun2proxy.txt",
    "Wintun.txt",
];

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "папка установки Garlic не подтверждена",
    )
}

fn parts(version: &str) -> Option<[u16; 3]> {
    let v: [u16; 3] = version
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()?;
    (version == format!("{}.{}.{}", v[0], v[1], v[2])).then_some(v)
}

fn root() -> io::Result<PathBuf> {
    use windows_sys::Win32::UI::Shell::SHGetFolderPathW;
    let mut buffer = [0; 260];
    let result = unsafe {
        SHGetFolderPathW(
            std::ptr::null_mut(),
            0x26,
            std::ptr::null_mut(),
            0,
            buffer.as_mut_ptr(),
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    let len = buffer.iter().position(|&x| x == 0).ok_or_else(invalid)?;
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])).join("Garlic Alpha"))
}

fn current(root: &Path) -> io::Result<PathBuf> {
    let expected = root.join(env!("CARGO_PKG_VERSION")).join(EXE);
    if fs::canonicalize(std::env::current_exe()?)? != fs::canonicalize(&expected)? {
        return Err(invalid());
    }
    Ok(expected)
}

fn real_child(path: &Path, is_dir: bool) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_attributes() & 0x400 != 0
        || (if is_dir {
            !meta.is_dir()
        } else {
            !meta.is_file()
        })
    {
        return Err(invalid());
    }
    Ok(())
}

fn older_dir(root: &Path, version: &str) -> io::Result<PathBuf> {
    let number = parts(version).ok_or_else(invalid)?;
    if number < [0, 9, 33] || number >= parts(env!("CARGO_PKG_VERSION")).unwrap() {
        return Err(invalid());
    }
    real_child(root, true)?;
    let dir = root.join(version);
    real_child(&dir, true)?;
    if fs::canonicalize(&dir)? != fs::canonicalize(root)?.join(version) {
        return Err(invalid());
    }
    Ok(dir)
}

fn powershell(script: &str) -> io::Result<Command> {
    let system = std::env::var_os("SystemRoot").ok_or_else(invalid)?;
    let mut cmd =
        Command::new(PathBuf::from(system).join("System32/WindowsPowerShell/v1.0/powershell.exe"));
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(0x08000000);
    Ok(cmd)
}

pub fn prepare() -> io::Result<Option<String>> {
    let root = root()?;
    let executable = match current(&root) {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    let code = r#"$ErrorActionPreference='Stop'
$shell=New-Object -ComObject WScript.Shell
$path=Join-Path ([Environment]::GetFolderPath('Programs')) 'Garlic Beta.lnk'
$link=$shell.CreateShortcut($path)
$previous=$link.TargetPath
if ($previous -and (Test-Path -LiteralPath $previous -PathType Leaf)) {
  $parent=Split-Path $previous -Parent
  if ((Split-Path $parent -Parent) -eq $env:GARLIC_BETA_ROOT -and (Split-Path $parent -Leaf) -match '^\d+\.\d+\.\d+$' -and [version](Split-Path $parent -Leaf) -gt [version]$env:GARLIC_BETA_VERSION) {exit 0}
}
$link.TargetPath=$env:GARLIC_BETA_EXE
$link.WorkingDirectory=Split-Path $env:GARLIC_BETA_EXE -Parent
$link.Description='Garlic Beta'
$link.Save()"#;
    let status = powershell(code)?
        .env("GARLIC_BETA_EXE", executable)
        .env("GARLIC_BETA_ROOT", &root)
        .env("GARLIC_BETA_VERSION", env!("CARGO_PKG_VERSION"))
        .status()?;
    if !status.success() {
        return Err(io::Error::other("не удалось создать ярлык Garlic Beta"));
    }
    let previous = fs::read_dir(&root)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let version = entry.file_name().into_string().ok()?;
            let dir = older_dir(&root, &version).ok()?;
            FILES[..3]
                .iter()
                .all(|file| real_child(&dir.join(file), false).is_ok())
                .then(|| (parts(&version).unwrap(), version))
        })
        .max()
        .map(|(_, version)| version);
    Ok(previous)
}

pub(crate) fn clean(version: &str) -> io::Result<()> {
    let root = root()?;
    let executable = current(&root)?;
    let old_exe = older_dir(&root, version)?.join(EXE);
    let code = r#"$ErrorActionPreference='Stop'
try {
 $result=Start-Process -FilePath $env:GARLIC_BETA_EXE -ArgumentList @('--remove-old-installation',$env:GARLIC_BETA_OLD) -Verb RunAs -Wait -PassThru
} catch {exit 5}
if ($result.ExitCode -ne 0) {exit $result.ExitCode}
$shell=New-Object -ComObject WScript.Shell
foreach ($folder in @([Environment]::GetFolderPath('Programs'),[Environment]::GetFolderPath('DesktopDirectory'))) {
 foreach ($name in @('Garlic.lnk','Garlic Alpha.lnk')) {
  $path=Join-Path $folder $name
  if ((Test-Path -LiteralPath $path -PathType Leaf) -and $shell.CreateShortcut($path).TargetPath -eq $env:GARLIC_BETA_OLD_EXE) {
   Remove-Item -LiteralPath $path -Force
  }
 }
}"#;
    let exit = powershell(code)?
        .env("GARLIC_BETA_EXE", executable)
        .env("GARLIC_BETA_OLD", version)
        .env("GARLIC_BETA_OLD_EXE", old_exe)
        .status()?;
    match exit.code() {
        Some(0) => Ok(()),
        Some(3) => Err(io::Error::other(
            "закройте предыдущую версию Garlic и повторите",
        )),
        Some(5) => Err(io::Error::other("Windows не подтвердила удаление")),
        _ => Err(io::Error::other("не удалось удалить старые файлы Garlic")),
    }
}

/// Runs only after the user approves cleanup and Windows grants elevation.
pub fn remove_old_installation(version: &str) -> i32 {
    let checked = (|| {
        let root = root()?;
        current(&root)?;
        older_dir(&root, version)
    })();
    let Ok(dir) = checked else { return 2 };
    match remove_known_files(&dir) {
        Ok(()) => 0,
        Err(err)
            if err
                .raw_os_error()
                .is_some_and(|code| matches!(code, 32 | 33)) =>
        {
            3
        }
        Err(_) => 4,
    }
}

fn remove_known_files(dir: &Path) -> io::Result<()> {
    let licenses = dir.join("licenses");
    let mut paths: Vec<_> = FILES.iter().map(|name| dir.join(name)).collect();
    if real_child(&licenses, true).is_ok() {
        paths.extend(LICENSES.iter().map(|name| licenses.join(name)));
    }
    paths.retain(|path| real_child(path, false).is_ok());
    // Refuse to start deleting while an older app or any of its modules is in use.
    for path in &paths {
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)?;
    }
    for path in paths {
        fs::remove_file(path)?;
    }
    for folder in [&licenses, dir] {
        if real_child(folder, true).is_ok() {
            match fs::remove_dir(folder) {
                Ok(()) => (),
                Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => (),
                Err(err) => return Err(err),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_binary_keeps_previous_installation_intact() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join(EXE), b"program").unwrap();
        let manager = dir.join("GarlicManager.exe");
        fs::write(&manager, b"manager").unwrap();
        let _running = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(manager)
            .unwrap();
        assert_eq!(
            remove_known_files(dir).unwrap_err().raw_os_error(),
            Some(32)
        );
        assert!(dir.join(EXE).is_file());
    }

    #[test]
    fn cleanup_preserves_unrecognized_files_in_the_installation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("0.9.37");
        fs::create_dir_all(dir.join("licenses")).unwrap();
        fs::write(dir.join(EXE), b"package").unwrap();
        fs::write(dir.join("licenses/Wintun.txt"), b"license").unwrap();
        fs::write(dir.join("custom.txt"), b"user").unwrap();
        fs::write(dir.join("licenses/custom.txt"), b"user").unwrap();
        remove_known_files(&dir).unwrap();
        assert!(!dir.join(EXE).exists());
        assert!(!dir.join("licenses/Wintun.txt").exists());
        assert_eq!(fs::read(dir.join("custom.txt")).unwrap(), b"user");
        assert_eq!(fs::read(dir.join("licenses/custom.txt")).unwrap(), b"user");
    }
}
