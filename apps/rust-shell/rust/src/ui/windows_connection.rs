use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone)]
struct Request {
    proxy_only: bool,
    protocol: String,
    country: String,
    rules: serde_json::Value,
}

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
    request: Option<Request>,
    retry_at: Option<Instant>,
    retry_count: u32,
    ready_at: Option<Instant>,
    failure_code: Option<String>,
}

impl Connection {
    pub(super) fn status(&self) -> &'static str {
        if self.authorization_required {
            "Устройство не авторизовано"
        } else if self.stopping {
            "Отключение…"
        } else if self.host.is_some() {
            "Подключено"
        } else if self.request.is_some() && self.retry_count > 0 {
            "Переподключение…"
        } else if self.child.is_some() {
            "Подключение…"
        } else {
            "Не подключено"
        }
    }
    pub(super) fn running(&self) -> bool {
        self.child.is_some() || self.request.is_some()
    }
    pub(super) fn toggle(&mut self, proxy_only: bool, protocol: &str, country: &str, rules: &serde_json::Value) -> std::io::Result<()> {
        #[cfg(debug_assertions)]
        if let Some(path)=std::env::var_os("GARLIC_UI_TRACE") {
            if let Ok(mut log)=std::fs::OpenOptions::new().append(true).create(true).open(path) {
                let _=writeln!(log,"toggle running={}",self.running());
            }
        }
        if self.running() {
            self.request = None;
            self.retry_at = None;
            if let Some(child) = self.child.as_mut() {
                if let Some(mut input) = child.stdin.take() {
                    let _ = input.write_all(b"stop\n");
                }
                self.stopping = true;
            }
            self.host = None;
            return Ok(());
        }
        let request = Request { proxy_only, protocol: protocol.into(), country: country.into(), rules: rules.clone() };
        self.retry_count = 0;
        self.start(&request)?;
        self.request = Some(request);
        Ok(())
    }

    fn start(&mut self, request: &Request) -> std::io::Result<()> {
        let proxy_only = request.proxy_only;
        let protocol = request.protocol.as_str();
        let country = request.country.as_str();
        let path = std::env::current_exe()?.with_file_name("garlic-internal-network.exe");
        let mut command = Command::new(&path);
        command.env(garlic_client_logic::WINDOWS_LOCAL_PROXY_ENV, "1");
        command.env_remove("GARLIC_TAKEOVER_DEVICE");
        command.env_remove("GARLIC_RECONNECT_ATTEMPT");
        if self.retry_count > 0 {
            command.env("GARLIC_RECONNECT_ATTEMPT", self.retry_count.to_string());
        }
        if let Some(directory) = std::env::var_os("LOCALAPPDATA") {
            use garlic_client_logic::diagnostics;
            command.env(diagnostics::PATH_ENV, std::path::PathBuf::from(directory).join("Garlic Demo").join(diagnostics::FILE))
                .env(diagnostics::VERSION_ENV, env!("CARGO_PKG_VERSION"));
        }
        if has_application_routes(proxy_only, &request.rules) {
            command.env("GARLIC_PROXY_APP_RULES", request.rules.to_string());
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
        self.failed = false;
        self.authorization_required = false;
        self.failure_code = None;
        self.ready_at = None;
        self.child = Some(child);
        Ok(())
    }
    fn read_updates(&mut self) {
        let mut closed = false;
        if let Some(rx) = &self.updates {
            loop {
                match rx.try_recv() {
                    Ok(line) => {
                        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
                            if !self.stopping && event["state"] == "error" && event["code"] == "device_not_authorized" {
                                self.authorization_required = true;
                                self.host = None;
                            }
                            if !self.stopping && event["state"] == "error" {
                                if let Some(code) = event["code"].as_str() {
                                    if self.failure_code.as_deref().is_none_or(garlic_client_logic::reconnect_allowed) {
                                        self.failure_code = Some(code.into());
                                    }
                                }
                            }
                            if !self.stopping && event["state"] == "ready" {
                                if event["route"] == "personal-https-reserve" {
                                    self.protocol = "Резерв HTTPS".into();
                                }
                                self.host = event["host"].as_str().map(str::to_owned);
                                self.ready_at = Some(Instant::now());
                            }
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => { closed = true; break; }
                }
            }
        }
        if closed { self.updates = None; }
    }

    pub(super) fn poll(&mut self) -> Option<String> {
        if let Some(retry_at) = self.retry_at {
            if Instant::now() >= retry_at {
                self.retry_at = None;
                let request = self.request.clone()?;
                if let Err(error) = self.start(&request) {
                    self.request = None;
                    self.failed = true;
                    return Some(error.to_string());
                }
            }
            return None;
        }
        self.read_updates();
        let status = self.child.as_mut()?.try_wait().ok()??;
        self.read_updates();
        // The reader can receive the final authorization error after the process exits.
        if self.updates.is_some() { return None; }
        self.child = None;
        self.host = None;
        if std::mem::take(&mut self.stopping) || status.success() {
            self.request = None;
            return None;
        }
        if self.request.is_none() {
            return None;
        }
        let code = self.failure_code.take().unwrap_or_default();
        if garlic_client_logic::reconnect_allowed(&code) {
            if self.ready_at.is_some_and(|at| at.elapsed() >= Duration::from_secs(30)) { self.retry_count = 0; }
            self.retry_at = Some(Instant::now() + garlic_client_logic::reconnect_delay(self.retry_count));
            self.retry_count = self.retry_count.saturating_add(1);
            return None;
        }
        self.request = None;
        self.failed = true;
        match code.as_str() {
            "device_not_authorized" => None,
            "device_limit_reached" => Some("Достигнут лимит привязанных устройств подписки.".into()),
            "unauthorized" | "forbidden" | "missing_session" => Some("Сервер отклонил вход. Проверьте подписку.".into()),
            "subscription_expired" => Some("Срок подписки истёк.".into()),
            "wintun" | "permission" => Some("Windows не смогла создать сетевой адаптер.".into()),
            "tls_certificate" => Some("Не удалось проверить сертификат VPN-сервера.".into()),
            "proxy_port_in_use" => Some(format!("Локальный прокси не запустился. Адрес {} уже занят.", garlic_client_logic::WINDOWS_LOCAL_PROXY)),
            _ => Some("Не удалось подключиться. Подробности в журнале.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished_worker(code: &str, success: bool) -> Connection {
        let arg = if success { "--list" } else { "--garlic-fixture-failed" };
        let child = Command::new(std::env::current_exe().unwrap()).arg(arg)
            .stdout(Stdio::null()).stderr(Stdio::null())
            .creation_flags(0x08000000).spawn().unwrap();
        let (send, receive) = mpsc::channel();
        send.send(serde_json::json!({"state":"error","code":code}).to_string()).unwrap();
        drop(send);
        let mut connection = Connection {
            child: Some(child),
            request: Some(Request { proxy_only: true, protocol: "trust".into(),
                country: "auto".into(), rules: serde_json::Value::Null }),
            updates: Some(receive),
            ..Default::default()
        };
        let actual = connection.child.as_mut().unwrap().wait().unwrap();
        assert_eq!(actual.success(), success);
        connection
    }

    #[test]
    fn expired_device_session_retries_and_can_be_cancelled() {
        let mut connection = finished_worker("device_in_use", false);
        assert!(connection.poll().is_none());
        assert!(connection.retry_at.is_some());
        assert!(connection.running());
        connection.toggle(true, "", "", &serde_json::Value::Null).unwrap();
        assert!(connection.retry_at.is_none());
        assert!(!connection.running());
    }

    #[test]
    fn revocation_and_clean_stop_do_not_restart() {
        let mut denied = finished_worker("device_not_authorized", false);
        denied.poll();
        assert!(denied.authorization_required);
        assert!(!denied.running());
        let mut stopped = finished_worker("", true);
        stopped.poll();
        assert!(!stopped.running());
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
