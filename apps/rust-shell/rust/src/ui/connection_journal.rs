use super::*;
use garlic_client_logic::diagnostics;
use std::{io, path::Path, time::{Duration, Instant}};

#[derive(Clone)]
struct Cache {
    read_at: Instant,
    entries: Vec<Value>,
}

fn cache_id() -> Id { Id::new("connection-journal-entries") }

pub(super) fn invalidate(ctx: &Context) {
    ctx.data_mut(|data| { data.remove::<Cache>(cache_id()); });
}

pub(super) fn recent(ctx: &Context, directory: &Path) -> Vec<Value> {
    ctx.request_repaint_after(Duration::from_secs(1));
    if let Some(cache) = ctx.data(|data| data.get_temp::<Cache>(cache_id()))
        && cache.read_at.elapsed() < Duration::from_secs(1)
    {
        return cache.entries;
    }
    let mut entries = diagnostics::records(&directory.join(diagnostics::FILE), 128 * 1024).unwrap_or_default();
    if entries.len() > 200 { entries.drain(..entries.len()-200); }
    ctx.data_mut(|data| data.insert_temp(cache_id(), Cache { read_at: Instant::now(), entries: entries.clone() }));
    entries
}

#[cfg(windows)]
pub(super) fn clear(ctx: &Context, directory: &Path) -> io::Result<()> {
    std::fs::write(directory.join(diagnostics::FILE), [])?;
    invalidate(ctx);
    Ok(())
}

#[cfg(windows)]
pub(super) fn export(directory: &Path, destination: &Path) -> io::Result<()> {
    use std::io::Write;
    let records = diagnostics::records(&directory.join(diagnostics::FILE), diagnostics::MAX_BYTES)?;
    let mut output = io::BufWriter::new(std::fs::File::create(destination)?);
    for record in records { writeln!(output, "{record}")?; }
    output.flush()
}

fn event_name(event: &str) -> &str {
    match event {
        "proxy_starting" => "Начало подключения",
        "startup_phase" => "Этап подключения",
        "proxy_ready" => "Локальный прокси слушает",
        "route_selected" => "Маршрут подтвердился",
        "snapshot" => "Статистика",
        "flow_open_failed" => "Не удалось открыть поток",
        "flow_relay_failed" => "Поток оборвался",
        "transport_probe_failed" => "Туннель не прошёл проверку связи",
        "reconnect_attempt" => "Повторное подключение",
        "proxy_error" => "Ошибка подключения",
        "proxy_stopped" => "Подключение завершилось",
        _ => "Событие подключения",
    }
}

fn reason(code: &str) -> &str {
    match code {
        "timeout" => "тайм-аут",
        "tunnel_unresponsive" => "туннель перестал отвечать",
        "tunnel_stopped" => "транспорт остановился",
        "trust_access_recheck" | "device_in_use" => "нужно обновить сессию устройства",
        "device_not_authorized" => "доступ устройства отозван",
        "device_limit_reached" => "достигнут лимит устройств",
        "subscription_expired" => "истёк срок подписки",
        "connection_reset" => "соединение сброшено",
        "unexpected_eof" => "сервер закрыл соединение",
        "service_unavailable" => "сервер временно недоступен",
        "destination_connect_failed" => "выход не смог открыть соединение с сайтом",
        "connection_refused" => "соединение отклонено",
        "unclassified" => "причина не определена",
        _ => code,
    }
}

pub(super) fn line(row: &Value) -> String {
    let event = row["event"].as_str().unwrap_or_default();
    let data = &row["fields"];
    let mut line = format!("{} · {}", row["utc"].as_str().unwrap_or_default(), event_name(event));
    let stage = match data["stage"].as_str().unwrap_or_default() {
        "resolve_route" => "Поиск маршрута",
        "device_access" => "Авторизация устройства",
        "resolve_exit" => "Поиск адреса выхода",
        "transport_warmup" => "Проверка транспорта",
        _ => "",
    };
    if !stage.is_empty() { line.push_str(&format!(" · {stage}")); }
    for field in [&data["protocol"], &data["route"]["origin"], &data["host"]] {
        if let Some(text) = field.as_str() { line.push_str(&format!(" · {text}")); }
    }
    if let Some(code) = data["code"].as_str() { line.push_str(&format!(" · {}", reason(code))); }
    if let Some(attempt) = data["attempt"].as_u64() { line.push_str(&format!(" · попытка {attempt}")); }
    if let Some(ms) = data["duration_ms"].as_u64() { line.push_str(&format!(" · {ms} мс")); }
    if data["success"] == false && data["code"].is_null() { line.push_str(" · ошибка"); }
    if event == "snapshot" {
        let value = |name| data[name].as_u64().unwrap_or(0);
        line.push_str(&format!(" · ↓ {} Б · ↑ {} Б", value("rx_bytes"), value("tx_bytes")));
        if data.get("total_streams").is_some() {
            line.push_str(&format!(" · потоков {}/{} · сбоев потоков за сеанс {}",
                value("active_streams"),value("total_streams"),value("failed_streams")));
            if let Some(counts) = data["error_counts"].as_object().filter(|counts| !counts.is_empty()) {
                let summary = counts.iter().filter_map(|(code, count)| {
                    Some(format!("{} ×{}", reason(code), count.as_u64()?))
                }).collect::<Vec<_>>().join(", ");
                if !summary.is_empty() { line.push_str(&format!(" · {summary}")); }
            }
        }
        if let Some(ping) = data["ping_ms"].as_u64() { line.push_str(&format!(" · {ping} мс")); }
    }
    line
}
