//! Opens one track as an audio stream.
//!
//! The catalog lists download variants and is the only request that carries the
//! caller's token. Each variant points at a short-lived description of the file.
//! That description and the file itself are fetched without the token. A redirect
//! is followed only when the next hop stays on a Yandex host, or on the configured
//! catalog origin used by tests.

use std::{io, time::Duration};

use futures_util::StreamExt;
use http::{
    HeaderValue,
    header::{ACCEPT, CONTENT_TYPE},
};
use md5::{Digest, Md5};
use mime::Mime;
use reqwest::redirect::Policy;
use serde::Deserialize;
use url::Url;
use volna_core::AudioStream;

use crate::YandexMusic;
use crate::error::Failure;
use crate::link::TrackLink;
use crate::upstream::{
    MAX_BODY, REQUEST_TIMEOUT, UPSTREAM_USER_AGENT, read_limited, redacted_transport_failure,
    same_origin, status_failure, transport_failure, with_catalog_headers,
};

/// Public salt the catalog uses when it signs an mp3 location.
///
/// It is part of the file URL, not a caller credential.
const SIGN_SALT: &str = "XGRlBW9FXlekgbPrRHuSiA";

/// A download description is a small XML document. Anything larger is not one.
const XML_LIMIT: usize = 64 * 1024;

/// How long a quiet audio socket may sit between chunks.
///
/// There is no deadline for the whole file: a long track would be cut off. This
/// only ends a transfer that has stopped producing bytes.
const AUDIO_READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn build_media_client(
    base: &Url,
    route: &volna_core::OutboundRoute,
) -> reqwest::Result<reqwest::Client> {
    let allowed = base.clone();
    route
        .apply(reqwest::Client::builder())
        .user_agent(UPSTREAM_USER_AGENT)
        .connect_timeout(REQUEST_TIMEOUT)
        .read_timeout(AUDIO_READ_TIMEOUT)
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .redirect(Policy::custom(move |attempt| {
            // The description host often answers with one hop to the CDN, and that
            // CDN may hop once more. The path of either URL is a signature, so only
            // the scheme and host are logged when a hop is refused.
            if media_destination(&allowed, attempt.url()) && attempt.previous().len() < 4 {
                attempt.follow()
            } else {
                log::warn!(
                    "yandex.music.audio.failed reason=redirect scheme={} host={}",
                    attempt.url().scheme(),
                    attempt.url().host_str().unwrap_or("-")
                );
                attempt.error("unexpected redirect")
            }
        }))
        .build()
}

impl YandexMusic {
    pub(super) async fn open_track(
        &self,
        authorization: HeaderValue,
        link: &TrackLink<'_>,
    ) -> Result<AudioStream, Failure> {
        let variant = self.fetch_variant(authorization, link.track_id()).await?;
        let info_url = media_url(&self.base, &variant.download_info_url)?;
        let file = self.fetch_file_ref(info_url).await?;
        let file_url = direct_link(&self.base, &file)?;
        self.open_file(file_url, variant.codec).await
    }

    async fn fetch_variant(
        &self,
        authorization: HeaderValue,
        track_id: &str,
    ) -> Result<Variant, Failure> {
        let url = download_info_url(&self.base, track_id)?;
        let response = with_catalog_headers(self.catalog.get(url), authorization)
            .send()
            .await
            .map_err(transport_failure)?;
        let response = ensure_success(response)?;

        let body = read_limited(response, MAX_BODY, transport_failure).await?;
        let envelope: Envelope = serde_json::from_slice(&body).map_err(|err| {
            log::debug!("yandex.music.audio.failed reason=decode error={err}");
            Failure::BadResponse
        })?;
        let listed = envelope
            .result
            .unwrap_or_default()
            .into_iter()
            .filter_map(Variant::from_wire);
        choose_variant(listed)
    }

