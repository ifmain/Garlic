use super::*;
use std::sync::mpsc::{self, Receiver, TryRecvError};

type Task = Receiver<Result<Option<String>, String>>;

#[derive(Default)]
pub(super) struct Migration {
    pending: Option<Task>,
    older: Option<String>,
    error: Option<String>,
    ignored: Option<PathBuf>,
}

impl Migration {
    pub(super) fn start(ctx: &Context, config: Option<&std::path::Path>) -> Self {
        let ignored = config.map(|dir| dir.join("retained-installation"));
        let pending = Some(Self::worker(ctx, crate::windows_install::prepare));
        Self {
            pending,
            ignored,
            ..Self::default()
        }
    }

    fn worker(
        ctx: &Context,
        action: impl FnOnce() -> std::io::Result<Option<String>> + Send + 'static,
    ) -> Task {
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(action().map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
        receive
    }

    pub(super) fn showing(&self) -> bool {
        self.older.is_some()
    }

    pub(super) fn prompt(&mut self, ctx: &Context, p: Palette) -> Option<String> {
        if let Some(task) = &self.pending {
            match task.try_recv() {
                Ok(Ok(version)) => {
                    let ignored = self
                        .ignored
                        .as_ref()
                        .and_then(|path| std::fs::read_to_string(path).ok());
                    self.older = version.filter(|version| Some(version) != ignored.as_ref());
                    self.error = None;
                }
                Ok(Err(error)) => self.error = Some(error),
                Err(TryRecvError::Disconnected) => self.error = Some("Операция прервана.".into()),
                Err(TryRecvError::Empty) => return None,
            }
            self.pending = None;
        }
        let Some(version) = self.older.clone() else {
            return self.error.take();
        };
        Modal::new(Id::new("garlic-beta-migration")).frame(p.frame(false)).show(ctx, |ui| {
            ui.set_max_width(360.0);
            label(ui, format!("Удалить Garlic {version}?"), 20.0, p.text, true);
            label(ui, "Garlic Beta готов к работе. Можно удалить старые файлы программы и ярлыки этой версии. Профиль, ключи и пользовательские файлы сохранятся.", 14.0, p.muted, false);
            if let Some(error) = &self.error {
                label(ui, error, 14.0, p.text, false);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if button(ui, p, "Оставить", ButtonKind::Secondary).clicked() {
                    if let Some(path) = &self.ignored {
                        if let Some(parent) = path.parent() { let _ = std::fs::create_dir_all(parent); }
                        let _ = std::fs::write(path, &version);
                    }
                    self.older = None;
                }
                if button(ui, p, "Удалить", ButtonKind::Quiet).clicked() {
                    self.pending = Some(Self::worker(ctx, move || {
                        crate::windows_install::clean(&version)?;
                        Ok(None)
                    }));
                }
            });
        });
        None
    }
}
