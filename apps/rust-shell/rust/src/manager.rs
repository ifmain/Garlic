use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type Fields = BTreeMap<String, String>;
const LIMIT: usize = 16_384;
const TIMEOUT: Duration = Duration::from_secs(2);
const ROOM_LIMIT: usize = 5;

fn room_invite() -> Result<String, &'static str> {
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "Не удалось создать код приглашения")?;
    let mut n = u128::from_be_bytes(bytes);
    let mut digits = [b'1'; 22];
    for digit in digits.iter_mut().rev() {
        *digit = ALPHABET[(n % 58) as usize];
        n /= 58;
    }
    let encoded = std::str::from_utf8(&digits).unwrap();
    Ok(format!("LAN-{}-{}-{}-{}", &encoded[..6], &encoded[6..12], &encoded[12..17], &encoded[17..]))
}

pub fn routes() -> Value {
    json!([
        [
            "garlic",
            "Garlic",
            "GEX4",
            [
                ["DE1", "Германия 1", 46],
                ["DE2", "Германия 2", 51],
                ["NL1", "Амстердам", 58]
            ]
        ],
        [
            "trust",
            "TrustTunnel",
            "Из подписки",
            [["DE2", "Германия 2", 55], ["NL1", "Амстердам", 60]]
        ],
        [
            "dev",
            "Dev Connection",
            "Из подписки",
            [["NL1", "Амстердам", 67], ["DE2", "Германия 2", 0]]
        ]
    ])
}

pub struct State {
    android: bool,
    data: Value,
    rooms: BTreeMap<String, (String, String)>,
    memberships: Vec<String>,
    journal: VecDeque<(u64, String)>,
    device_sequence: usize,
    #[cfg(windows)]
    rules_path: Option<std::path::PathBuf>,
    #[cfg(windows)]
    scope_path: Option<std::path::PathBuf>,
}

impl State {
    pub fn new(android: bool) -> Self {
        let phone = json!([
            "phone",
            if android {
                "Этот телефон"
            } else {
                "Телефон"
            },
            "Android"
        ]);
        let pc = json!([
            "windows",
            if android {
                "Компьютер"
            } else {
                "Этот компьютер"
            },
            "Windows"
        ]);
        let (local, other) = if android { (phone, pc) } else { (pc, phone) };
        let mut state = Self {
            android,
            data: json!({
                "connected":false, "profile":"personal", "engine":"garlic", "server":"DE1",
                "mode":"auto", "signedOut":false, "reserve":true, "scope":"vpn",
                "statistics":true, "tray":true, "channel":"stable", "theme":"auto", "routes":routes(),
                "autoResume":true, "devices":{"personal":[local,other], "work":[local]},
                "rules":{}, "subnet":"auto", "roomCode":"", "roomLimit":ROOM_LIMIT, "apps":{}
            }),
            rooms: BTreeMap::new(),
            memberships: Vec::new(),
            journal: VecDeque::new(),
            device_sequence: 0,
            #[cfg(windows)]
            rules_path: None,
            #[cfg(windows)]
            scope_path: None,
        };
        state.record("Запуск менеджера");
        state
    }

