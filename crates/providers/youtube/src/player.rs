use std::sync::LazyLock;

use http::HeaderValue;
use regex::Regex;
use serde::Deserialize;
use url::Url;
use volna_core::{AudioFormat, Metadata, ResolveError};

pub(super) const BAD_RESPONSE: ResolveError = ResolveError::Upstream("youtube_bad_response");
pub(super) const NO_AUDIO: ResolveError = ResolveError::Upstream("youtube_no_audio");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Player {
    playability_status: Playability,
    video_details: Option<VideoDetails>,
    streaming_data: Option<StreamingData>,
    pub(super) assets: Option<Assets>,
}

#[derive(Deserialize)]
pub(super) struct Assets {
    pub(super) js: Option<String>,
}

#[derive(Deserialize)]
struct Playability {
    status: String,
    reason: Option<serde_json::Value>,
    #[serde(rename = "errorScreen")]
    error_screen: Option<serde_json::Value>,
}

impl Playability {
    fn log_reason(&self) -> &'static str {
        let screen = self
            .error_screen
            .as_ref()
            .and_then(|screen| screen.get("playerErrorMessageRenderer"));
        let screen_text = |field| {
            let text = screen?.get(field)?;
            text.get("simpleText")
                .or_else(|| text.pointer("/runs/0/text"))
                .and_then(serde_json::Value::as_str)
        };
        let reason = screen_text("subreason")
            .into_iter()
            .chain(self.reason.as_ref().and_then(serde_json::Value::as_str))
            .chain(screen_text("reason"))
            .find_map(super::diagnostics::upstream_reason);
        reason.unwrap_or_else(|| {
            if self.reason.is_some() || screen.is_some() {
                "unclassified"
            } else {
                "unspecified"
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VideoDetails {
    video_id: String,
    title: String,
    author: Option<String>,
    length_seconds: Option<String>,
    thumbnail: Option<Thumbnails>,
    #[serde(default)]
    is_live: bool,
    #[serde(default)]
    is_live_content: bool,
}

#[derive(Deserialize)]
struct Thumbnails {
    thumbnails: Vec<Thumbnail>,
}

#[derive(Deserialize)]
struct Thumbnail {
    url: String,
    width: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamingData {
    #[serde(default)]
    adaptive_formats: Vec<Format>,
    #[serde(default)]
    formats: Vec<Format>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Format {
    pub(super) mime_type: String,
    pub(super) url: Option<String>,
    pub(super) signature_cipher: Option<String>,
    pub(super) cipher: Option<String>,
    pub(super) bitrate: Option<u64>,
    pub(super) itag: Option<serde_json::Value>,
    audio_track: Option<AudioTrack>,
    drm_families: Option<Vec<String>>,
    drm_track_type: Option<String>,
    target_duration_sec: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AudioTrack {
    #[serde(default)]
    audio_is_default: bool,
}

impl Player {
    pub(super) fn log_response(&self, request: super::diagnostics::Request<'_>) {
        let playability = &self.playability_status;
        let status = match playability.status.as_str() {
            status @ ("OK"
            | "ERROR"
            | "LIVE_STREAM_OFFLINE"
            | "LOGIN_REQUIRED"
            | "UNPLAYABLE"
            | "AGE_CHECK_REQUIRED"
            | "CONTENT_CHECK_REQUIRED") => status,
            _ => "UNKNOWN",
        };
        let reason = playability.log_reason();
        let (formats, adaptive) = self.streaming_data.as_ref().map_or((0, 0), |data| {
            (data.formats.len(), data.adaptive_formats.len())
        });
        log::debug!(
            "youtube.player.playability {request} status={status} reason={reason} video_matches={} formats={formats} adaptive_formats={adaptive}",
            self.video_details
                .as_ref()
                .is_some_and(|video| video.video_id == request.video_id)
        );
    }

    fn video(&self, id: &str) -> Result<&VideoDetails, ResolveError> {
        match self.playability_status.status.as_str() {
            "OK" => {}
            "ERROR" => return Err(ResolveError::NotFound("youtube_not_found")),
            "LIVE_STREAM_OFFLINE" => {
                return Err(ResolveError::UnsupportedPath("youtube_live_unsupported"));
            }
            "LOGIN_REQUIRED" | "UNPLAYABLE" | "AGE_CHECK_REQUIRED" | "CONTENT_CHECK_REQUIRED" => {
                return Err(ResolveError::Upstream("youtube_playback_restricted"));
            }
            _ => return Err(BAD_RESPONSE),
        }
        let video = self.video_details.as_ref().ok_or(BAD_RESPONSE)?;
        if video.video_id != id {
            return Err(BAD_RESPONSE);
        }
        if video.is_live || video.is_live_content {
            return Err(ResolveError::UnsupportedPath("youtube_live_unsupported"));
        }
        Ok(video)
    }

    pub(super) fn metadata(&self, id: &str) -> Result<Metadata, ResolveError> {
        let video = self.video(id)?;
        let artwork_url = video.thumbnail.as_ref().and_then(|artwork| {
            artwork
                .thumbnails
                .iter()
                .filter(|thumbnail| {
                    Url::parse(&thumbnail.url).is_ok_and(|url| {
                        super::secure_url(&url)
                            && matches!(url.host_str(), Some("i.ytimg.com" | "img.youtube.com"))
                            && url.query().is_none()
                            && url.fragment().is_none()
                    })
                })
                .max_by_key(|thumbnail| thumbnail.width)
                .map(|thumbnail| thumbnail.url.clone())
        });
        Ok(Metadata {
            id: video.video_id.clone(),
            source: "youtube",
            title: video.title.clone(),
            artist: video.author.clone(),
            duration_ms: video
                .length_seconds
                .as_deref()
                .and_then(|seconds| seconds.parse::<u64>().ok())
                .and_then(|seconds| seconds.checked_mul(1000)),
            artwork_url,
        })
    }

    pub(super) fn audio_formats(
        &self,
        id: &str,
        requested: AudioFormat,
    ) -> Result<Vec<(&Format, mime::Mime)>, ResolveError> {
        self.video(id)?;
        let streaming = self.streaming_data.as_ref().ok_or(NO_AUDIO)?;
        let mut formats = streaming
            .adaptive_formats
            .iter()
            .chain(&streaming.formats)
            .filter_map(|format| {
                let mime = format.mime_type.parse::<mime::Mime>().ok()?;
                (mime.type_() == mime::AUDIO
                    && format.drm_families.as_ref().is_none_or(Vec::is_empty)
                    && format.drm_track_type.is_none()
                    && format.target_duration_sec.is_none()
                    && (format.url.is_some()
                        || format.signature_cipher.is_some()
                        || format.cipher.is_some()))
                .then_some((format, mime))
            })
            .collect::<Vec<_>>();
        let had_audio = !formats.is_empty();
        formats.retain(|(_, mime)| requested.accepts(mime));
        if had_audio && formats.is_empty() {
            return Err(ResolveError::AudioFormatUnavailable);
        }
        formats.sort_by_key(|(format, _)| {
            std::cmp::Reverse((
                format
                    .audio_track
                    .as_ref()
                    .is_none_or(|track| track.audio_is_default),
                format.bitrate,
            ))
        });
        Ok(formats)
    }
}

pub(super) struct WatchContext {
    pub(super) visitor_id: Option<HeaderValue>,
    pub(super) signature_timestamp: Option<u64>,
    pub(super) script_url: Option<Url>,
}

impl WatchContext {
    pub(super) fn parse(html: &str) -> Self {
        static CONFIG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"ytcfg\.set\(\s*").expect("watch configuration pattern"));
        static VISITOR: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#""visitorData"\s*:\s*("(?:\\.|[^"\\])*")"#)
                .expect("watch visitor ID pattern")
        });
        static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?:"(?:PLAYER_JS_URL|jsUrl)"\s*:\s*|\bsrc\s*=\s*)("(?:\\.|[^"\\])*")"#)
                .expect("player script URL pattern")
        });

