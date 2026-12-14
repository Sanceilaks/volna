use url::Url;

/// Scheme, host, and path for a log line.
///
/// Query, fragment, and userinfo are dropped. A SoundCloud secret path
/// segment is replaced so a private link cannot be rebuilt from logs.
pub fn loggable_url(url: &Url) -> String {
    let mut url = url.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    if let Some(path) = redacted_secret_path(url.path()) {
        url.set_path(&path);
    }
    url.to_string()
}

fn redacted_secret_path(path: &str) -> Option<String> {
    let (head, last) = path.rsplit_once('/')?;
    let token = last.strip_prefix("s-")?;
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("{head}/s-redacted"))
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::loggable_url;

    #[test]
    fn drops_query_userinfo_and_redacts_a_soundcloud_secret() {
        let cases = [
            (
                "https://soundcloud.com/artist/track/s-8Pjrp?secret_token=s-8Pjrp&si=copy#part",
                "https://soundcloud.com/artist/track/s-redacted",
            ),
            (
                "https://user:pass@music.yandex.ru/album/1/track/2?utm=1",
                "https://music.yandex.ru/album/1/track/2",
            ),
            (
                "https://soundcloud.com/artist/track",
                "https://soundcloud.com/artist/track",
            ),
        ];
        for (input, expected) in cases {
            let url = Url::parse(input).expect("fixture");
            assert_eq!(loggable_url(&url), expected, "{input}");
        }
    }
}
