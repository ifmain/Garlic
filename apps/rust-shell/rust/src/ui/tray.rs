use super::*;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SetForegroundWindow, SW_RESTORE};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent, menu,
};
use windows_sys::Win32::UI::Controls::Dialogs::*;

pub(super) struct Tray {
    _icon: TrayIcon,
    quit_requested: Arc<AtomicBool>,
}

impl Tray {
    pub(super) fn new(image: ColorImage, cc: &eframe::CreationContext<'_>) -> Result<Self, Box<dyn std::error::Error>> {
        let rgba = image.as_raw().to_vec();
        let icon = Icon::from_rgba(rgba, image.width() as u32, image.height() as u32)?;
        let open = menu::MenuItem::new("Открыть Garlic", true, None);
        let quit = menu::MenuItem::new("Выйти", true, None);
        let items = menu::Menu::new();
        items.append_items(&[&open, &quit])?;
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Garlic Beta")
            .with_menu(Box::new(items))
            .with_menu_on_left_click(false)
            .build()?;
        let RawWindowHandle::Win32(handle) = cc.window_handle()?.as_raw() else {
            return Err("Missing Windows handle".into());
        };
        let hwnd = handle.hwnd.get();
        let ctx = cc.egui_ctx.clone();
        let wake = move || {
            // Hidden windows receive no paint callbacks. Restore from the native event.
            unsafe {
                ShowWindow(hwnd as _, SW_RESTORE);
                SetForegroundWindow(hwnd as _);
            }
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.request_repaint();
        };
        let click = wake.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if matches!(event, TrayIconEvent::Click {
                button: MouseButton::Left, button_state: MouseButtonState::Up, ..
            }) { click(); }
        }));
        let quit_requested = Arc::new(AtomicBool::new(false));
        let quit_flag = quit_requested.clone();
        let quit_id = quit.id().clone();
        let open_id = open.id().clone();
        menu::MenuEvent::set_event_handler(Some(move |event: menu::MenuEvent| {
            if event.id == quit_id {
                quit_flag.store(true, Ordering::Release);
                wake();
            } else if event.id == open_id {
                wake();
            }
        }));
        Ok(Self { _icon: tray, quit_requested })
    }
}

impl Demo {
    pub(super) fn tray_events(&mut self, ctx: &Context) {
        let Some(tray) = &self.tray else { return };
        if tray.quit_requested.swap(false, Ordering::Acquire) {
            self.leaving = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if !self.leaving
            && self.flag("tray")
            && ctx.input(|input| input.viewport().close_requested())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
    }
}

pub(super) fn choose_exe() -> Option<String> {
    file_dialog(
        false,
        Path::new(""),
        "",
        "Приложения (*.exe)\0*.exe\0\0",
        "",
    )
    .map(|file| file.to_string_lossy().into_owned())
}

pub(super) fn choose_reserve() -> Option<PathBuf> {
    file_dialog(false, Path::new(""), "", "Профиль резерва (*.json)\0*.json\0\0", "json")
}

pub(super) fn save_log(directory: &Path) -> Option<PathBuf> {
    file_dialog(
        true,
        directory,
        "garlic-journal.jsonl",
        "JSON Lines (*.jsonl)\0*.jsonl\0\0",
        "jsonl",
    )
}

fn file_dialog(
    save: bool,
    directory: &Path,
    name: &str,
    filter: &str,
    extension: &str,
) -> Option<PathBuf> {
    let mut file = vec![0_u16; 32_768];
    for (slot, value) in file.iter_mut().zip(name.encode_utf16()) {
        *slot = value;
    }
    let folder: Vec<_> = directory.as_os_str().encode_wide().chain([0]).collect();
    let filter: Vec<_> = filter.encode_utf16().collect();
    let extension: Vec<_> = extension.encode_utf16().chain([0]).collect();
    let mut request = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrInitialDir: folder.as_ptr(),
        lpstrDefExt: extension.as_ptr(),
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if save {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    // All pointers reference UTF-16 buffers kept alive until the dialog closes.
    let accepted = unsafe {
        if save {
            GetSaveFileNameW(&mut request)
        } else {
            GetOpenFileNameW(&mut request)
        }
    };
    let end = file.iter().position(|&character| character == 0)?;
    (accepted != 0).then(|| std::ffi::OsString::from_wide(&file[..end]).into())
}