        let mut visitor_id = None;
        let mut signature_timestamp = None;
        for start in CONFIG.find_iter(html) {
            let config = serde_json::Deserializer::from_str(&html[start.end()..])
                .into_iter::<WatchConfig>()
                .next()
                .and_then(Result::ok);
            if let Some(config) = config {
                visitor_id = visitor_id.or(config.visitor_id);
                signature_timestamp = signature_timestamp.or(config.signature_timestamp);
            }
        }

        let visitor_id = visitor_id
            .or_else(|| {
                let capture = VISITOR.captures(html)?;
                serde_json::from_str::<String>(&capture[1]).ok()
            })
            .filter(|value| !value.is_empty() && value.len() <= 2048)
            .and_then(|value| {
                let mut header = HeaderValue::from_str(&value).ok()?;
                header.set_sensitive(true);
                Some(header)
            });
        let script_url = SCRIPT
            .captures_iter(html)
            .filter_map(|capture| serde_json::from_str::<String>(&capture[1]).ok())
            .find_map(|path| super::player_script_url(&path));

        Self {
            visitor_id,
            signature_timestamp,
            script_url,
        }
    }
}

#[derive(Deserialize)]
struct WatchConfig {
    #[serde(rename = "VISITOR_DATA")]
    visitor_id: Option<String>,
    #[serde(rename = "STS")]
    signature_timestamp: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::Playability;

    #[test]
    fn classifies_the_specific_playability_denial_without_exposing_its_text() {
        let response = r#"{
            "status": "LOGIN_REQUIRED",
            "reason": "Video unavailable",
            "errorScreen": {"playerErrorMessageRenderer": {
                "subreason": {"runs": [{"text": "Sign in to confirm you’re not a bot. token=secret"}]}
            }}
        }"#;
        let playability: Playability = serde_json::from_str(response).expect("playability fixture");
        assert_eq!(playability.log_reason(), "bot_check");

        let unknown = r#"{"status":"UNPLAYABLE","reason":"https://example.com/?sig=secret"}"#;
        let playability: Playability = serde_json::from_str(unknown).expect("playability fixture");
        assert_eq!(playability.log_reason(), "unclassified");
    }
}
