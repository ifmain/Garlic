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
    pub(super) protocol: String,
    stopping: bool,
    pub(super) proxy_only: bool,
    pub(super) failed: bool,
    pub(super) authorization_required: bool,
    proxy_port_in_use: bool,
    failure_reason: Option<String>,
}

impl Connection {
    pub(super) fn status(&self) -> &'static str {
        if self.authorization_required {
            "Устройство не авторизовано"
        } else if self.stopping {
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
    pub(super) fn toggle(&mut self, proxy_only: bool, protocol: &str, country: &str, rules: &serde_json::Value) -> std::io::Result<()> {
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
        let mut command = Command::new(&path);
        command.env(garlic_client_logic::WINDOWS_LOCAL_PROXY_ENV, "1");
        command.env_remove("GARLIC_TAKEOVER_DEVICE");
        if let Some(directory) = std::env::var_os("LOCALAPPDATA") {
            use garlic_client_logic::diagnostics;
            command.env(diagnostics::PATH_ENV, std::path::PathBuf::from(directory).join("Garlic Demo").join(diagnostics::FILE))
                .env(diagnostics::VERSION_ENV, env!("CARGO_PKG_VERSION"));
        }
        if has_application_routes(proxy_only, rules) {
            command.env("GARLIC_PROXY_APP_RULES", rules.to_string());
        } else {
            command.env_remove("GARLIC_PROXY_APP_RULES");
        }
        if let Some(dir) = path.parent() { command.current_dir(dir); }
        if protocol == "garlic" {
            command.args(["garlic-desktop", if proxy_only { "proxy" } else { "system" }, country]);
            self.protocol = "Garlic".into();
        } else if protocol == "dev" {
            command.args(["trusttunnel", if proxy_only { "dev-proxy" } else { "dev" }]);
            self.protocol = "Dev Connection".into();
        } else if protocol == "trust" {
            match country {
                "auto" => (),
                "de" => { command.env("GARLIC_STORAGE_URLS", "https://s1.cs2u.ru:8443,https://s2.cs2u.ru:8443"); }
                "nl" => { command.env("GARLIC_STORAGE_URLS", "https://212.34.147.227:8443,https://s3.cs2u.ru:8443"); }
                "ru" => (),
                _ => return Err(std::io::Error::other("Неизвестная страна маршрута.")),
            }
            command.args(["trusttunnel", if proxy_only { "native-proxy" } else { "native" }]);
            if country == "ru" { command.arg("ru"); }
            self.protocol = "TrustTunnel".into();
        } else {
            return Err(std::io::Error::other("Неизвестный протокол подключения."));
        }
        let mut child = command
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
        self.proxy_only = proxy_only;
        self.proxy_port_in_use = false;
        self.failed = false;
        self.authorization_required = false;
        self.failure_reason = None;
        self.child = Some(child);
        Ok(())
    }
    pub(super) fn poll(&mut self) -> Option<String> {
        if let Some(rx) = &self.updates {
            loop {
                match rx.try_recv() {
                    Ok(line) => {
                        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
                            if event["state"] == "error" && event["code"] == "proxy_port_in_use" {
                                self.proxy_port_in_use = true;
                            }
                            if !self.stopping && event["state"] == "error" && event["code"] == "device_not_authorized" {
                                self.authorization_required = true;
                                self.host = None;
                            }
                            if !self.stopping && event["state"] == "error" {
                                let message = match event["code"].as_str() {
                                    Some("device_in_use") => Some("Сервер отклонил сессию устройства. Повторите подключение."),
                                    Some("device_limit_reached") => Some("Достигнут лимит привязанных устройств подписки."),
                                    Some("no_eligible_route") => Some("TrustTunnel не нашёл доступный маршрут. Подробности в журнале."),
                                    Some("wintun" | "permission") => Some("Windows не смогла создать сетевой адаптер."),
                                    _ => None,
                                };
                                if let Some(message) = message {
                                    self.failure_reason = Some(message.into());
                                }
                            }
                            if !self.stopping && event["state"] == "ready" {
                                if event["route"] == "personal-https-reserve" {
                                    self.protocol = "Резерв HTTPS".into();
                                }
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
        self.failed = failed;
        self.stopping = false;
        (failed && !self.authorization_required).then(|| if self.proxy_port_in_use {
            format!("Локальный прокси не запустился. Адрес {} уже занят.", garlic_client_logic::WINDOWS_LOCAL_PROXY)
        } else if let Some(reason) = self.failure_reason.take() {
            reason
        } else {
            "Не удалось подключиться. Подробности в журнале.".into()
        })
    }
}

pub(super) fn install_reserve(file: &std::path::Path) -> std::io::Result<String> {
    let output = Command::new(std::env::current_exe()?.with_file_name("garlic-internal-network.exe"))
        .args(["trusttunnel", "dev-install"]).arg(file).creation_flags(0x08000000).output()?;
    if !output.status.success() {
        return Err(std::io::Error::other("Не удалось установить резерв. Проверьте профиль и привязку компьютера к подписке."));
    }
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    reply["origin"].as_str().map(str::to_owned).ok_or_else(|| std::io::Error::other("Ядро не подтвердило установку профиля."))
}

pub(super) fn has_application_routes(proxy_only: bool, rules: &serde_json::Value) -> bool {
    proxy_only && rules.as_object().is_some_and(|rules| rules.values().any(|rule| rule == "vpn"))
}

pub(super) fn elevate_for_adapter(proxy_only: bool) -> std::io::Result<bool> {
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
    let mode = if proxy_only { "--connect-proxy" } else { "--connect-system" };
    let args = wide(&format!("--wait-for-instance {mode}"));
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            wide("runas").as_ptr(),
            exe.as_ptr(),
            args.as_ptr(),
            ptr::null(),
            1,
        )
    };
    if result as isize <= 32 {
        return Err(std::io::Error::other(
            "Для применения сетевых маршрутов Garlic требуются права администратора.",
        ));
    }
    Ok(true)
}
