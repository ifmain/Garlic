use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const FLEET: [(&str, &str); 3] = [
    ("S1", "https://s1.cs2u.ru:8443"),
    ("S2", "https://s2.cs2u.ru:8443"),
    ("S3", "https://s3.cs2u.ru:8443"),
];

pub fn operator_node(origin: &str) -> Option<&'static str> {
    let url = url::Url::parse(origin).ok()?;
    if url.scheme() != "https" || url.port() != Some(8443) || url.path() != "/"
        || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    fleet_node(url.host_str()?)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum InfraOperation {
    Inspect,
    Maintenance { node: String, enabled: bool },
    Stunnel { profile: String, enabled: bool },
    Accounts,
    AccountCreate { username: String },
    AccountRemove { username: String },
    AccountIssueKey { username: String },
    AccountEnabled { username: String, enabled: bool },
    AccountSubscription { username: String, subscription: String },
    SubscriptionPremium { id: String, quota_gb: u32 },
    SubscriptionKey { id: String },
    SubscriptionEnabled { id: String, enabled: bool },
    SubscriptionExpiry { id: String, expires: String },
    /// Cloud admin key entry (UI form -> /admin/login).
    AdminKey { key: String },
}

impl InfraOperation {
    pub fn mutation(&self) -> Option<(&'static str, Value)> {
        match self {
            Self::Inspect | Self::Accounts | Self::AdminKey { .. } => None,
            Self::Maintenance { node, enabled } =>
                Some(("/v1/infra/maintenance", json!({"node":node,"enabled":enabled}))),
            Self::Stunnel { profile, enabled } =>
                Some(("/v1/infra/stunnel", json!({"profile":profile,"enabled":enabled}))),
            Self::AccountEnabled { username, enabled } =>
                Some(("/v1/auth/users", json!({"action":if *enabled {"enable"} else {"disable"},"username":username}))),
            Self::AccountCreate { username } =>
                Some(("/v1/auth/users", json!({"action":"create","username":username,"role":"client"}))),
            Self::AccountRemove { username } =>
                Some(("/v1/auth/users", json!({"action":"remove","username":username}))),
            Self::AccountIssueKey { username } =>
                Some(("/v1/auth/users", json!({"action":"issue_key","username":username}))),
            Self::AccountSubscription { username, subscription } =>
                Some(("/v1/auth/users", json!({"action":"subscription","username":username,"subscription":subscription}))),
            Self::SubscriptionPremium { id, quota_gb } =>
                Some(("/v1/auth/users", json!({"action":"premium","username":id,"subscription":quota_gb.to_string()}))),
            Self::SubscriptionKey { id } =>
                Some(("/v1/auth/users", json!({"action":"group_key","username":id}))),
            Self::SubscriptionEnabled { id, enabled } =>
                Some(("/v1/auth/users", json!({"action":if *enabled {"group_enable"} else {"group_disable"},"username":id}))),
            Self::SubscriptionExpiry { id, expires } =>
                Some(("/v1/auth/users", json!({"action":"group_expiry","username":id,"subscription":expires}))),
        }
    }

    pub fn reads_accounts(&self) -> bool {
        matches!(self, Self::Accounts | Self::AccountCreate { .. } | Self::AccountRemove { .. }
            | Self::AccountIssueKey { .. } | Self::AccountEnabled { .. } | Self::AccountSubscription { .. }
            | Self::SubscriptionPremium { .. } | Self::SubscriptionKey { .. } | Self::SubscriptionEnabled { .. }
            | Self::SubscriptionExpiry { .. })
    }
}

/// Match all supported names for a fleet node before opening a transport socket.
pub fn fleet_node(host: &str) -> Option<&'static str> {
    match host.trim_end_matches('.').to_ascii_lowercase().as_str() {
        "s1.cs2u.ru" => Some("s1"),
        "s2.cs2u.ru" | "179.254.152.111" => Some("s2"),
        "s3.cs2u.ru" | "212.34.147.227" => Some("s3"),
        _ => None,
    }
}

/// Default fleet coordinator for legacy subscription keys.
pub const LEGACY_KEY_HOME: &str = "https://s1.cs2u.ru:8443";

/// Legacy subscription keys (`gs_`) and paired device tokens (`gp_`) only
/// work on fleet coordinators. When such a key is entered on a non-fleet
/// host (e.g. the cloud passport address), route the login to the default
/// coordinator instead of failing with an opaque transport error.
pub fn legacy_key_fleet_origin(key: &str, endpoint: &str) -> Option<&'static str> {
    let url = url::Url::parse(endpoint).ok()?;
    let host = url.host_str()?;
    if !(key.starts_with("gs_") || key.starts_with("gp_")) {
        return None;
    }
    fleet_node(host).is_none().then_some(LEGACY_KEY_HOME)
}
