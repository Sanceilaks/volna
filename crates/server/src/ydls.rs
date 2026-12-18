//! ydls download URL forms backed by the native audio stream.

use std::{borrow::Cow, sync::Arc};

use crate::{
    routes::{AppState, failure, resolve_failure},
    stream::{audio_request, audio_response, no_store},
};
use axum::{
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::Response,
};

use volna_core::{AudioFormat, ResolveError};

pub(crate) async fn download(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let request = match Download::parse(&uri) {
        Ok(request) => request,
        Err(error) => return error.response(),
    };
    let mut response = match state
        .providers
        .open_audio_request(
            &request.url,
            &headers,
            request.format,
            audio_request(&headers, &method),
        )
        .await
    {
        Ok(audio) if request.format.accepts(audio.content_type()) => audio_response(audio),
        Ok(_) | Err(ResolveError::AudioFormatUnavailable) => {
            return DownloadError::Transcoding.response();
        }
        Err(error) => return no_store(resolve_failure(error)),
    };

    if response.status().is_success() {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_DISPOSITION, disposition(request.format));
        if request.format == AudioFormat::M4a {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mp4"));
        }
    }
    no_store(response)
}

struct Download<'a> {
    url: Cow<'a, str>,
    format: AudioFormat,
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
            (AudioFormat::Original, target)
        } else {
            let (options, source) = target.split_once('/').ok_or(DownloadError::NotFound)?;
            if !looks_like_source(source) {
                return Err(DownloadError::NotFound);
            }
            if options.contains('+') {
                return Err(DownloadError::Options);
            }
            (parse_format(options)?, source)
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
            format: parse_format(format.as_deref().unwrap_or_default())?,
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

fn parse_format(name: &str) -> Result<AudioFormat, DownloadError> {
    match name {
        "" => Ok(AudioFormat::Original),
        "m4a" => Ok(AudioFormat::M4a),
        "mp3" => Ok(AudioFormat::Mp3),
        "flac" => Ok(AudioFormat::Flac),
        _ => Err(DownloadError::Format),
    }
}

fn disposition(format: AudioFormat) -> HeaderValue {
    HeaderValue::from_static(match format {
        AudioFormat::Original => "attachment",
        AudioFormat::M4a => "attachment; filename=\"audio.m4a\"",
        AudioFormat::Mp3 => "attachment; filename=\"audio.mp3\"",
        AudioFormat::Flac => "attachment; filename=\"audio.flac\"",
    })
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
