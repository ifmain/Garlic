use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{
        EnumWindows, GetPropW, IsIconic, IsWindowVisible, SetForegroundWindow, SetPropW,
        ShowWindowAsync, SW_RESTORE,
    },
};

fn property(config: &Path) -> Vec<u16> {
    let profile = config.to_string_lossy().to_lowercase();
    format!("Garlic.MainWindow.{:x}", Sha256::digest(profile.as_bytes()))
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

/// The lock is shared by installed and portable builds using the same profile.
pub fn acquire(config: &Path, handoff: bool) -> io::Result<Option<File>> {
    std::fs::create_dir_all(config)?;
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(config.join("desktop-instance.lock"))?;
    let deadline = Instant::now() + Duration::from_secs(if handoff { 20 } else { 6 });
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) => {}
        }
        if !handoff && restore(config) {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other("Окно уже открытого Garlic пока не отвечает."));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) fn register(window: &impl HasWindowHandle, config: &Path) -> io::Result<()> {
    let handle = window.window_handle().map_err(io::Error::other)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(io::Error::other("Недоступен дескриптор окна Garlic."));
    };
    let ok = unsafe { SetPropW(handle.hwnd.get() as HWND, property(config).as_ptr(), 1 as _) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn restore(config: &Path) -> bool {
    struct Search {
        property: Vec<u16>,
        found: bool,
    }
    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> i32 {
        let search = unsafe { &mut *(data as *mut Search) };
        if unsafe { GetPropW(window, search.property.as_ptr()) }.is_null() {
            return 1;
        }
        unsafe {
            if IsWindowVisible(window) == 0 || IsIconic(window) != 0 {
                ShowWindowAsync(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
        }
        search.found = true;
        0
    }
    let mut search = Search { property: property(config), found: false };
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    search.found
}
