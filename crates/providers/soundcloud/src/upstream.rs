//! HTTP clients for the API, the website, and the file host.
//!
//! The public client id is attached only to API requests, and only while the
//! URL is still the configured API origin. A redirect that leaves that origin
//! is refused. File downloads never receive the id.

use std::{sync::Mutex, time::Duration};

use http::header::ACCEPT;
use reqwest::redirect::Policy;
use url::Url;

use crate::client_id;
use crate::error::Failure;
use crate::host::is_domain;

/// Browser identity the website and the API expect from the public web client.
pub(super) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/84.0.4147.105 Safari/537.36";

pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const WEB_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const PLAYLIST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a quiet audio socket may sit between chunks.
///
/// There is no deadline for the whole file: a long track would be cut off. This
/// only ends a transfer that has stopped producing bytes.
pub(super) const AUDIO_READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) const API_LIMIT: usize = 1024 * 1024;
pub(super) const PAGE_LIMIT: usize = 1024 * 1024;
pub(super) const SCRIPT_LIMIT: usize = 8 * 1024 * 1024;
pub(super) const PLAYLIST_LIMIT: usize = 1024 * 1024;

pub(super) fn build_api(
    base: &Url,
    route: &volna_core::OutboundRoute,
) -> reqwest::Result<reqwest::Client> {
    let allowed = base.clone();
    route
        .apply(reqwest::Client::builder())
        .user_agent(USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(REQUEST_TIMEOUT)
        .referer(false)
        .redirect(Policy::custom(move |attempt| {
            // The client id is on this request. Two hops stay on the API origin;
            // the next hop is refused before the id can leave.
            if same_origin(&allowed, attempt.url()) && attempt.previous().len() < 3 {
                attempt.follow()
            } else {
                log::warn!(
                    "soundcloud.api.failed reason=redirect scheme={} host={}",
                    attempt.url().scheme(),
                    attempt.url().host_str().unwrap_or("-")
                );
                attempt.error("unexpected redirect")
            }
        }))
        .build()
}

pub(super) fn build_web(
    base: &Url,
    route: &volna_core::OutboundRoute,
) -> reqwest::Result<reqwest::Client> {
    let allowed = base.clone();
    route
        .apply(reqwest::Client::builder())
        .user_agent(USER_AGENT)
        .timeout(WEB_TIMEOUT)
        .connect_timeout(REQUEST_TIMEOUT)
        .referer(false)
        .redirect(Policy::custom(move |attempt| {
            if web_destination(&allowed, attempt.url()) && attempt.previous().len() < 3 {
                attempt.follow()
            } else {
                log::warn!(
                    "soundcloud.client_id.failed reason=redirect scheme={} host={}",
                    attempt.url().scheme(),
                    attempt.url().host_str().unwrap_or("-")
                );
                attempt.error("unexpected redirect")
            }
        }))
        .build()
}

/// Short-link hops. Redirects are inspected by the adapter so an off-site
/// `Location` is refused before it is requested, and the client id is never sent.
pub(super) fn build_short(route: &volna_core::OutboundRoute) -> reqwest::Result<reqwest::Client> {
    route
        .apply(reqwest::Client::builder())
        .user_agent(USER_AGENT)
        .timeout(WEB_TIMEOUT)
        .connect_timeout(REQUEST_TIMEOUT)
        .referer(false)
        .redirect(Policy::none())
        .build()
}

pub(super) fn build_media(
    api_base: &Url,
    route: &volna_core::OutboundRoute,
) -> reqwest::Result<reqwest::Client> {
    let allowed = api_base.clone();
    route
        .apply(reqwest::Client::builder())
        .user_agent(USER_AGENT)
        .connect_timeout(REQUEST_TIMEOUT)
        .read_timeout(AUDIO_READ_TIMEOUT)
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .redirect(Policy::custom(move |attempt| {
            // A playlist often names a CDN, and that CDN may hop once. The query
            // is a signature, so only the scheme and host are logged when a hop
            // is refused.
            if media_destination(&allowed, attempt.url()) && attempt.previous().len() < 4 {
                attempt.follow()
            } else {
                log::warn!(
                    "soundcloud.audio.failed reason=redirect scheme={} host={}",
                    attempt.url().scheme(),
                    attempt.url().host_str().unwrap_or("-")
                );
                attempt.error("unexpected redirect")
            }
        }))
        .build()
}

/// Same scheme, host, and port. A downgrade to plain HTTP or a different port does not match.
pub(super) fn same_origin(base: &Url, url: &Url) -> bool {
    url.scheme() == base.scheme()
        && url.host() == base.host()
        && url.port_or_known_default() == base.port_or_known_default()
}

/// Website pages and their script bundles. The test origin is allowed so a
/// local page can stand in for `soundcloud.com`.
pub(super) fn web_destination(web_base: &Url, url: &Url) -> bool {
    same_origin(web_base, url)
        || https_domain(url, "soundcloud.com")
        || https_domain(url, "sndcdn.com")
}

/// Audio and playlist addresses. The API origin is allowed for tests that
/// serve the file themselves. Production files are on the CDN.
pub(super) fn media_destination(api_base: &Url, url: &Url) -> bool {
    same_origin(api_base, url)
        || https_domain(url, "sndcdn.com")
        || https_domain(url, "soundcloud.cloud")
}

fn https_domain(url: &Url, root: &str) -> bool {
    url.scheme() == "https" && url.host_str().is_some_and(|host| is_domain(host, root))
}

/// GETs one API URL, refreshing the public client id once if the API rejects it.
///
/// `build` is called again after a refresh, so the second request carries the
/// new id. The id is copied out of the mutex before the request so the lock is
/// not held while the client waits.
pub(super) async fn fetch_api(
    api: &reqwest::Client,
    api_base: &Url,
    web: &reqwest::Client,
    web_base: &Url,
    cached_id: &Mutex<Option<String>>,
    build: impl Fn(&str) -> Result<Url, Failure>,
) -> Result<Vec<u8>, Failure> {
    let id = client_id(web, web_base, cached_id, None).await?;
    let url = build(&id)?;
    match get_api(api, api_base, url).await {
        Err(Failure::ClientRejected) => {
            let id = client_id(web, web_base, cached_id, Some(id.as_str())).await?;
            let url = build(&id)?;
            match get_api(api, api_base, url).await {
                Err(Failure::ClientRejected) => Err(Failure::Unavailable),
                other => other,
            }
        }
        other => other,
    }
}

async fn client_id(
    web: &reqwest::Client,
    web_base: &Url,
    cached_id: &Mutex<Option<String>>,
    rejected: Option<&str>,
) -> Result<String, Failure> {
    if let Some(current) = cached(cached_id)
        && rejected.is_none_or(|old| current != old)
    {
        log::debug!("soundcloud.client_id.finished source=cache");
        return Ok(current);
    }
    let id = client_id::download(web, web_base).await?;
    if let Some(current) = cached(cached_id)
        && rejected.is_none_or(|old| current != old)
    {
        return Ok(current);
    }
    *lock(cached_id) = Some(id.clone());
    Ok(id)
}

/// Copies the cached id so the mutex is released before any request.
fn cached(cached_id: &Mutex<Option<String>>) -> Option<String> {
    lock(cached_id).clone()
}

fn lock(cached_id: &Mutex<Option<String>>) -> std::sync::MutexGuard<'_, Option<String>> {
    cached_id.lock().unwrap_or_else(|err| err.into_inner())
}

