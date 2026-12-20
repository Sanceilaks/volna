//! Public playlist pages and their browse continuations.

use std::{collections::HashSet, time::Instant};

use serde::Deserialize;
use serde_json::Value;
use url::Url;
use volna_core::{Metadata, ResolveError};

use super::{
    BAD_PATH, BAD_RESPONSE, YouTube,
    diagnostics::Request,
    document, initial_data,
    link::{album_browse_id, valid_video_id},
};

const WEB_CLIENT_VERSION: &str = "2.20261101.01.00";
const REMIX_CLIENT_VERSION: &str = "1.20261201.01.00";
const MAX_CONTINUATION_PAGES: usize = 100;
const MAX_TRACKS: usize = 10_000;
const MAX_PLAYLIST_ID_LENGTH: usize = 128;

impl YouTube {
    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
    ) -> Result<Option<Vec<Metadata>>, ResolveError> {
        let Some(id) = playlist_id(url)? else {
            return Ok(None);
        };
        let request = Request::start("-", "playlist");
        request
            .finish(self.playlist_tracks(request, &id).await)
            .map(|(_, tracks)| Some(tracks))
    }

    pub(super) async fn resolve_album(
        &self,
        url: &Url,
    ) -> Result<Option<volna_core::Album>, ResolveError> {
        let id = if let Some(browse_id) = album_browse_id(url)? {
            Some(browse_id)
        } else {
            match playlist_id(url)? {
                Some(id) if id.starts_with("OLAK5uy_") => Some(id),
                _ => None,
            }
        };
        let Some(id) = id else {
            return Ok(None);
        };
        let request = Request::start("-", "album");
        let result = async {
            let id = if id.starts_with("OLAK5uy_") {
                id
            } else {
                self.album_playlist_id(request, &id).await?
            };
            let (name, tracks) = self.playlist_tracks(request, &id).await?;
            Ok(volna_core::Album {
                name,
                tracks: tracks
                    .into_iter()
                    .map(|metadata| volna_core::SearchTrack {
                        url: format!("https://www.youtube.com/watch?v={}", metadata.id),
                        metadata,
                    })
                    .collect(),
            })
        }
        .await;
        request.finish(result).map(Some)
    }

    async fn album_playlist_id(
        &self,
        request: Request<'_>,
        browse_id: &str,
    ) -> Result<String, ResolveError> {
        let body = serde_json::json!({
            "context": {"client": {
                "clientName": "WEB_REMIX",
                "clientVersion": REMIX_CLIENT_VERSION,
                "hl": "en"
            }},
            "browseId": browse_id
        });
        let builder = self
            .http
            .post(self.browse_endpoint())
            .header(http::header::ORIGIN, self.web_origin())
            .header("X-YouTube-Client-Name", "67")
            .header("X-YouTube-Client-Version", REMIX_CLIENT_VERSION)
            .json(&body);
        let bytes = self.playlist_document(request, builder).await?;
        let data: Value = serde_json::from_slice(&bytes).map_err(|_| BAD_RESPONSE)?;
        album_playlist_id(&data)
    }

    fn browse_endpoint(&self) -> Url {
        let mut endpoint = self.web.clone();
        endpoint.set_path("/youtubei/v1/browse");
        endpoint.set_query(Some("prettyPrint=false"));
        endpoint
    }

    fn web_origin(&self) -> String {
        self.web.origin().ascii_serialization()
    }

    async fn playlist_tracks(
        &self,
        request: Request<'_>,
        id: &str,
    ) -> Result<(String, Vec<Metadata>), ResolveError> {
        let (mut page, client) = self.playlist_first_page(request, id).await?;
        let name = page
            .name
            .take()
            .unwrap_or_else(|| "YouTube Music album".into());
        let expected = page.expected;
        let mut entries = 0_usize;
        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        loop {
            entries = entries.checked_add(page.entries).ok_or(BAD_RESPONSE)?;
            if entries > MAX_TRACKS {
                return Err(BAD_RESPONSE);
            }
            append_tracks(&mut tracks, page.tracks)?;
            let Some(token) = page.continuation else {
                if expected.is_some_and(|count| count != entries) {
                    return Err(ResolveError::Upstream("youtube_collection_incomplete"));
                }
                return Ok((name, tracks));
            };
            record_continuation(&mut seen, &token)?;
            page = self.playlist_continuation(request, &token, &client).await?;
        }
    }

    async fn playlist_first_page(
        &self,
        request: Request<'_>,
        id: &str,
    ) -> Result<(PlaylistPage, BrowseClient), ResolveError> {
        let mut endpoint = self.web.clone();
        endpoint.set_path("/playlist");
        endpoint.query_pairs_mut().append_pair("list", id);
        let bytes = self
            .playlist_document(request, self.http.get(endpoint))
            .await?;
        let html = String::from_utf8_lossy(&bytes);
        let data = initial_data(&html)?;
        let mut page = page(initial_rows(&data)?)?;
        page.name = data
            .pointer("/metadata/playlistMetadataRenderer/title")
            .and_then(Value::as_str)
            .map(str::to_owned);
        page.expected = data.pointer("/sidebar/playlistSidebarRenderer/items/0/playlistSidebarPrimaryInfoRenderer/stats/0")
            .and_then(text).and_then(|text| {
                text.strip_suffix(" videos").or_else(|| text.strip_suffix(" video"))
                    .and_then(|number| number.replace(',', "").parse().ok())
            });
        Ok((page, BrowseClient::from_page(&html)))
    }

    async fn playlist_continuation(
        &self,
        request: Request<'_>,
        token: &str,
        client: &BrowseClient,
    ) -> Result<PlaylistPage, ResolveError> {
        let version = client.version.as_deref().unwrap_or(WEB_CLIENT_VERSION);
        let body = serde_json::json!({
            "context": {"client": {
                "clientName": "WEB", "clientVersion": version, "hl": "en",
                "visitorData": client.visitor_data
            }},
            "continuation": token
        });
        let builder = self
            .http
            .post(self.browse_endpoint())
            .header(http::header::ORIGIN, self.web_origin())
            .header("X-YouTube-Client-Name", "1")
            .header("X-YouTube-Client-Version", version)
            .json(&body);
        let bytes = self.playlist_document(request, builder).await?;
        let data: Value = serde_json::from_slice(&bytes).map_err(|_| BAD_RESPONSE)?;
        page(continuation_rows(&data)?)
    }

    async fn playlist_document(
        &self,
        request: Request<'_>,
        builder: reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, ResolveError> {
        let started = Instant::now();
        let response = builder
            .header(http::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            // Decline optional cookies on the anonymous playlist requests.
            .header(http::header::COOKIE, "SOCS=CAI")
            .send()
            .await
            .map_err(|error| request.transport("playlist", &error))?;
        document(response, request, "playlist", started).await
    }
}

#[derive(Default, Deserialize)]
struct BrowseClient {
    #[serde(rename = "INNERTUBE_CLIENT_VERSION")]
    version: Option<String>,
    #[serde(rename = "VISITOR_DATA")]
    visitor_data: Option<String>,
}

impl BrowseClient {
    fn from_page(html: &str) -> Self {
        html.split("ytcfg.set(")
            .skip(1)
            .filter_map(|config| {
                serde_json::Deserializer::from_str(config)
                    .into_iter::<Self>()
                    .next()?
                    .ok()
            })
            .find(|client| client.version.is_some())
            .unwrap_or_default()
    }
}

fn record_continuation(seen: &mut HashSet<String>, token: &str) -> Result<(), ResolveError> {
    // Keep an owned token after its page is consumed, to detect catalog loops.
    if seen.len() >= MAX_CONTINUATION_PAGES || !seen.insert(token.to_owned()) {
        return Err(BAD_RESPONSE);
    }
    Ok(())
}

fn append_tracks(tracks: &mut Vec<Metadata>, more: Vec<Metadata>) -> Result<(), ResolveError> {
    if more.len() > MAX_TRACKS.saturating_sub(tracks.len()) {
        return Err(BAD_RESPONSE);
    }
    tracks.extend(more);
    Ok(())
}

fn album_playlist_id(data: &Value) -> Result<String, ResolveError> {
    if data
        .get("alerts")
        .and_then(Value::as_array)
        .is_some_and(|alerts| {
            alerts.iter().any(|alert| {
                alert.pointer("/alertRenderer/type").and_then(Value::as_str) == Some("ERROR")
            })
        })
    {
        return Err(ResolveError::NotFound("youtube_not_found"));
    }
    if let Some(canonical) = data
        .pointer("/microformat/microformatDataRenderer/urlCanonical")
        .and_then(Value::as_str)
    {
        let url = Url::parse(canonical).map_err(|_| BAD_RESPONSE)?;
        if let Some(id) = playlist_id(&url)?
            && id.starts_with("OLAK5uy_")
        {
            return Ok(id);
        }
        return Err(BAD_RESPONSE);
    }
    if data.get("contents").is_none() {
        return Err(ResolveError::NotFound("youtube_not_found"));
    }
    Err(BAD_RESPONSE)
}

fn playlist_id(url: &Url) -> Result<Option<String>, ResolveError> {
    if !matches!(url.path(), "/playlist" | "/watch") && url.host_str() != Some("youtu.be") {
        return Ok(None);
    }
    let mut ids = url.query_pairs().filter(|(key, _)| key == "list");
    let Some((_, id)) = ids.next() else {
        return if url.path() == "/playlist" {
            Err(BAD_PATH)
        } else {
            Ok(None)
        };
    };
    if ids.next().is_some()
        || id.is_empty()
        || id.len() > MAX_PLAYLIST_ID_LENGTH
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(BAD_PATH);
    }
    Ok(Some(id.into_owned()))
}

