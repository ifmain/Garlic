use super::*;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent, menu,
};
use windows_sys::Win32::UI::Controls::Dialogs::*;

pub(super) struct Tray {
    _icon: TrayIcon,
    open: menu::MenuId,
    quit: menu::MenuId,
}

impl Tray {
    pub(super) fn new(image: ColorImage) -> Result<Self, Box<dyn std::error::Error>> {
        let rgba = image.as_raw().to_vec();
        let icon = Icon::from_rgba(rgba, image.width() as u32, image.height() as u32)?;
        let open = menu::MenuItem::new("Открыть Garlic", true, None);
        let quit = menu::MenuItem::new("Выйти", true, None);
        let items = menu::Menu::new();
        items.append_items(&[&open, &quit])?;
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Garlic Demo")
            .with_menu(Box::new(items))
            .with_menu_on_left_click(false)
            .build()?;
        Ok(Self {
            _icon: tray,
            open: open.id().clone(),
            quit: quit.id().clone(),
        })
    }
}

impl Demo {
    pub(super) fn tray_events(&mut self, ctx: &Context) {
        let Some(tray) = &self.tray else { return };
        for event in menu::MenuEvent::receiver().try_iter() {
            if event.id == tray.quit {
                self.leaving = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else if event.id == tray.open {
                restore(ctx);
            }
        }
        for event in TrayIconEvent::receiver().try_iter() {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                restore(ctx);
            }
        }
        if !self.leaving
            && self.flag("tray")
            && ctx.input(|input| input.viewport().close_requested())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        // The window must also handle tray events while hidden and drawing no frames.
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

fn restore(ctx: &Context) {
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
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

pub(super) fn save_log(directory: &Path) -> Option<PathBuf> {
    file_dialog(
        true,
        directory,
        "garlic-demo-log.txt",
        "Текстовый файл (*.txt)\0*.txt\0\0",
        "txt",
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