    async fn fetch_file_ref(&self, url: Url) -> Result<FileRef, Failure> {
        let response = self
            .media
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .header(ACCEPT, HeaderValue::from_static("application/xml"))
            .send()
            .await
            .map_err(redacted_transport_failure)?;
        let response = ensure_success(response)?;

        let body = read_limited(response, XML_LIMIT, redacted_transport_failure).await?;
        let text = std::str::from_utf8(&body).map_err(|_| {
            log::warn!("yandex.music.audio.failed reason=xml");
            Failure::BadResponse
        })?;
        parse_file_ref(text).inspect_err(|_| {
            log::warn!("yandex.music.audio.failed reason=xml");
        })
    }

    async fn open_file(&self, url: Url, codec: Codec) -> Result<AudioStream, Failure> {
        let response = self
            .media
            .get(url)
            .header(ACCEPT, HeaderValue::from_static("audio/*"))
            .send()
            .await
            .map_err(redacted_transport_failure)?;
        let status = response.status();
        let response = ensure_success(response)?;

        let content_type = audio_mime(response.headers().get(CONTENT_TYPE), codec);
        let content_length = response.content_length();
        let length_field = content_length
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "-".into());
        log::info!(
            "yandex.music.audio.opened codec={} mime={} length={length_field} status={}",
            codec.as_str(),
            content_type.essence_str(),
            status.as_u16()
        );

        // The body stays on the socket until the caller polls. Dropping the
        // stream drops this response and stops the read.
        let chunks = response.bytes_stream().map(audio_chunk);
        Ok(AudioStream::new(content_type, content_length, chunks))
    }
}

fn audio_chunk<T>(chunk: Result<T, reqwest::Error>) -> io::Result<T> {
    chunk.map_err(|_| io::Error::other("yandex audio read failed"))
}

fn download_info_url(base: &Url, track_id: &str) -> Result<Url, Failure> {
    let mut url = base.clone();
    url.set_path(&format!("/tracks/{track_id}/download-info"));
    url.set_query(None);
    url.set_fragment(None);
    if same_origin(base, &url) {
        Ok(url)
    } else {
        Err(Failure::Unavailable)
    }
}

fn choose_variant(variants: impl IntoIterator<Item = Variant>) -> Result<Variant, Failure> {
    variants
        .into_iter()
        .max_by_key(variant_rank)
        .ok_or(Failure::NotFound)
}

/// Full tracks outrank previews. Within that, a higher bitrate wins, and mp3
/// wins a tie because the signed URL is an mp3 location.
fn variant_rank(variant: &Variant) -> (bool, u32, bool) {
    (
        !variant.preview,
        variant.bitrate_in_kbps,
        variant.codec.is_mp3(),
    )
}

fn media_url(base: &Url, raw: &str) -> Result<Url, Failure> {
    let mut url = Url::parse(raw.trim()).map_err(|_| Failure::BadResponse)?;
    url.set_fragment(None);
    if media_destination(base, &url) {
        Ok(url)
    } else {
        log::warn!("yandex.music.audio.failed reason=unexpected_host");
        Err(Failure::BadResponse)
    }
}

fn parse_file_ref(xml: &str) -> Result<FileRef, Failure> {
    let host = xml_text(xml, "host")?;
    let path = xml_text(xml, "path")?;
    let ts = xml_text(xml, "ts")?;
    let s = xml_text(xml, "s")?;
    // The description is only worth signing when every field can be placed in
    // a URL without changing its meaning. A rejected field is a bad document,
    // not a file we then refuse at request time.
    if is_host_name(&host) && valid_path(&path) && valid_token(&ts) && valid_token(&s) {
        Ok(FileRef { host, path, ts, s })
    } else {
        Err(Failure::BadResponse)
    }
}

fn xml_text(xml: &str, tag: &str) -> Result<String, Failure> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = xml.find(&open) else {
        return Err(Failure::BadResponse);
    };
    let rest = &xml[start + open.len()..];
    let Some(end) = rest.find(&close) else {
        return Err(Failure::BadResponse);
    };
    let raw = rest[..end].trim();
    if raw.is_empty() || raw.contains('<') || raw.contains('>') {
        return Err(Failure::BadResponse);
    }
    decode_entities(raw)
}

