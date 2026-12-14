//! Access log for inbound HTTP requests.
//!
//! Health probes are omitted. Source URLs are written in the same redacted
//! form as the rest of the process.

use std::time::Instant;

use axum::{extract::Request, http::Uri, middleware::Next, response::Response};
use volna_core::loggable_url;

pub(crate) async fn log_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request_path(request.uri());
    if path == "/healthz" {
        return next.run(request).await;
    }

    match source_url(request.uri()) {
        Some(url) => {
            log::info!("volna.http.started method={method} path={path} url={url}");
        }
        None => log::info!("volna.http.started method={method} path={path}"),
    }

    let started = Instant::now();
    let response = next.run(request).await;
    log::info!(
        "volna.http.finished method={method} path={path} status={} elapsed_ms={}",
        response.status().as_u16(),
        started.elapsed().as_millis()
    );
    response
}

fn request_path(uri: &Uri) -> String {
    let path = uri.path();
    let rest = path.strip_prefix('/').unwrap_or(path);
    if has_http_scheme(rest) {
        return "/".into();
    }
    if let Some((head, tail)) = rest.split_once('/')
        && has_http_scheme(tail)
    {
        return format!("/{head}");
    }
    path.to_owned()
}

fn source_url(uri: &Uri) -> Option<String> {
    if let Some(query) = uri.query() {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if matches!(key.as_ref(), "url" | "identifier") && !value.is_empty() {
                return Some(loggable_source(&value));
            }
        }
    }

    let rest = uri.path().strip_prefix('/').unwrap_or(uri.path());
    let candidate = if has_http_scheme(rest) {
        rest
    } else if let Some((_, tail)) = rest.split_once('/')
        && has_http_scheme(tail)
    {
        tail
    } else {
        return None;
    };
    Some(loggable_source(candidate))
}

fn has_http_scheme(raw: &str) -> bool {
    raw.starts_with("https://") || raw.starts_with("http://")
}

fn loggable_source(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(url) => loggable_url(&url),
        Err(_) => truncate(raw),
    }
}

fn truncate(raw: &str) -> String {
    const MAX: usize = 120;
    if raw.len() <= MAX && !raw.contains(['\n', '\r']) {
        return raw.to_owned();
    }
    raw.chars()
        .filter(|ch| *ch != '\n' && *ch != '\r')
        .take(MAX)
        .collect()
}

#[cfg(test)]
mod tests {
    use axum::http::Uri;

    use super::{request_path, source_url};

    #[test]
    fn native_stream_query_keeps_host_and_path() {
        let uri = "/api/v1/stream?url=https%3A%2F%2Fsoundcloud.com%2Fartist%2Ftrack%2Fs-8Pjrp%3Fsi%3Dcopy"
            .parse::<Uri>()
            .expect("uri");
        assert_eq!(request_path(&uri), "/api/v1/stream");
        assert_eq!(
            source_url(&uri).as_deref(),
            Some("https://soundcloud.com/artist/track/s-redacted")
        );
    }

    #[test]
    fn ydls_path_hides_the_embedded_source_in_the_route() {
        let uri = "/mp3/https://soundcloud.com/artist/track/s-8Pjrp?sig=1"
            .parse::<Uri>()
            .expect("uri");
        assert_eq!(request_path(&uri), "/mp3");
        assert_eq!(
            source_url(&uri).as_deref(),
            Some("https://soundcloud.com/artist/track/s-redacted")
        );
    }

    #[test]
    fn lavalink_identifier_that_is_not_a_url_is_kept() {
        let uri = "/v4/loadtracks?identifier=scsearch%3Anight%20tide"
            .parse::<Uri>()
            .expect("uri");
        assert_eq!(request_path(&uri), "/v4/loadtracks");
        assert_eq!(source_url(&uri).as_deref(), Some("scsearch:night tide"));
    }
}
