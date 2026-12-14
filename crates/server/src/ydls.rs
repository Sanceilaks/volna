//! ydls download URL forms backed by the native audio stream.

use std::{borrow::Cow, sync::Arc};

use crate::{
    routes::{AppState, failure, resolve_failure},
    stream::{audio_response, no_store},
};
use axum::{
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::Response,
};

pub(crate) async fn download(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let request = match Download::parse(&uri) {
        Ok(request) => request,
        Err(error) => return error.response(),
    };
    let mut response = match state.providers.open_audio(&request.url, &headers).await {
        Ok(audio) if request.format.accepts(audio.content_type().essence_str()) => {
            audio_response(audio)
        }
        Ok(_) => return DownloadError::Transcoding.response(),
        Err(error) => return no_store(resolve_failure(error)),
    };

    if response.status().is_success() {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, request.format.disposition());
    }
    no_store(response)
}

struct Download<'a> {
    url: Cow<'a, str>,
    format: Format,
}

impl<'a> Download<'a> {
    fn parse(uri: &'a Uri) -> Result<Self, DownloadError> {
        if uri.path() == "/" {
            return Self::from_query(uri.query().ok_or(DownloadError::NotFound)?);
        }

        // Split the request target, not a decoded path parameter. The embedded
        // URL keeps its percent escapes and the complete original query string.
        let target = uri
            .path_and_query()
            .ok_or(DownloadError::NotFound)?
            .as_str();
        let target = target.strip_prefix('/').ok_or(DownloadError::NotFound)?;
        let (format, source) = if looks_like_source(target) {
            (Format::Original, target)
        } else {
            let (options, source) = target.split_once('/').ok_or(DownloadError::NotFound)?;
            if !looks_like_source(source) {
                return Err(DownloadError::NotFound);
            }
            if options.contains('+') {
                return Err(DownloadError::Options);
            }
            (Format::parse(options)?, source)
        };

        // ydls path requests also accept host/path without a scheme.
        let url = if has_http_scheme(source) {
            Cow::Borrowed(source)
        } else {
            Cow::Owned(format!("https://{source}"))
        };
        Ok(Self { url, format })
    }

    fn from_query(query: &'a str) -> Result<Self, DownloadError> {
        let mut source = None;
        let mut format = None;
        let mut options = false;

        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "url" if source.is_none() => source = Some(value),
                "format" if format.is_none() => format = Some(value),
                "codec" | "retranscode" | "time" | "items" if !value.is_empty() => options = true,
                _ => {}
            }
        }

        let url = source
            .filter(|value| !value.is_empty())
            .ok_or(DownloadError::MissingUrl)?;
        if options {
            return Err(DownloadError::Options);
        }

        Ok(Self {
            url,
            format: Format::parse(format.as_deref().unwrap_or_default())?,
        })
    }
}

fn has_http_scheme(raw: &str) -> bool {
    raw.starts_with("https://") || raw.starts_with("http://")
}

fn looks_like_source(raw: &str) -> bool {
    if has_http_scheme(raw) {
        return true;
    }
    let authority = raw.split(['/', '?']).next().unwrap_or_default();
    authority.contains('.') && !authority.contains(':')
}

enum Format {
    Original,
    Mp3,
    Flac,
}

impl Format {
    fn parse(name: &str) -> Result<Self, DownloadError> {
        match name {
            "" => Ok(Self::Original),
            "mp3" => Ok(Self::Mp3),
            "flac" => Ok(Self::Flac),
            _ => Err(DownloadError::Format),
        }
    }

    fn accepts(&self, mime: &str) -> bool {
        match self {
            Self::Original => true,
            Self::Mp3 => mime == "audio/mpeg",
            Self::Flac => matches!(mime, "audio/flac" | "audio/x-flac"),
        }
    }

    fn disposition(&self) -> HeaderValue {
        HeaderValue::from_static(match self {
            Self::Original => "attachment",
            Self::Mp3 => "attachment; filename=\"audio.mp3\"",
            Self::Flac => "attachment; filename=\"audio.flac\"",
        })
    }
}

enum DownloadError {
    NotFound,
    MissingUrl,
    Options,
    Format,
    Transcoding,
}

impl DownloadError {
    fn response(self) -> Response {
        let (status, error) = match self {
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::MissingUrl => (StatusCode::BAD_REQUEST, "missing_url"),
            Self::Options => (StatusCode::NOT_IMPLEMENTED, "ydls_options_not_implemented"),
            Self::Format => (StatusCode::NOT_IMPLEMENTED, "ydls_format_not_implemented"),
            Self::Transcoding => (
                StatusCode::NOT_IMPLEMENTED,
                "ydls_transcoding_not_implemented",
            ),
        };
        no_store(failure(status, error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_path_keeps_the_upstream_query_and_percent_escapes() {
        let uri = "/mp3/https://media.example/a%2Fb?sig=a%2Bb&url=upstream"
            .parse()
            .expect("request URI");
        let download = Download::parse(&uri).ok().expect("ydls request");
        assert_eq!(
            download.url,
            "https://media.example/a%2Fb?sig=a%2Bb&url=upstream"
        );
    }
}