fn decode_entities(raw: &str) -> Result<String, Failure> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(end) = rest.find(';') else {
            return Err(Failure::BadResponse);
        };
        let decoded = match &rest[..=end] {
            "&amp;" => "&",
            "&lt;" => "<",
            "&gt;" => ">",
            "&quot;" => "\"",
            "&apos;" => "'",
            _ => return Err(Failure::BadResponse),
        };
        out.push_str(decoded);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn direct_link(base: &Url, file: &FileRef) -> Result<Url, Failure> {
    let sign = sign_path(&file.path, &file.s);
    let url = if base
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case(&file.host))
    {
        // Tests serve the catalog and the file from one listener. A Yandex
        // file host does not match the catalog host and takes the https branch.
        let mut url = base.clone();
        url.set_path(&format!(
            "/get-mp3/{sign}/{ts}{path}",
            ts = file.ts,
            path = file.path
        ));
        url.set_query(None);
        url.set_fragment(None);
        url
    } else if is_yandex_host(&file.host) {
        let raw = format!(
            "https://{host}/get-mp3/{sign}/{ts}{path}",
            host = file.host,
            ts = file.ts,
            path = file.path
        );
        Url::parse(&raw).map_err(|_| Failure::BadResponse)?
    } else {
        log::warn!("yandex.music.audio.failed reason=unexpected_host");
        return Err(Failure::BadResponse);
    };

    if media_destination(base, &url) {
        Ok(url)
    } else {
        log::warn!("yandex.music.audio.failed reason=file_url");
        Err(Failure::BadResponse)
    }
}

fn sign_path(path: &str, s: &str) -> String {
    let mut material = String::with_capacity(SIGN_SALT.len() + path.len() + s.len());
    material.push_str(SIGN_SALT);
    material.push_str(path.strip_prefix('/').unwrap_or(path));
    material.push_str(s);
    format!("{:x}", Md5::digest(material.as_bytes()))
}

fn media_destination(base: &Url, url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if same_origin(base, url) {
        return true;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    url.scheme() == "https" && url.port().is_none() && is_host_name(host) && is_yandex_host(host)
}

/// Public Yandex hosts that serve the file description and the audio.
///
/// `storage.yandex.net` is the host named in the description. The file request
/// then redirects to a CDN such as `strm.yandex.net`. The match is
/// ASCII-case-insensitive. The label in front of a public suffix must be its
/// own dot-separated label, so `notyandex.net` and `yandex.net.evil.example`
/// do not pass. Non-ASCII text is rejected before the suffix is sliced.
fn is_yandex_host(host: &str) -> bool {
    if !host.is_ascii() {
        return false;
    }
    const ROOTS: [&str; 3] = ["yandex.net", "yandex.ru", "yandex.com"];
    ROOTS.iter().any(|root| {
        host.eq_ignore_ascii_case(root)
            || host.len() > root.len()
                && host.as_bytes()[host.len() - root.len() - 1] == b'.'
                && host[host.len() - root.len()..].eq_ignore_ascii_case(root)
    })
}

fn is_host_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['-', '.'])
        && !host.ends_with(['-', '.'])
        && !host.contains("..")
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() > 1
        && path.split('/').all(|segment| segment != "..")
        && path.bytes().all(is_path_byte)
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+' | b'=')
        })
}

fn is_path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'+' | b'=' | b'%')
}

fn audio_mime(header: Option<&HeaderValue>, codec: Codec) -> Mime {
    if let Some(parsed) = header
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.parse::<Mime>().ok())
        .filter(|parsed| parsed.type_() == mime::AUDIO)
    {
        return parsed;
    }
    let raw = match codec {
        Codec::Aac => "audio/aac",
        Codec::Flac => "audio/flac",
        Codec::Mp3 | Codec::Unknown => "audio/mpeg",
    };
    media_type(raw)
}

fn ensure_success(response: reqwest::Response) -> Result<reqwest::Response, Failure> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        log_status(status);
        Err(audio_status(status))
    }
}

fn media_type(raw: &'static str) -> Mime {
    raw.parse()
        .unwrap_or_else(|_| panic!("{raw} is a valid media type"))
}

fn audio_status(status: reqwest::StatusCode) -> Failure {
    // The signed location expires about a minute after download info is issued.
    if status.as_u16() == 410 {
        Failure::Unavailable
    } else {
        status_failure(status)
    }
}