async fn get_api(api: &reqwest::Client, api_base: &Url, url: Url) -> Result<Vec<u8>, Failure> {
    if !same_origin(api_base, &url) {
        log::warn!(
            "soundcloud.api.failed reason=unexpected_host scheme={} host={}",
            url.scheme(),
            url.host_str().unwrap_or("-")
        );
        return Err(Failure::Unavailable);
    }
    let path = url.path().to_owned();
    let response = api
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(api_transport)?;
    let status = response.status();
    if !status.is_success() {
        log_api_status(&path, status);
        let _ = read_limited(response, API_LIMIT, api_transport).await;
        return Err(api_status(status));
    }
    log::debug!(
        "soundcloud.api.finished path={path} status={}",
        status.as_u16()
    );
    read_limited(response, API_LIMIT, api_transport).await
}

fn api_status(status: reqwest::StatusCode) -> Failure {
    match status.as_u16() {
        401 | 403 => Failure::ClientRejected,
        404 => Failure::NotFound,
        400..=499 => Failure::BadResponse,
        _ => Failure::Unavailable,
    }
}

fn log_api_status(path: &str, status: reqwest::StatusCode) {
    if matches!(status.as_u16(), 401 | 403 | 404) {
        log::debug!(
            "soundcloud.api.finished path={path} status={}",
            status.as_u16()
        );
    } else {
        log::warn!(
            "soundcloud.api.failed reason=status path={path} status={}",
            status.as_u16()
        );
    }
}