fn initial_rows(data: &Value) -> Result<&[Value], ResolveError> {
    if data
        .get("alerts")
        .and_then(Value::as_array)
        .is_some_and(|alerts| {
            alerts.iter().any(|alert| {
                alert.pointer("/alertRenderer/type").and_then(Value::as_str) == Some("ERROR")
            })
        })
    {
        return Err(ResolveError::NotFound("youtube_not_found"));
    }
    let tabs = data
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array)
        .ok_or(BAD_RESPONSE)?;
    for tab in tabs {
        let sections = rows_at(tab, "/tabRenderer/content/sectionListRenderer/contents");
        let mut items = sections
            .iter()
            .flat_map(|section| rows_at(section, "/itemSectionRenderer/contents"));
        if let Some(rows) = items.clone().find_map(|item| {
            item.pointer("/playlistVideoListRenderer/contents")?
                .as_array()
        }) {
            return Ok(rows);
        }
        if items.any(|item| item.get("lockupViewModel").is_some()) {
            return Ok(sections);
        }
    }
    Err(BAD_RESPONSE)
}

fn rows_at<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn continuation_rows(data: &Value) -> Result<&[Value], ResolveError> {
    data.get("onResponseReceivedActions")
        .or_else(|| data.get("onResponseReceivedEndpoints"))
        .and_then(Value::as_array)
        .and_then(|actions| {
            actions.iter().find_map(|action| {
                action
                    .pointer("/appendContinuationItemsAction/continuationItems")
                    .and_then(Value::as_array)
            })
        })
        .map(Vec::as_slice)
        .ok_or(BAD_RESPONSE)
}

