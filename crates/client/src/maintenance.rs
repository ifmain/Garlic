/// Match all supported names for a fleet node before opening a transport socket.
pub fn fleet_node(host: &str) -> Option<&'static str> {
    match host.trim_end_matches('.').to_ascii_lowercase().as_str() {
        "t1.cs2u.ru" | "80.64.31.193" => Some("t1"),
        "t2.cs2u.ru" | "w3.cs2u.ru" | "194.87.111.169" => Some("t2"),
        "s1.cs2u.ru" => Some("s1"),
        "s2.cs2u.ru" | "179.254.152.111" => Some("s2"),
        "s3.cs2u.ru" | "212.34.147.227" => Some("s3"),
        _ => None,
    }
}

pub fn host_available(host: &str, maintenance: &[String]) -> bool {
    fleet_node(host).is_none_or(|id| !maintenance.iter().any(|node| node == id))
}

pub fn origin_available(origin: &str, maintenance: &[String]) -> bool {
    url::Url::parse(origin).ok().is_some_and(|url| {
        url.host_str().is_some_and(|host| host_available(host, maintenance))
    })
}

pub fn available_exit(nodes: &[String], country: Option<&str>, has_session: impl Fn(&str) -> bool) -> Option<&'static str> {
    [
        ("de", "https://s1.cs2u.ru:8443"),
        ("de", "https://s2.cs2u.ru:8443"),
        ("nl", "https://s3.cs2u.ru:8443"),
        ("nl", "https://212.34.147.227:8443"),
    ].into_iter().filter(|(region, _)| country.is_none_or(|selected| selected == *region))
        .map(|(_, origin)| origin).find(|origin| origin_available(origin, nodes) && has_session(origin))
}

#[cfg(windows)]
pub(crate) fn remember(settings: &crate::settings::Settings, endpoint: &str, view: &serde_json::Value)
    -> Result<(), garlic_state::StateError> {
    let origin = url::Url::parse(endpoint)?;
    if origin.host_str().and_then(fleet_node).is_some() {
        if let Some(value) = view.get("maintenance_nodes") {
            let nodes: Vec<String> = serde_json::from_value(value.clone())?;
            garlic_state::save(&settings.side("node-maintenance.json"), &nodes)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn cached(settings: &crate::settings::Settings) -> Result<Vec<String>, garlic_state::StateError> {
    let path = settings.side("node-maintenance.json");
    match std::fs::read(path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_selection_respects_maintenance_region_and_session() {
        let offline = vec!["s1".into()];
        let first = |nodes: &[String], country| available_exit(nodes, country, |url| !url.contains("s2."));
        assert_eq!(first(&offline, None), Some("https://s3.cs2u.ru:8443"));
        assert_eq!(first(&offline, Some("de")), None);
        assert_eq!(first(&[], None), Some("https://s1.cs2u.ru:8443"));
    }
    #[test]
    fn maintenance_matches_aliases_without_matching_other_domains() {
        let offline = vec!["t2".to_string()];
        for address in ["w3.cs2u.ru", "T2.CS2U.RU.", "194.87.111.169"] {
            let origin = format!("https://{address}:8443");
            assert!(!origin_available(&origin, &offline));
            assert!(origin_available(&origin, &[]));
        }
        assert!(origin_available("https://t1.cs2u.ru:8443", &offline));
        assert!(origin_available("https://w3.cs2u.ru.example.org:8443", &offline));
        assert!(!origin_available("invalid URL", &offline));
    }
}