fn log_status(status: reqwest::StatusCode) {
    if matches!(status.as_u16(), 401 | 403 | 404 | 410) {
        log::debug!("yandex.music.audio.finished status={}", status.as_u16());
    } else {
        log::warn!(
            "yandex.music.audio.failed reason=status status={}",
            status.as_u16()
        );
    }
}

#[derive(Debug, Deserialize)]
struct Envelope {
    result: Option<Vec<WireVariant>>,
}

/// One catalog row before it is known to be requestable.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireVariant {
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate_in_kbps: i64,
    #[serde(default)]
    preview: bool,
    #[serde(default)]
    download_info_url: String,
}

/// Codec names the MIME fallback understands.
///
/// The signed file URL is always an mp3 location, so an unrecognized name
/// still falls back to `audio/mpeg`. Ranking treats only [`Codec::Mp3`] as mp3,
/// including when the catalog writes the name in another ASCII case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Mp3,
    Aac,
    Flac,
    Unknown,
}

impl Codec {
    fn parse(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("mp3") {
            Self::Mp3
        } else if raw.eq_ignore_ascii_case("aac") {
            Self::Aac
        } else if raw.eq_ignore_ascii_case("flac") {
            Self::Flac
        } else {
            Self::Unknown
        }
    }

    fn is_mp3(self) -> bool {
        matches!(self, Self::Mp3)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Aac => "aac",
            Self::Flac => "flac",
            Self::Unknown => "unknown",
        }
    }
}

/// One download option this adapter can request.
struct Variant {
    codec: Codec,
    bitrate_in_kbps: u32,
    preview: bool,
    download_info_url: String,
}

impl Variant {
    /// Keeps a listed row that names a bitrate and a download URL.
    ///
    /// A negative bitrate, a bitrate that does not fit the ranking key, or a
    /// blank URL cannot be requested. That row is skipped so another option
    /// can still be chosen.
    fn from_wire(wire: WireVariant) -> Option<Self> {
        let bitrate_in_kbps = u32::try_from(wire.bitrate_in_kbps).ok()?;
        if wire.download_info_url.trim().is_empty() {
            return None;
        }
        Some(Self {
            codec: Codec::parse(&wire.codec),
            bitrate_in_kbps,
            preview: wire.preview,
            download_info_url: wire.download_info_url,
        })
    }
}