pub(super) fn text(value: &Value) -> Option<String> {
    value
        .get("simpleText")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            value
                .get("runs")?
                .as_array()?
                .iter()
                .map(|run| run.get("text")?.as_str())
                .collect::<Option<String>>()
        })
        .filter(|text| !text.trim().is_empty())
}

struct PlaylistPage {
    tracks: Vec<Metadata>,
    continuation: Option<String>,
    name: Option<String>,
    expected: Option<usize>,
    entries: usize,
}

fn page(rows: &[Value]) -> Result<PlaylistPage, ResolveError> {
    let mut tracks = Vec::new();
    let mut next = None;
    let mut entries = 0;
    for row in rows.iter().flat_map(|row| {
        row.pointer("/itemSectionRenderer/contents")
            .and_then(Value::as_array)
            .map_or_else(|| std::slice::from_ref(row), Vec::as_slice)
    }) {
        let token = row
            .get("continuationItemRenderer")
            .map(|item| item.pointer("/continuationEndpoint/continuationCommand/token"))
            .or_else(|| {
                row.get("continuationItemViewModel").map(|item| {
                    item.pointer("/continuationCommand/innertubeCommand/continuationCommand/token")
                })
            });
        if let Some(token) = token {
            let token = token
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
                .ok_or(BAD_RESPONSE)?;
            if next.replace(token.to_owned()).is_some() {
                return Err(BAD_RESPONSE);
            }
            continue;
        }
        let track = if let Some(video) = row.get("playlistVideoRenderer") {
            entries += 1;
            video_metadata(video)?
        } else if let Some(video) = row.get("lockupViewModel") {
            entries += 1;
            lockup_metadata(video)?
        } else if row.get("horizontalShelfViewModel").is_some() {
            // Browse can append a recommendation shelf after the playlist.
            continue;
        } else {
            return Err(BAD_RESPONSE);
        };
        if let Some(track) = track {
            tracks.push(track);
        }
    }
    Ok(PlaylistPage {
        tracks,
        continuation: next,
        name: None,
        expected: None,
        entries,
    })
}

