//! The public client id embedded in SoundCloud's web scripts.
//!
//! The id identifies the website, not a listener. It is read from the page's
//! script bundles, last tag first, because that is where the current id is published.

use url::Url;

use crate::error::Failure;
use crate::upstream::{self, PAGE_LIMIT, SCRIPT_LIMIT};

/// Loads a client id from the configured website origin.
///
/// Script addresses that are not on SoundCloud's web hosts are ignored, so a
/// page cannot send this process to an unrelated host.
pub(super) async fn download(web: &reqwest::Client, web_base: &Url) -> Result<String, Failure> {
    let page_url = homepage(web_base)?;
    let response = web
        .get(page_url)
        .send()
        .await
        .map_err(upstream::client_id_transport)?;
    let status = response.status();
    if !status.is_success() {
        log::warn!(
            "soundcloud.client_id.failed reason=status status={}",
            status.as_u16()
        );
        let _ = upstream::read_limited(response, PAGE_LIMIT, upstream::client_id_transport).await;
        return Err(Failure::Unavailable);
    }
    let page = upstream::read_limited(response, PAGE_LIMIT, upstream::client_id_transport).await?;
    let html = std::str::from_utf8(&page).map_err(|_| {
        log::warn!("soundcloud.client_id.failed reason=page");
        Failure::BadResponse
    })?;
    // Own the addresses before downloading. The page buffer is then free to drop,
    // and a script body can be as large as its own limit.
    let sources: Vec<String> = script_srcs(html)
        .into_iter()
        .take(32)
        .map(str::to_owned)
        .collect();

    for source in sources {
        let Some(url) = script_url(web_base, &source) else {
            log::debug!("soundcloud.client_id.skipped reason=script_host");
            continue;
        };
        let body = match fetch_script(web, url).await {
            Ok(body) => body,
            Err(Failure::Unavailable | Failure::BadResponse) => continue,
            Err(err) => return Err(err),
        };
        if let Some(id) = find_client_id(&body) {
            log::debug!("soundcloud.client_id.finished source=page");
            return Ok(id);
        }
    }

    log::warn!("soundcloud.client_id.failed reason=missing");
    Err(Failure::Unavailable)
}

fn homepage(web_base: &Url) -> Result<Url, Failure> {
    let mut url = web_base.clone();
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    if upstream::same_origin(web_base, &url) {
        Ok(url)
    } else {
        Err(Failure::Unavailable)
    }
}

fn script_url(web_base: &Url, raw: &str) -> Option<Url> {
    let url = if let Some(rest) = raw.strip_prefix("//") {
        Url::parse(&format!("https://{rest}")).ok()?
    } else {
        web_base.join(raw).ok()?
    };
    upstream::web_destination(web_base, &url).then_some(url)
}

async fn fetch_script(web: &reqwest::Client, url: Url) -> Result<Vec<u8>, Failure> {
    let response = web
        .get(url)
        .send()
        .await
        .map_err(upstream::client_id_transport)?;
    let status = response.status();
    if !status.is_success() {
        log::debug!(
            "soundcloud.client_id.skipped reason=script status={}",
            status.as_u16()
        );
        let _ = upstream::read_limited(response, SCRIPT_LIMIT, upstream::client_id_transport).await;
        return Err(Failure::BadResponse);
    }
    upstream::read_limited(response, SCRIPT_LIMIT, upstream::client_id_transport).await
}

/// Script `src` values, last tag first.
pub(super) fn script_srcs(html: &str) -> Vec<&str> {
    let mut sources = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        let after = &rest[start + "<script".len()..];
        let Some(end) = after.find('>') else {
            break;
        };
        if let Some(src) = src_attr(&after[..end]) {
            sources.push(src);
        }
        rest = &after[end + 1..];
    }
    sources.reverse();
    sources
}

fn src_attr(tag: &str) -> Option<&str> {
    let mut rest = tag;
    while let Some(pos) = rest.find("src=\"") {
        let boundary = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        if boundary {
            let value = &rest[pos + "src=\"".len()..];
            let end = value.find('"')?;
            return Some(&value[..end]);
        }
        rest = &rest[pos + "src=\"".len()..];
    }
    None
}

/// A `client_id` string of 32 ASCII letters or digits, as published by the web client.
pub(super) fn find_client_id(bytes: &[u8]) -> Option<String> {
    let needle = b"client_id";
    let mut offset = 0;
    while let Some(found) = bytes[offset..]
        .windows(needle.len())
        .position(|window| window == needle)
    {
        let start = offset + found + needle.len();
        if let Some(id) = client_id_at(&bytes[start..]) {
            return Some(id);
        }
        offset = start;
    }
    None
}

fn client_id_at(bytes: &[u8]) -> Option<String> {
    let bytes = trim_ascii_start(bytes);
    if bytes.first() != Some(&b':') {
        return None;
    }
    let bytes = trim_ascii_start(&bytes[1..]);
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let bytes = &bytes[1..];
    let id = bytes.get(..32)?;
    if bytes.get(32) != Some(&b'"') || !id.iter().all(u8::is_ascii_alphanumeric) {
        return None;
    }
    Some(std::str::from_utf8(id).ok()?.to_owned())
}

fn trim_ascii_start(bytes: &[u8]) -> &[u8] {
    let index = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[index..]
}

#[cfg(test)]
mod tests {
    use super::{find_client_id, script_srcs};

    #[test]
    fn client_id_is_the_32_character_assignment() {
        let script = br#"ready(); client_id : "0123456789abcdef0123456789abcdef";"#;
        assert_eq!(
            find_client_id(script).as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(find_client_id(br#"client_id:"short""#), None);
        assert_eq!(
            find_client_id(br#"client_id:'0123456789abcdef0123456789abcdef'"#),
            None
        );
    }

    #[test]
    fn later_script_tags_are_first() {
        let html = r#"<script src="/first.js"></script><script src="/second.js"></script>"#;
        assert_eq!(script_srcs(html), ["/second.js", "/first.js"]);
    }
}