pub(super) fn api_transport(err: reqwest::Error) -> Failure {
    log::warn!(
        "soundcloud.api.failed reason={}",
        volna_core::transport_failure_reason(&err)
    );
    Failure::Unavailable
}

pub(super) fn client_id_transport(err: reqwest::Error) -> Failure {
    log::warn!(
        "soundcloud.client_id.failed reason={}",
        volna_core::transport_failure_reason(&err)
    );
    Failure::Unavailable
}

/// Transport failure for a request whose URL is a signed file address.
///
/// The error text from the HTTP client includes that URL, so it is not logged.
pub(super) fn media_transport(err: reqwest::Error) -> Failure {
    log::warn!(
        "soundcloud.audio.failed reason={}",
        volna_core::transport_failure_reason(&err)
    );
    Failure::Unavailable
}

pub(super) fn media_status(status: reqwest::StatusCode) -> Failure {
    match status.as_u16() {
        404 => Failure::NotFound,
        401 | 403 | 410 => Failure::Unavailable,
        400..=499 => Failure::BadResponse,
        _ => Failure::Unavailable,
    }
}

pub(super) fn log_media_status(status: reqwest::StatusCode) {
    if matches!(status.as_u16(), 401 | 403 | 404 | 410) {
        log::debug!("soundcloud.audio.finished status={}", status.as_u16());
    } else {
        log::warn!(
            "soundcloud.audio.failed reason=status status={}",
            status.as_u16()
        );
    }
}

/// Reads the body until it ends or it crosses `max`.
///
/// Stopping at the limit drops the rest of the response with the connection.
pub(super) async fn read_limited(
    mut response: reqwest::Response,
    max: usize,
    fail: impl Fn(reqwest::Error) -> Failure,
) -> Result<Vec<u8>, Failure> {
    let limit = u64::try_from(max).unwrap_or(u64::MAX);
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        log::warn!("soundcloud.response.failed reason=body_too_large");
        return Err(Failure::BadResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(&fail)? {
        let next = body.len().saturating_add(chunk.len());
        if next > max {
            log::warn!("soundcloud.response.failed reason=body_too_large");
            return Err(Failure::BadResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `/resolve` on the API origin. The page address and the client id stay in the query.
pub(super) fn resolve_url(base: &Url, page: &str, client_id: &str) -> Result<Url, Failure> {
    let mut url = base.clone();
    url.set_path("/resolve");
    url.set_fragment(None);
    {
        let mut query = url.query_pairs_mut();
        query.clear();
        query.append_pair("url", page);
        query.append_pair("client_id", client_id);
    }
    if same_origin(base, &url) {
        Ok(url)
    } else {
        Err(Failure::Unavailable)
    }
}
