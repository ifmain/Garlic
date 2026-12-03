use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Default)]
pub(super) struct Connection {
    child: Option<Child>,
    updates: Option<Receiver<String>>,
    pub(super) host: Option<String>,
    stopping: bool,
}

impl Connection {
    pub(super) fn status(&self) -> &'static str {
        if self.stopping {
            "Отключение…"
        } else if self.host.is_some() {
            "Подключено"
        } else if self.child.is_some() {
            "Подключение…"
        } else {
            "Не подключено"
        }
    }
    pub(super) fn running(&self) -> bool {
        self.child.is_some()
    }
    pub(super) fn toggle(&mut self, proxy_only: bool) -> std::io::Result<()> {
        #[cfg(debug_assertions)]
        if let Some(path)=std::env::var_os("GARLIC_UI_TRACE") {
            if let Ok(mut log)=std::fs::OpenOptions::new().append(true).create(true).open(path) {
                let _=writeln!(log,"toggle running={}",self.running());
            }
        }
        if let Some(child) = self.child.as_mut() {
            if let Some(mut input) = child.stdin.take() {
                let _ = input.write_all(b"stop\n");
            }
            self.host = None;
            self.stopping = true;
            return Ok(());
        }
        let path = std::env::current_exe()?.with_file_name("garlic-internal-network.exe");
        let mut child = Command::new(path)
            .args([
                "trusttunnel",
                if proxy_only {
                    "desktop-proxy"
                } else {
                    "desktop"
                },
            ])
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let output = child.stdout.take().unwrap();
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        self.updates = Some(recv);
        self.child = Some(child);
        Ok(())
    }
    pub(super) fn poll(&mut self) -> Option<String> {
        if let Some(rx) = &self.updates {
            loop {
                match rx.try_recv() {
                    Ok(line) => {
                        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
                            if !self.stopping && event["state"] == "ready" {
                                self.host = event["host"].as_str().map(str::to_owned);
                            }
                        }
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            }
        }
        let status = self.child.as_mut()?.try_wait().ok()??;
        self.child = None;
        self.host = None;
        self.updates = None;
        let failed = !self.stopping && !status.success();
        self.stopping = false;
        failed.then(||"Не удалось подключиться. Проверьте подписку, доступ к выходу и права на создание сетевого адаптера.".into())
    }
}

pub(super) fn elevate_for_adapter() -> std::io::Result<bool> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
    if unsafe { IsUserAnAdmin() } != 0 {
        return Ok(false);
    }
    let exe: Vec<u16> = std::env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            wide("runas").as_ptr(),
            exe.as_ptr(),
            wide("--connect-system").as_ptr(),
            ptr::null(),
            1,
        )
    };
    if result as isize <= 32 {
        return Err(std::io::Error::other(
            "Windows не разрешила создание сетевого адаптера.",
        ));
    }
    Ok(true)
}