/// Host, path, and signature fields taken from a download description.
///
/// The constructor rejects a field that cannot be placed in a URL unchanged.
/// Whether that host is allowed to receive the file request is a separate
/// check: tests serve the file from the catalog origin, which is not a Yandex
/// media host.
struct FileRef {
    host: String,
    path: String,
    ts: String,
    s: String,
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::StreamExt;
    use http::HeaderValue;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::oneshot,
        time::timeout,
    };
    use url::Url;
    use volna_core::{Provider, ResolveError};

    use super::{
        Codec, Variant, WireVariant, audio_mime, choose_variant, direct_link, media_url,
        parse_file_ref,
    };
    use crate::YandexMusic;

    const FILE_PATH: &str =
        "/get-mp3/d4ae3fd75fc4bcbb82963961e665ae1d/1700000000/rmusic/test-track";
    const AUDIO: &[u8] = b"ID3-rest";

    #[test]
    fn signs_the_file_url_the_way_the_catalog_expects() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let file = parse_file_ref(
            "<download-info><host>s1.storage.yandex.net</host><path>/rmusic/test-track</path><ts>1700000000</ts><s>fixture-s</s></download-info>",
        )
        .expect("file ref");
        let url = direct_link(&base, &file).expect("direct link");
        assert_eq!(
            url.as_str(),
            "https://s1.storage.yandex.net/get-mp3/d4ae3fd75fc4bcbb82963961e665ae1d/1700000000/rmusic/test-track"
        );
    }

    #[test]
    fn keeps_reserved_characters_in_the_file_path() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let file = parse_file_ref(
            "<download-info><host>s1.storage.yandex.net</host><path>/rmusic/ab+c=</path><ts>1700000000</ts><s>fixture-s</s></download-info>",
        )
        .expect("file ref");
        let url = direct_link(&base, &file).expect("direct link");
        assert!(url.path().ends_with("/rmusic/ab+c="), "{}", url.path());
    }

    #[test]
    fn signs_a_cdn_host() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let file = parse_file_ref(
            "<download-info><host>s3.strm.yandex.net</host><path>/rmusic/test-track</path><ts>1700000000</ts><s>fixture-s</s></download-info>",
        )
        .expect("file ref");
        let url = direct_link(&base, &file).expect("direct link");
        assert_eq!(url.host_str(), Some("s3.strm.yandex.net"));
        assert!(url.path().starts_with("/get-mp3/"));
    }

    #[test]
    fn rejects_a_file_host_outside_yandex() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let file = parse_file_ref(
            "<download-info><host>evil.example</host><path>/rmusic/test-track</path><ts>1</ts><s>s</s></download-info>",
        )
        .expect("file ref");
        assert!(direct_link(&base, &file).is_err());
    }

    #[test]
    fn accepts_a_storage_download_url_and_rejects_anything_else() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let stored = media_url(
            &base,
            "https://storage.mds.yandex.net/file-download-info/1?sign=abc&ts=1",
        )
        .expect("storage url");
        assert_eq!(stored.query(), Some("sign=abc&ts=1"));

        assert!(
            media_url(&base, "https://s3.strm.yandex.net/music/track").is_ok(),
            "cdn host"
        );
        assert!(media_url(&base, "http://storage.mds.yandex.net/file").is_err());
        assert!(media_url(&base, "https://evil.example/file").is_err());
        assert!(media_url(&base, "https://notyandex.net/file").is_err());
        assert!(media_url(&base, "https://yandex.net.evil.example/file").is_err());
        assert!(media_url(&base, "https://NOTYANDEX.NET/file").is_err());
        assert!(media_url(&base, "https://S1.STORAGE.YANDEX.NET/file").is_ok());
        assert!(media_url(&base, "https://user:pass@s1.storage.yandex.net/file").is_err());

        let mock = Url::parse("http://127.0.0.1:9").expect("mock origin");
        assert!(media_url(&mock, "http://127.0.0.1:9/file-info").is_ok());
        assert!(media_url(&mock, "http://127.0.0.1:10/file-info").is_err());
    }

    #[test]
    fn prefers_a_full_mp3_over_a_louder_preview() {
        let variants = vec![
            variant("MP3", 192, false, "https://storage.mds.yandex.net/mp3"),
            variant("mp3", 320, true, "https://storage.mds.yandex.net/preview"),
            variant("AAC", 192, false, "https://storage.mds.yandex.net/aac"),
        ];
        let chosen = choose_variant(variants).expect("variant");
        assert_eq!(
            chosen.download_info_url,
            "https://storage.mds.yandex.net/mp3"
        );

        let preview_only = vec![variant(
            "mp3",
            64,
            true,
            "https://storage.mds.yandex.net/preview",
        )];
        let chosen = choose_variant(preview_only).expect("preview");
        assert!(chosen.preview);

        assert!(choose_variant(Vec::new()).is_err());
    }

    #[test]
    fn skips_a_listed_row_that_cannot_be_requested() {
        let listed: Vec<WireVariant> = serde_json::from_str(
            r#"[
                {"codec":"mp3","bitrateInKbps":-1,"downloadInfoUrl":"https://storage.mds.yandex.net/neg"},
                {"codec":"mp3","bitrateInKbps":192,"downloadInfoUrl":"  "},
                {"codec":"MP3","bitrateInKbps":128,"preview":false,"downloadInfoUrl":"https://storage.mds.yandex.net/ok"}
            ]"#,
        )
        .expect("variants");
        let chosen =
            choose_variant(listed.into_iter().filter_map(Variant::from_wire)).expect("variant");
        assert_eq!(
            chosen.download_info_url,
            "https://storage.mds.yandex.net/ok"
        );
        assert_eq!(chosen.codec, Codec::Mp3);
    }

    #[test]
    fn rejects_a_file_path_that_climbs_out_of_its_directory() {
        let xml = "<download-info><host>s1.storage.yandex.net</host><path>/rmusic/../secret</path><ts>1</ts><s>s</s></download-info>";
        assert!(parse_file_ref(xml).is_err());
    }

    #[test]
    fn accepts_a_mixed_case_storage_host() {
        let base = Url::parse("https://api.music.yandex.net").expect("api origin");
        let file = parse_file_ref(
            "<download-info><host>S1.Storage.Yandex.Net</host><path>/rmusic/test-track</path><ts>1700000000</ts><s>fixture-s</s></download-info>",
        )
        .expect("file ref");
        let url = direct_link(&base, &file).expect("direct link");
        assert_eq!(url.host_str(), Some("s1.storage.yandex.net"));
        assert!(url.path().starts_with("/get-mp3/"));
    }

    #[test]
    fn uses_an_audio_content_type_and_otherwise_the_codec() {
        let aac = HeaderValue::from_static("audio/aac");
        assert_eq!(
            audio_mime(Some(&aac), Codec::Mp3).essence_str(),
            "audio/aac"
        );
        let bytes = HeaderValue::from_static("application/octet-stream");
        assert_eq!(
            audio_mime(Some(&bytes), Codec::Mp3).essence_str(),
            "audio/mpeg"
        );
        assert_eq!(
            audio_mime(None, Codec::parse("AAC")).essence_str(),
            "audio/aac"
        );
        assert_eq!(
            audio_mime(None, Codec::parse("FLAC")).essence_str(),
            "audio/flac"
        );
        assert_eq!(
            audio_mime(None, Codec::parse("opus")).essence_str(),
            "audio/mpeg"
        );
    }

    #[tokio::test]
    async fn streams_the_file_without_sending_the_token_to_storage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let origin = format!("http://{address}");
        let (release, released) = oneshot::channel();
        let origin_for_task = origin.clone();
        let recorded =
            tokio::spawn(async move { serve_track(&listener, &origin_for_task, released).await });

        let provider = YandexMusic::with_base(Url::parse(&origin).expect("mock origin"));
        let url = Url::parse("https://music.yandex.ru/album/10/track/20").expect("link");
        let header = HeaderValue::from_static("secret-token");
        let audio = timeout(
            Duration::from_secs(2),
            provider.open_audio(&url, Some(&header)),
        )
        .await
        .expect("open waited for the whole file")
        .expect("audio");

        assert_eq!(audio.content_type().essence_str(), "audio/mpeg");
        assert_eq!(audio.content_length(), Some(AUDIO.len() as u64));
        release.send(()).expect("release body");
        let body = timeout(Duration::from_secs(2), collect(audio))
            .await
            .expect("read timed out")
            .expect("chunks");
        assert_eq!(body, AUDIO);

        let requests = timeout(Duration::from_secs(2), recorded)
            .await
            .expect("server timed out")
            .expect("server task");
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(requests[0].starts_with("GET /tracks/20/download-info HTTP/1.1"));
        assert!(
            requests[0].contains("authorization: OAuth secret-token")
                || requests[0]
                    .to_ascii_lowercase()
                    .contains("authorization: oauth secret-token")
        );
        assert!(
            !requests[0]
                .split_once("\r\n")
                .expect("line")
                .0
                .contains("secret-token")
        );
        assert!(requests[1].starts_with("GET /file-info HTTP/1.1"));
        assert!(requests[2].starts_with(&format!("GET {FILE_PATH} HTTP/1.1")));
        for request in &requests[1..] {
            assert!(
                !request.to_ascii_lowercase().contains("secret-token"),
                "{request}"
            );
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
        }
    }

    #[tokio::test]
    async fn does_not_follow_a_storage_redirect_off_host() {
        let trap = TcpListener::bind("127.0.0.1:0").await.expect("trap");
        let trap_addr = trap.local_addr().expect("trap address");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let origin = format!("http://{address}");
        let location = format!("http://{trap_addr}/steal");
        let origin_for_task = origin.clone();
        let recorded = tokio::spawn(async move {
            let mut requests = Vec::new();
            for step in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let raw = read_request(&mut socket).await;
                let response = if step == 0 {
                    download_info(&origin_for_task)
                } else {
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    )
                };
                requests.push(raw);
                socket.write_all(response.as_bytes()).await.expect("write");
                let _ = socket.shutdown().await;
            }
            requests
        });

        let provider = YandexMusic::with_base(Url::parse(&origin).expect("mock origin"));
        let url = Url::parse("https://music.yandex.ru/track/20").expect("link");
        let header = HeaderValue::from_static("secret-token");
        let err = match provider.open_audio(&url, Some(&header)).await {
            Ok(_) => panic!("redirect should fail"),
            Err(err) => err,
        };
        assert!(matches!(err, ResolveError::Upstream("yandex_unavailable")));

        let followed = timeout(Duration::from_millis(200), trap.accept()).await;
        assert!(
            followed.is_err(),
            "file request reached the redirect target"
        );
        let requests = recorded.await.expect("server task");
        assert_eq!(requests.len(), 2);
        assert!(!requests[1].to_ascii_lowercase().contains("secret-token"));
    }

    #[tokio::test]
    async fn reports_a_rejected_token_from_download_info() {
        let err = open_once(401, r#"{"error":"unauthorized"}"#).await;
        assert!(matches!(
            err,
            ResolveError::RejectedCredentials("invalid_yandex_token")
        ));
    }

    #[tokio::test]
    async fn reports_a_missing_variant_list() {
        let err = open_once(200, r#"{"result":[]}"#).await;
        assert!(matches!(err, ResolveError::NotFound("yandex_not_found")));
    }

    #[tokio::test]
    async fn reports_an_unreadable_download_document() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let origin = format!("http://{address}");
        let origin_for_task = origin.clone();
        let recorded = tokio::spawn(async move {
            for step in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let _ = read_request(&mut socket).await;
                let response = if step == 0 {
                    download_info(&origin_for_task)
                } else {
                    http_response(200, "application/xml", "<download-info></download-info>")
                };
                socket.write_all(response.as_bytes()).await.expect("write");
                let _ = socket.shutdown().await;
            }
        });

        let provider = YandexMusic::with_base(Url::parse(&origin).expect("mock origin"));
        let url = Url::parse("https://music.yandex.ru/track/20").expect("link");
        let header = HeaderValue::from_static("secret-token");
        let err = match provider.open_audio(&url, Some(&header)).await {
            Ok(_) => panic!("bad xml should fail"),
            Err(err) => err,
        };
        assert!(matches!(err, ResolveError::Upstream("yandex_bad_response")));
        recorded.await.expect("server task");
    }

    fn variant(codec: &str, bitrate: u32, preview: bool, url: &str) -> Variant {
        Variant {
            codec: Codec::parse(codec),
            bitrate_in_kbps: bitrate,
            preview,
            download_info_url: url.to_owned(),
        }
    }

    async fn collect(mut audio: volna_core::AudioStream) -> Result<Vec<u8>, &'static str> {
        let mut body = Vec::new();
        while let Some(chunk) = audio.next().await {
            body.extend_from_slice(&chunk.map_err(|_| "read")?);
        }
        Ok(body)
    }

    async fn open_once(status: u16, body: &str) -> ResolveError {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let body = body.to_owned();
        let recorded = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let _ = read_request(&mut socket).await;
            let response = http_response(status, "application/json", &body);
            socket.write_all(response.as_bytes()).await.expect("write");
            let _ = socket.shutdown().await;
        });
        let provider =
            YandexMusic::with_base(Url::parse(&format!("http://{address}")).expect("mock origin"));
        let url = Url::parse("https://music.yandex.ru/track/20").expect("link");
        let header = HeaderValue::from_static("secret-token");
        let err = match provider.open_audio(&url, Some(&header)).await {
            Ok(_) => panic!("download info should fail"),
            Err(err) => err,
        };
        recorded.await.expect("server task");
        err
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proxy_routes_catalog_description_and_media_and_isolates_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let route = format!("http://user:secret@{address}").parse().unwrap();
        let (release, released) = oneshot::channel();
        let server =
            tokio::spawn(
                async move { serve_track(&listener, "http://127.0.0.1:1", released).await },
            );
        let provider =
            YandexMusic::with_base_and_transport(Url::parse("http://127.0.0.1:1").unwrap(), &route)
                .unwrap();
        let link = Url::parse("https://music.yandex.ru/track/20").unwrap();
        let token = HeaderValue::from_static("origin-token");
        let audio = timeout(
            Duration::from_secs(3),
            provider.open_audio(&link, Some(&token)),
        )
        .await
        .unwrap()
        .unwrap();
        release.send(()).unwrap();
        assert_eq!(collect(audio).await.unwrap(), AUDIO);
        let requests = timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(requests.len(), 3);
        for (index, request) in requests.iter().enumerate() {
            assert!(request.starts_with("GET http://127.0.0.1:1/"));
            let request = request.to_ascii_lowercase();
            assert!(request.contains("proxy-authorization: basic "));
            assert_eq!(request.contains("origin-token"), index == 0);
        }
    }

    async fn serve_track(
        listener: &TcpListener,
        origin: &str,
        released: oneshot::Receiver<()>,
    ) -> Vec<String> {
        let mut released = Some(released);
        let mut requests = Vec::new();
        while requests.len() < 3 {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let _ = socket.set_nodelay(true);
            let raw = read_request(&mut socket).await;
            let target = request_target(&raw);
            let target = Url::parse(target)
                .map(|url| url.path().to_owned())
                .unwrap_or_else(|_| target.to_owned());
            requests.push(raw);
            if target.starts_with("/get-mp3/") {
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: audio/mpeg\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    AUDIO.len()
                );
                socket.write_all(head.as_bytes()).await.expect("headers");
                socket.flush().await.expect("flush headers");
                if let Some(gate) = released.take() {
                    let _ = gate.await;
                }
                socket.write_all(AUDIO).await.expect("body");
            } else if target.starts_with("/tracks/") {
                let response = download_info(origin);
                socket.write_all(response.as_bytes()).await.expect("write");
            } else if target == "/file-info" {
                let xml = "<download-info><host>127.0.0.1</host><path>/rmusic/test-track</path><ts>1700000000</ts><s>fixture-s</s></download-info>";
                let response = http_response(200, "application/xml", xml);
                socket.write_all(response.as_bytes()).await.expect("write");
            } else {
                let response = http_response(500, "text/plain", "unexpected");
                socket.write_all(response.as_bytes()).await.expect("write");
            }
            let _ = socket.shutdown().await;
        }
        requests
    }

    fn download_info(origin: &str) -> String {
        let body = format!(
            r#"{{"result":[{{"codec":"mp3","bitrateInKbps":320,"preview":true,"downloadInfoUrl":"{origin}/preview-info"}},{{"codec":"aac","bitrateInKbps":192,"preview":false,"downloadInfoUrl":"{origin}/full-aac"}},{{"codec":"mp3","bitrateInKbps":192,"preview":false,"downloadInfoUrl":"{origin}/file-info"}}]}}"#
        );
        http_response(200, "application/json", &body)
    }

    fn http_response(status: u16, content_type: &str, body: &str) -> String {
        let reason = match status {
            200 => "OK",
            401 => "Unauthorized",
            _ => "Error",
        };
        format!(
            "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        loop {
            if let Some(size) = complete_request(&buf) {
                return String::from_utf8(buf[..size].to_vec()).expect("http request is ascii");
            }
            let read = socket.read(&mut tmp).await.expect("read");
            if read == 0 {
                return String::from_utf8(buf).expect("http request is ascii");
            }
            buf.extend_from_slice(&tmp[..read]);
        }
    }

    fn complete_request(buf: &[u8]) -> Option<usize> {
        let end = buf.windows(4).position(|window| window == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&buf[..end]).ok()?;
        let length = content_length(head)?;
        let size = end + 4 + length;
        (buf.len() >= size).then_some(size)
    }

    fn content_length(head: &str) -> Option<usize> {
        for line in head.lines() {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if name.eq_ignore_ascii_case("content-length") {
                return value.trim().parse().ok();
            }
        }
        Some(0)
    }

    fn request_target(raw: &str) -> &str {
        raw.split_once("\r\n")
            .and_then(|(line, _)| line.split_whitespace().nth(1))
            .unwrap_or("")
    }
}