    #[cfg(windows)]
    pub fn desktop() -> io::Result<Self> {
        let config = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| io::Error::other("LOCALAPPDATA is unavailable"))?
            .join("Garlic Demo");
        std::fs::create_dir_all(&config)?;
        let path = config.join("application-rules.json");
        let mut state = Self::new(false);
        match garlic_state::read::<BTreeMap<String, String>>(&path) {
            Ok(rules) => state.data["rules"] = json!(rules),
            Err(error) if error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::NotFound) => (),
            Err(error) => return Err(io::Error::other(error)),
        }
        state.rules_path = Some(path);
        let scope = config.join("connection-scope.json");
        match garlic_state::read::<String>(&scope) {
            Ok(saved) if matches!(saved.as_str(), "vpn" | "proxy") => state.data["scope"] = json!(saved),
            Err(error) if error.downcast_ref::<io::Error>().is_some_and(|error| error.kind() == io::ErrorKind::NotFound) => {
                let legacy = if let Some(profile) = std::env::var_os("GARLIC_CLIENT_CONFIG") {
                    vec![std::path::PathBuf::from(profile).with_file_name("client.ui-mode.txt")]
                } else {
                    let appdata = std::env::var_os("APPDATA").map(std::path::PathBuf::from);
                    appdata.map_or_else(Vec::new, |path| {
                        vec![path.join("Garlic Alpha/client.ui-mode.txt"), path.join("Garlic/client.ui-mode.txt")]
                    })
                };
                let selected = legacy.iter().find_map(|path| {
                    match std::fs::read_to_string(path).ok()?.trim() {
                        "proxy" => Some("proxy"),
                        "vpn" => Some("vpn"),
                        _ => None,
                    }
                });
                if let Some(selected) = selected {
                    state.data["scope"] = json!(selected);
                    garlic_state::save(&scope, &selected).map_err(io::Error::other)?;
                }
            }
            _ => (),
        }
        state.scope_path = Some(scope);
        Ok(state)
    }

    pub fn set_theme(&mut self, theme: &str) {
        if ["auto", "light", "dark"].contains(&theme) {
            self.data["theme"] = json!(theme);
        }
    }

    pub fn snapshot(&self) -> Value {
        let mut data = self.data.clone();
        #[cfg(windows)]
        if let Some(rules) = self.rules_path.as_ref().and_then(|path| garlic_state::read::<BTreeMap<String, String>>(path).ok()) {
            data["rules"] = json!(rules);
        }
        data["journal"] = json!(self.journal);
        data["cleared"] = json!(self.journal.is_empty());
        data["publicRooms"] = json!(
            self.rooms
                .iter()
                .filter(|(_, (_, v))| v == "public")
                .map(|(code, (name, _))| [code, name])
                .collect::<Vec<_>>()
        );
        data["joinedRooms"] = json!(
            self.memberships
                .iter()
                .map(|code| {
                    let (name, visibility) = &self.rooms[code];
                    [code, name, visibility]
                })
                .collect::<Vec<_>>()
        );
        let room = self.rooms.get(data["roomCode"].as_str().unwrap_or(""));
        data["roomName"] = json!(room.map(|(n, _)| n.as_str()).unwrap_or(""));
        data["roomVisibility"] = json!(room.map(|(_, v)| v.as_str()).unwrap_or(""));
        data
    }

    fn record(&mut self, event: &str) {
        if self.journal.len() >= 80 {
            self.journal.pop_front();
        }
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.journal.push_back((time, event.into()));
    }

    fn reset_route(&mut self) {
        self.data["engine"] = json!("garlic");
        self.data["server"] = json!("DE1");
        self.data["mode"] = json!("auto");
    }

    fn signed_in(&self) -> Result<(), &'static str> {
        if self.data["signedOut"] == true {
            Err("Выберите профиль")
        } else {
            Ok(())
        }
    }

    fn join(&mut self, code: &str) -> Result<(), &'static str> {
        self.signed_in()?;
        if self.data["subnet"] == "10.0.0.0/24" {
            return Err("Выбранная подсеть занята");
        }
        if !self.memberships.iter().any(|entry| entry == code) {
            if self.memberships.len() >= ROOM_LIMIT {
                return Err("Можно состоять максимум в пяти комнатах");
            }
            self.memberships.push(code.into());
        }
        self.data["roomCode"] = json!(code);
        Ok(())
    }

    fn command(&mut self, input: &Fields) -> Result<Value, &'static str> {
        let field = |key: &str| input.get(key).map(String::as_str).unwrap_or_default();
        let action = field("action");
        let value = field("value");
        let profile = self.data["profile"].as_str().unwrap().to_owned();
        match action {
            "connect" => {
                self.signed_in()?;
                self.toggle("connected");
            }
            "route" => {
                self.signed_in()?;
                let server = field("server");
                let available = self.data["routes"].as_array().unwrap().iter().any(|route| {
                    route[0] == value
                        && route[3]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|row| row[0] == server && row[2].as_u64().unwrap_or(0) > 0)
                });
                if !available || (profile == "work" && value != "garlic") {
                    return Err("Сервер недоступен для профиля");
                }
                self.data["engine"] = json!(value);
                self.data["server"] = json!(server);
                self.data["mode"] = json!("manual");
            }
            "auto" => self.reset_route(),
            "profile" => {
                check(value, &["personal", "work"])?;
                self.data["profile"] = json!(value);
                self.data["signedOut"] = json!(false);
                self.close_connections();
                self.reset_route();
            }
            "sign-out" => {
                self.close_connections();
                self.data["signedOut"] = json!(true);
                self.data["apps"] = json!({});
            }
            "sign-in" => self.data["signedOut"] = json!(false),
            "reserve" | "tray" | "statistics" => self.toggle(action),
            "auto-resume" => self.toggle("autoResume"),
            "clear-log" => self.journal.clear(),
            "theme" | "channel" | "scope" | "subnet" => {
                let options: &[&str] = match action {
                    "theme" => &["auto", "light", "dark"],
                    "channel" => &["stable", "preview"],
                    "scope" => &["vpn", "proxy"],
                    _ => &["auto", "10.42.0.0/24", "10.43.0.0/24", "10.0.0.0/24"],
                };
                check(value, options)?;
                #[cfg(windows)]
                if action == "scope" {
                    if let Some(path) = &self.scope_path {
                        garlic_state::save(path, &value).map_err(|_| "Не удалось сохранить режим подключения")?;
                    }
                }
                self.data[action] = json!(value);
                if action == "subnet" && value == "10.0.0.0/24" {
                    self.data["roomCode"] = json!("");
                }
            }
            "add-device" => {
                self.signed_in()?;
                let active = self.data["devices"][profile].as_array_mut().unwrap();
                if active.len() >= 3 {
                    return Err("Все три слота заняты");
                }
                self.device_sequence += 1;
                let number = self.device_sequence;
                let name = if number == 1 {
                    "Планшет".into()
                } else {
                    format!("Устройство {number}")
                };
                active.push(json!([format!("device-{number}"), name, "Android"]));
            }
            "remove-device" => {
                self.signed_in()?;
                let active = self.data["devices"][profile].as_array_mut().unwrap();
                let local = if self.android { "phone" } else { "windows" };
                let remove = active
                    .iter()
                    .position(|row| row[0] == value && value != local);
                active.remove(remove.ok_or("Это устройство нельзя удалить")?);
            }
            "rule" | "remove-rule" => {
                let name = bounded(value, 256)?;
                if self.android
                    && !name.split('.').all(|section| {
                        !section.is_empty()
                            && section
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
                {
                    return Err("Укажите имя пакета Android");
                }
                #[cfg(windows)]
                if self.rules_path.is_some() && (
                    !std::path::Path::new(name).is_absolute() ||
                    !std::path::Path::new(name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                ) {
                    return Err("Укажите полный путь к EXE");
                }
                let policy = if action == "rule" {
                    let policy = field("policy");
                    check(policy, &["vpn", "direct"])?;
                    Some(policy)
                } else {
                    None
                };
                let update = |rules: &mut BTreeMap<String, String>| {
                    let key = rules.keys().find(|k| k.eq_ignore_ascii_case(name))
                        .cloned().unwrap_or_else(|| name.to_owned());
                    if let Some(policy) = policy {
                        if !rules.contains_key(&key) && rules.len() >= 32 {
                            return Err("Слишком много правил");
                        }
                        rules.insert(key, policy.to_owned());
                    } else {
                        rules.remove(&key);
                    }
                    Ok(())
                };
                #[cfg(windows)]
                if let Some(path) = self.rules_path.as_ref() {
                    let next = garlic_state::edit_or_create(path, || Ok(BTreeMap::new()), |rules| {
                        update(rules)?;
                        Ok(rules.clone())
                    }).map_err(|error| {
                        if error.to_string() == "Слишком много правил" {
                            "Слишком много правил"
                        } else {
                            "Не удалось сохранить правила приложений"
                        }
                    })?;
                    self.data["rules"] = json!(next);
                } else {
                    let mut next = serde_json::from_value(self.data["rules"].clone())
                        .map_err(|_| "Некорректный список правил приложений")?;
                    update(&mut next)?;
                    self.data["rules"] = json!(next);
                }
                #[cfg(not(windows))]
                {
                    let mut next = serde_json::from_value(self.data["rules"].clone())
                        .map_err(|_| "Некорректный список правил приложений")?;
                    update(&mut next)?;
                    self.data["rules"] = json!(next);
                }
            }
            "room-create" => {
                if self.rooms.len() >= 32 {
                    return Err("Достигнут лимит локальных комнат");
                }
                let name = bounded(field("name"), 48)?;
                check(value, &["private", "public"])?;
                let code = room_invite()?;
                self.join(&code)?;

                self.rooms.insert(code, (name.into(), value.into()));
            }
            "room-join" | "room-switch" => {
                let code = bounded(value, 32)?.to_owned();
                if !self.rooms.contains_key(&code) {
                    return Err("Комната с таким кодом не найдена");
                }
                if action == "room-switch" && !self.memberships.contains(&code) {
                    return Err("Сначала войдите в эту комнату");
                }
                self.join(&code)?;
            }
            "room-leave" => {
                let current = self.data["roomCode"].as_str().unwrap();
                let leaving = if value.is_empty() { current } else { value };
                let index = self
                    .memberships
                    .iter()
                    .position(|code| code == leaving)
                    .ok_or("Вы уже вышли из комнаты")?;
                self.memberships.remove(index);
                if leaving == current {
                    self.data["roomCode"] = json!(if self.data["subnet"] == "10.0.0.0/24" {
                        ""
                    } else {
                        self.memberships.first().map(String::as_str).unwrap_or("")
                    });
                }
            }
            "app-grant" | "app-revoke" => {
                let name = bounded(value, 64)?;
                let apps = self.data["apps"].as_object_mut().unwrap();
                if action == "app-revoke" {
                    apps.remove(name);
                } else {
                    let permission = field("permission");
                    check(permission, &["lan", "vpn", "both"])?;
                    if !apps.contains_key(name) && apps.len() >= 12 {
                        return Err("Слишком много приложений");
                    }
                    apps.insert(name.into(), json!(permission));
                }
            }
            _ => return Err("Неизвестная команда"),
        }
        if action != "clear-log" {
            self.record(action);
        }
        Ok(self.snapshot())
    }

    fn toggle(&mut self, key: &str) {
        self.data[key] = json!(self.data[key] != true);
    }

    fn close_connections(&mut self) {
        self.data["connected"] = json!(false);
        self.data["roomCode"] = json!("");
        self.memberships.clear();
    }
}

