use std::{sync::mpsc, thread, time::Duration};

/// Try only equivalent fleet endpoints. Custom subscription servers stay on their own origin.
pub(crate) fn alternatives(origin: &str) -> &'static [&'static str] {
    match origin {
        "https://212.34.147.227:8443" => &["https://s3.cs2u.ru:8443"],
        "https://s3.cs2u.ru:8443" => &["https://212.34.147.227:8443"],
        "https://s1.cs2u.ru:8443" => &["https://s2.cs2u.ru:8443"],
        "https://s2.cs2u.ru:8443" => &["https://s1.cs2u.ru:8443"],
        "https://t1.cs2u.ru:8443" => &["https://t2.cs2u.ru:8443"],
        "https://t2.cs2u.ru:8443" => &["https://t1.cs2u.ru:8443"],
        _ => &[],
    }
}

pub(crate) fn reachable(origin: &str, ca: &[u8], allowed: impl Fn(&str) -> bool) -> Option<String> {
    let others: Vec<_> = alternatives(origin).iter().copied().filter(|url| allowed(url)).collect();
    if others.is_empty() { return None; }
    let mut builder = reqwest::blocking::Client::builder().no_proxy().https_only(true)
        .redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(3));
    for cert in reqwest::Certificate::from_pem_bundle(ca).ok()? {
        builder = builder.add_root_certificate(cert);
    }
    let client=builder.build().ok()?;
    let (send,recv)=mpsc::channel();
    for (index,url) in std::iter::once(origin).chain(others).filter(|url| allowed(url)).enumerate() {
        let client=client.clone(); let send=send.clone(); let url=url.to_owned();
        thread::spawn(move || {
            if index>0 { thread::sleep(Duration::from_millis(250)); }
            if client.get(format!("{url}/v1/auth/info")).send().is_ok_and(|r| r.status().is_success()) {
                let _=send.send(url);
            }
        });
    }
    drop(send);
    recv.recv().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_alternatives_to_selected_region() {
        assert!(alternatives("https://example.com:8443").is_empty());
        assert_eq!(alternatives("https://212.34.147.227:8443"), &["https://s3.cs2u.ru:8443"]);
        assert!(reachable("https://s1.cs2u.ru:8443",b"", |_| false).is_none());
    }
    #[test]
    #[ignore = "requires live fleet"]
    fn dutch_hostname_responds_without_using_ip() {
        assert_eq!(reachable("https://212.34.147.227:8443",include_bytes!("../assets/garlic-ca.pem"),
            |u| !u.contains("212.34.147.227")).as_deref(),Some("https://s3.cs2u.ru:8443"));
    }
}