fn lockup_metadata(video: &Value) -> Result<Option<Metadata>, ResolveError> {
    if video.get("contentType").and_then(Value::as_str) != Some("LOCKUP_CONTENT_TYPE_VIDEO") {
        return Ok(None);
    }
    let overlays = rows_at(video, "/contentImage/thumbnailViewModel/overlays");
    let duration_ms = overlays
        .iter()
        .flat_map(|overlay| rows_at(overlay, "/thumbnailBottomOverlayViewModel/badges"))
        .filter_map(|badge| badge.pointer("/thumbnailBadgeViewModel/text")?.as_str())
        .find_map(timestamp_ms);
    let Some(duration_ms) = duration_ms else {
        return Ok(None);
    };
    let metadata = video
        .pointer("/metadata/lockupMetadataViewModel")
        .ok_or(BAD_RESPONSE)?;
    let title = metadata
        .pointer("/title/content")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .ok_or(BAD_RESPONSE)?;
    let artist = metadata
        .pointer("/metadata/contentMetadataViewModel/metadataRows/0/metadataParts/0/text/content")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let id = video
        .get("contentId")
        .and_then(Value::as_str)
        .filter(|id| valid_video_id(id))
        .ok_or(BAD_RESPONSE)?;
    Ok(Some(track(id, title.to_owned(), artist, duration_ms)))
}

pub(super) fn timestamp_ms(text: &str) -> Option<u64> {
    let (minutes, seconds) = text.rsplit_once(':')?;
    let (hours, minutes) = minutes.rsplit_once(':').unwrap_or(("0", minutes));
    let hours = hours.parse::<u64>().ok()?;
    let minutes = minutes.parse::<u64>().ok()?;
    let seconds = seconds.parse::<u64>().ok()?;
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    hours
        .checked_mul(3600)?
        .checked_add(minutes * 60 + seconds)?
        .checked_mul(1000)
}

fn video_metadata(video: &Value) -> Result<Option<Metadata>, ResolveError> {
    // Deleted/private entries and live videos do not describe usable tracks.
    if video.get("isPlayable").and_then(Value::as_bool) == Some(false)
        || video.get("upcomingEventData").is_some()
        || video.get("lengthSeconds").is_none()
    {
        return Ok(None);
    }
    let id = video
        .get("videoId")
        .and_then(Value::as_str)
        .filter(|id| valid_video_id(id))
        .ok_or(BAD_RESPONSE)?;
    let title = video.get("title").and_then(text).ok_or(BAD_RESPONSE)?;
    let duration_ms = video
        .get("lengthSeconds")
        .and_then(Value::as_str)
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .and_then(|seconds| seconds.checked_mul(1000))
        .ok_or(BAD_RESPONSE)?;
    Ok(Some(track(
        id,
        title,
        video.get("shortBylineText").and_then(text),
        duration_ms,
    )))
}