fn check(value: &str, valid: &[&str]) -> Result<(), &'static str> {
    if valid.contains(&value) {
        Ok(())
    } else {
        Err("Недопустимый параметр")
    }
}

fn bounded(value: &str, limit: usize) -> Result<&str, &'static str> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > limit || value.chars().any(char::is_control) {
        Err("Проверьте длину поля")
    } else {
        Ok(value)
    }
}

#[derive(Clone)]
pub struct Session {
    pub address: SocketAddr,
    pub token: String,
}

impl Session {
    pub fn bind() -> io::Result<(Self, TcpListener)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let mut entropy = [0_u8; 32];
        getrandom::fill(&mut entropy).map_err(|error| io::Error::other(error.to_string()))?;
        let token = entropy.iter().map(|b| format!("{b:02x}")).collect();
        Ok((
            Self {
                address: listener.local_addr()?,
                token,
            },
            listener,
        ))
    }

    pub fn request(&self, path: &str, fields: Option<&Fields>) -> Result<Value, String> {
        let mut stream = TcpStream::connect_timeout(&self.address, TIMEOUT).map_err(to_string)?;
        stream.set_write_timeout(Some(TIMEOUT)).map_err(to_string)?;
        stream.set_read_timeout(Some(TIMEOUT)).map_err(to_string)?;
        let body = fields
            .map(|body| serde_json::to_string(body).unwrap())
            .unwrap_or_default();
        let method = if fields.is_some() { "POST" } else { "GET" };
        write!(stream, "{method} {path} HTTP/1.1\r\nHost: {}\r\nX-Garlic-Session: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.address, self.token, body.len()).map_err(to_string)?;
        let mut response = Vec::new();
        stream
            .take(1_048_576)
            .read_to_end(&mut response)
            .map_err(to_string)?;
        let body = response
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .ok_or("Менеджер вернул неполный ответ")?
            + 4;
        let data: Value = serde_json::from_slice(&response[body..]).map_err(to_string)?;
        if let Some(error) = data["error"].as_str() {
            return Err(error.into());
        }
        Ok(data)
    }
}

fn to_string(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub fn serve(listener: TcpListener, session: Session, mut state: State) -> io::Result<()> {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(TIMEOUT));
        let _ = stream.set_write_timeout(Some(TIMEOUT));
        let (status, result) = handle(&mut stream, &session, &mut state)
            .unwrap_or_else(|_| ("400 Bad Request", json!({"error":"Некорректный запрос"})));
        let body = result.to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    Ok(())
}

fn handle(
    stream: &mut TcpStream,
    session: &Session,
    state: &mut State,
) -> io::Result<(&'static str, Value)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid request");
    let mut reader = BufReader::new(stream.take(LIMIT as u64));
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let start = line.trim_end().to_owned();
    let mut host = false;
    let mut authorized = false;
    let mut length = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(invalid());
        }
        if line == "\r\n" {
            break;
        }
        let (header, value) = line.split_once(':').ok_or_else(invalid)?;
        let value = value.trim();
        match header.to_ascii_lowercase().as_str() {
            "host" => host = value == session.address.to_string(),
            "x-garlic-session" => authorized = value == session.token,
            "content-length" => length = value.parse::<usize>().map_err(|_| invalid())?,
            _ => {}
        }
    }
    if !host || !authorized {
        return Ok((
            "403 Forbidden",
            json!({"error":"Доступ к менеджеру запрещён"}),
        ));
    }
    match start.as_str() {
        "GET /api/state HTTP/1.1" => Ok(("200 OK", state.snapshot())),
        "GET /api/log HTTP/1.1" => Ok(("200 OK", json!({"journal":state.journal}))),
        "POST /api/command HTTP/1.1" if length <= LIMIT / 2 => {
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            let fields = serde_json::from_slice(&body).map_err(|_| invalid())?;
            Ok(match state.command(&fields) {
                Ok(data) => ("200 OK", data),
                Err(error) => ("400 Bad Request", json!({"error":error})),
            })
        }
        _ => Ok(("404 Not Found", json!({"error":"Страница недоступна"}))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_routes_devices_and_lan() {
        let (session, listener) = Session::bind().unwrap();
        let server = session.clone();
        std::thread::spawn(move || serve(listener, server, State::new(false)).unwrap());
        let command = |fields: &[(&str, &str)]| {
            session.request(
                "/api/command",
                Some(
                    &fields
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            )
        };
        assert!(
            Session {
                token: String::new(),
                ..session.clone()
            }
            .request("/api/state", None)
            .is_err()
        );
        assert!(command(&[("action", "route"), ("value", "dev"), ("server", "DE2")]).is_err());
        assert_eq!(
            command(&[("action", "route"), ("value", "dev"), ("server", "NL1")]).unwrap()["engine"],
            "dev"
        );
        assert_eq!(command(&[("action", "auto")]).unwrap()["engine"], "garlic");
        command(&[("action", "add-device")]).unwrap();
        assert!(command(&[("action", "add-device")]).is_err());
        assert!(command(&[("action", "remove-device"), ("value", "windows")]).is_err());
        assert!(command(&[("action", "room-join"), ("value", "LAN-DEMO")]).is_err());
        let first = command(&[("action", "room-create"), ("value", "private"), ("name", "Первая")]).unwrap()["roomCode"].clone();
        let room = command(&[
            ("action", "room-create"),
            ("value", "private"),
            ("name", "Вторая"),
        ])
        .unwrap();
        assert_eq!(room["joinedRooms"].as_array().unwrap().len(), 2);
        assert_eq!(
            command(&[("action", "room-leave")]).unwrap()["roomCode"],
            first
        );
        command(&[
            ("action", "app-grant"),
            ("value", "Удалённый стол"),
            ("permission", "lan"),
        ])
        .unwrap();
        assert!(
            !session
                .request("/api/log", None)
                .unwrap()
                .to_string()
                .contains("Удалённый стол")
        );
        assert_eq!(
            command(&[("action", "clear-log")]).unwrap()["cleared"],
            true
        );
    }
}