fn track(id: &str, title: String, artist: Option<String>, duration_ms: u64) -> Metadata {
    Metadata {
        id: id.to_owned(),
        source: "youtube",
        title,
        artist,
        duration_ms: Some(duration_ms),
        artwork_url: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_video_lockups_and_their_browse_continuation() {
        let row = serde_json::json!({"lockupViewModel": {
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentId": "Dtbfj8uJyH4",
            "metadata": {"lockupMetadataViewModel": {
                "title": {"content": "Song"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [
                    {"metadataParts": [{"text": {"content": "Artist"}}]}
                ]}}
            }},
            "contentImage": {"thumbnailViewModel": {"overlays": [
                {"thumbnailBottomOverlayViewModel": {"badges": [
                    {"thumbnailBadgeViewModel": {"text": "1:04:05"}}
                ]}}
            ]}}
        }});
        let token = serde_json::json!({"continuationItemViewModel": {
            "continuationCommand": {"innertubeCommand": {
                "continuationCommand": {"token": "next-page"}
            }}
        }});
        let data = serde_json::json!({"contents":{"twoColumnBrowseResultsRenderer":{"tabs":[
            {"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
                {"itemSectionRenderer":{"contents":[row]}}, token
            ]}}}}
        ]}}});
        let first = page(initial_rows(&data).unwrap()).unwrap();
        assert_eq!(first.continuation.as_deref(), Some("next-page"));
        assert_eq!(first.tracks[0].id, "Dtbfj8uJyH4");
        assert_eq!(first.tracks[0].artist.as_deref(), Some("Artist"));
        assert_eq!(first.tracks[0].duration_ms, Some(3_845_000));

        let continuation = serde_json::json!({"onResponseReceivedActions":[
            {"appendContinuationItemsAction":{"continuationItems":[row, row,
                {"itemSectionRenderer":{"contents":[
                    {"horizontalShelfViewModel":{"items":[row]}}
                ]}}
            ]}}
        ]});
        let last = page(continuation_rows(&continuation).unwrap()).unwrap();
        assert_eq!(last.tracks.len(), 2);
        assert_eq!(last.tracks[0].id, last.tracks[1].id);
        assert!(last.continuation.is_none());
    }

    #[test]
    fn pagination_rejects_repeated_cursors_and_page_limit_overflow() {
        let mut seen = HashSet::new();
        record_continuation(&mut seen, "first").unwrap();
        assert!(record_continuation(&mut seen, "first").is_err());
        for page in 1..MAX_CONTINUATION_PAGES {
            record_continuation(&mut seen, &format!("page-{page}")).unwrap();
        }
        assert!(record_continuation(&mut seen, "overflow").is_err());
    }

    #[test]
    fn enforces_track_limits_on_initial_and_continuation_pages() {
        let row = serde_json::json!({"playlistVideoRenderer": {
            "videoId": "Dtbfj8uJyH4", "title": {"simpleText": "Song"}, "lengthSeconds": "90"
        }});
        let first = page(&vec![row.clone(); MAX_TRACKS]).unwrap();
        let mut tracks = Vec::new();
        append_tracks(&mut tracks, first.tracks).unwrap();
        assert_eq!(tracks.len(), MAX_TRACKS);
        assert!(
            append_tracks(
                &mut tracks,
                page(std::slice::from_ref(&row)).unwrap().tracks
            )
            .is_err()
        );
        assert_eq!(
            tracks.len(),
            MAX_TRACKS,
            "a rejected page must not be appended"
        );
        let mut tracks = Vec::new();
        assert!(
            append_tracks(
                &mut tracks,
                page(&vec![row; MAX_TRACKS + 1]).unwrap().tracks
            )
            .is_err()
        );
        assert!(tracks.is_empty());
    }

    #[test]
    fn reads_initial_and_continuation_documents_without_loading_related_lists() {
        let row = serde_json::json!({"playlistVideoRenderer": {
            "videoId": "Dtbfj8uJyH4", "title": {"simpleText": "Song"}, "lengthSeconds": "90"
        }});
        let data = serde_json::json!({"contents":{"twoColumnBrowseResultsRenderer":{"tabs":[
            {"tabRenderer":{"content":{"sectionListRenderer":{"contents":[
                {"itemSectionRenderer":{"contents":[{"playlistVideoListRenderer":{"contents":[row]}}]}}
            ]}}}}
        ]}}});
        for marker in ["var ytInitialData =", r#"window["ytInitialData"] ="#] {
            let html = format!("<script>{marker} {data};</script>");
            let data = initial_data(&html).unwrap();
            let page = page(initial_rows(&data).unwrap()).unwrap();
            assert_eq!(page.tracks[0].id, "Dtbfj8uJyH4");
            assert!(page.continuation.is_none());
        }
        let continuation = serde_json::json!({"onResponseReceivedActions":[
            {"appendContinuationItemsAction":{"continuationItems":[row]}}
        ]});
        let page = page(continuation_rows(&continuation).unwrap()).unwrap();
        assert_eq!(page.tracks[0].duration_ms, Some(90_000));
        assert!(page.continuation.is_none());
        assert!(initial_rows(&serde_json::json!({"contents":{}})).is_err());
        assert!(continuation_rows(&serde_json::json!({})).is_err());
        let missing = serde_json::json!({"alerts":[{"alertRenderer":{"type":"ERROR"}}]});
        assert!(matches!(
            initial_rows(&missing),
            Err(ResolveError::NotFound("youtube_not_found"))
        ));
    }

    #[test]
    fn playlist_parameter_takes_precedence_over_the_video() {
        let url = Url::parse(
            "https://www.youtube.com/watch?v=Dtbfj8uJyH4&list=PLz4yJQCoYRHWIEkIqyCPYh10gmJ5L6H3B",
        )
        .unwrap();
        assert_eq!(
            playlist_id(&url).unwrap().as_deref(),
            Some("PLz4yJQCoYRHWIEkIqyCPYh10gmJ5L6H3B")
        );
        for input in [
            "https://youtube.com/playlist",
            "https://youtube.com/playlist?list=",
            "https://youtube.com/watch?list=PL1&list=PL2",
            "https://youtube.com/playlist?list=a%2Fb",
        ] {
            assert!(playlist_id(&Url::parse(input).unwrap()).is_err(), "{input}");
        }
        assert!(
            playlist_id(&Url::parse("https://youtube.com/watch?v=Dtbfj8uJyH4").unwrap())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn keeps_order_duplicates_and_continuations_but_skips_unavailable_entries() {
        let rows: Vec<Value> = serde_json::from_str(r#"[
            {"playlistVideoRenderer":{"videoId":"Dtbfj8uJyH4","title":{"runs":[{"text":"First"}]},"shortBylineText":{"runs":[{"text":"Artist"}]},"lengthSeconds":"123"}},
            {"playlistVideoRenderer":{"isPlayable":false,"title":{"simpleText":"Private video"}}},
            {"playlistVideoRenderer":{"videoId":"Dtbfj8uJyH4","title":{"simpleText":"Again"},"lengthSeconds":"123"}},
            {"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"next-page"}}}}
        ]"#).unwrap();
        let PlaylistPage {
            tracks,
            continuation,
            ..
        } = page(&rows).unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.title.as_str())
                .collect::<Vec<_>>(),
            ["First", "Again"]
        );
        assert_eq!(tracks[0].artist.as_deref(), Some("Artist"));
        assert_eq!(tracks[0].duration_ms, Some(123_000));
        assert_eq!(continuation.as_deref(), Some("next-page"));
        assert!(page(&[serde_json::json!({"unexpected": {}})]).is_err());
    }

    #[test]
    fn maps_album_browse_payloads_to_playlist_ids_or_failures() {
        let mapped = serde_json::json!({
            "microformat": {"microformatDataRenderer": {
                "urlCanonical": "https://music.youtube.com/playlist?list=OLAK5uy_album"
            }},
            "contents": {}
        });
        assert_eq!(album_playlist_id(&mapped).unwrap(), "OLAK5uy_album");
        assert!(matches!(
            album_playlist_id(&serde_json::json!({"alerts":[{"alertRenderer":{"type":"ERROR"}}]})),
            Err(ResolveError::NotFound("youtube_not_found"))
        ));
        assert!(matches!(
            album_playlist_id(&serde_json::json!({"responseContext":{}})),
            Err(ResolveError::NotFound("youtube_not_found"))
        ));
        assert!(
            album_playlist_id(&serde_json::json!({
                "microformat": {"microformatDataRenderer": {
                    "urlCanonical": "https://music.youtube.com/playlist?list=PLregular"
                }},
                "contents": {}
            }))
            .is_err()
        );
        assert!(album_playlist_id(&serde_json::json!({"contents":{}})).is_err());
    }

    fn playlist_html(title: &str, rows: Vec<Value>) -> String {
        let data = serde_json::json!({
            "metadata": {"playlistMetadataRenderer": {"title": title}},
            "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [
                {"tabRenderer": {"content": {"sectionListRenderer": {"contents": [
                    {"itemSectionRenderer": {"contents": [
                        {"playlistVideoListRenderer": {"contents": rows}}
                    ]}}
                ]}}}}
            ]}}
        });
        format!("<script>var ytInitialData = {data};</script>")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolves_browse_albums_in_playlist_order() {
        let (origin, hits) = crate::fixture::serve(|path, query, body| match path {
            "/youtubei/v1/browse" => {
                assert!(body.contains("MPREb_album"));
                crate::fixture::Reply::body(
                    200,
                    "application/json",
                    r#"{"microformat":{"microformatDataRenderer":{"urlCanonical":"https://music.youtube.com/playlist?list=OLAK5uy_album"}},"contents":{}}"#,
                )
            }
            "/playlist" => {
                assert!(query.contains("list=OLAK5uy_album"));
                crate::fixture::Reply::body(
                    200,
                    "text/html",
                    playlist_html(
                        "Fixture album",
                        vec![
                            serde_json::json!({"playlistVideoRenderer":{"videoId":"Dtbfj8uJyH4","title":{"simpleText":"First"},"shortBylineText":{"simpleText":"Artist"},"lengthSeconds":"90"}}),
                            serde_json::json!({"playlistVideoRenderer":{"videoId":"jNQXAC9IVRw","title":{"simpleText":"Second"},"lengthSeconds":"19"}}),
                        ],
                    ),
                )
            }
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = YouTube::with_origins(origin);
        let album = provider
            .resolve_album(&Url::parse("https://music.youtube.com/browse/MPREb_album").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(album.name, "Fixture album");
        assert_eq!(
            album
                .tracks
                .iter()
                .map(|track| track.metadata.id.as_str())
                .collect::<Vec<_>>(),
            ["Dtbfj8uJyH4", "jNQXAC9IVRw"]
        );
        assert_eq!(album.tracks[0].metadata.artist.as_deref(), Some("Artist"));
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert_eq!(paths, ["/youtubei/v1/browse", "/playlist"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn empty_browse_albums_return_no_tracks() {
        let (origin, _) = crate::fixture::serve(|path, _, _| match path {
            "/youtubei/v1/browse" => crate::fixture::Reply::body(
                200,
                "application/json",
                r#"{"microformat":{"microformatDataRenderer":{"urlCanonical":"https://www.youtube.com/playlist?list=OLAK5uy_empty"}},"contents":{}}"#,
            ),
            "/playlist" => {
                crate::fixture::Reply::body(200, "text/html", playlist_html("Empty", Vec::new()))
            }
            other => panic!("unexpected path {other}"),
        })
        .await;
        let album = YouTube::with_origins(origin)
            .resolve_album(&Url::parse("https://music.youtube.com/browse/MPREb_empty").unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(album.tracks.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn album_browse_reports_missing_and_upstream_failures() {
        let (missing, _) = crate::fixture::serve(|path, _, _| match path {
            "/youtubei/v1/browse" => {
                crate::fixture::Reply::body(200, "application/json", r#"{"responseContext":{}}"#)
            }
            other => panic!("unexpected path {other}"),
        })
        .await;
        let err = YouTube::with_origins(missing)
            .resolve_album(&Url::parse("https://music.youtube.com/browse/MPREb_missing").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::NotFound("youtube_not_found")));

        let (failed, _) = crate::fixture::serve(|path, _, _| match path {
            "/youtubei/v1/browse" => crate::fixture::Reply::body(500, "text/plain", "nope"),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let err = YouTube::with_origins(failed)
            .resolve_album(&Url::parse("https://www.youtube.com/browse/MPREb_failed").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, ResolveError::Upstream("youtube_unavailable")));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ordinary_playlists_are_not_albums_and_olak_lists_still_resolve() {
        let (origin, hits) = crate::fixture::serve(|path, query, _| match path {
            "/playlist" => {
                assert!(query.contains("list=OLAK5uy_album"));
                crate::fixture::Reply::body(
                    200,
                    "text/html",
                    playlist_html(
                        "Listed album",
                        vec![serde_json::json!({"playlistVideoRenderer":{"videoId":"Dtbfj8uJyH4","title":{"simpleText":"Song"},"lengthSeconds":"90"}})],
                    ),
                )
            }
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = YouTube::with_origins(origin);
        assert!(
            provider
                .resolve_album(
                    &Url::parse("https://www.youtube.com/playlist?list=PLregular").unwrap()
                )
                .await
                .unwrap()
                .is_none()
        );
        let album = provider
            .resolve_album(
                &Url::parse("https://music.youtube.com/playlist?list=OLAK5uy_album").unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(album.tracks[0].metadata.id, "Dtbfj8uJyH4");
        assert!(
            hits.lock()
                .unwrap()
                .iter()
                .all(|hit| hit.path == "/playlist")
        );
    }
}
