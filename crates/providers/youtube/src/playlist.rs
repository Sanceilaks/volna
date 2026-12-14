//! Public playlist pages and their browse continuations.

use std::{collections::HashSet, time::Instant};

use serde_json::Value;
use url::Url;
use volna_core::{Metadata, ResolveError};

use super::{YouTube, diagnostics::Request, document, link::valid_video_id};

const BAD: ResolveError = ResolveError::Upstream("youtube_bad_response");
const BAD_PATH: ResolveError = ResolveError::UnsupportedPath("youtube_unsupported_path");
const BROWSE: &str = "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false";
const CLIENT_VERSION: &str = "2.20261101.01.00";

impl YouTube {
    pub(super) async fn resolve_playlist(
        &self,
        url: &Url,
    ) -> Result<Option<Vec<Metadata>>, ResolveError> {
        let Some(id) = playlist_id(url)? else {
            return Ok(None);
        };
        let request = Request::start("-", "playlist");
        let result = async {
            let mut endpoint = Url::parse("https://www.youtube.com/playlist").expect("constant URL");
            endpoint.query_pairs_mut().append_pair("list", &id);
            let started = Instant::now();
            let response = self.http.get(endpoint)
                .header(http::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
                .send().await.map_err(|error| request.transport("playlist", &error))?;
            let bytes = document(response, request, "playlist", started).await?;
            let data = initial_data(&String::from_utf8_lossy(&bytes))?;
            let rows = initial_rows(&data)?;
            let (mut tracks, mut next) = page(rows)?;
            let mut seen = HashSet::new();
            while let Some(token) = next {
                if seen.len() >= 100 || !seen.insert(token.clone()) {
                    return Err(BAD);
                }
                let started = Instant::now();
                let response = self.http.post(BROWSE).json(&serde_json::json!({
                    "context": {"client": {"clientName": "WEB", "clientVersion": CLIENT_VERSION, "hl": "en"}},
                    "continuation": token
                })).send().await.map_err(|error| request.transport("playlist", &error))?;
                let bytes = document(response, request, "playlist", started).await?;
                let data: Value = serde_json::from_slice(&bytes).map_err(|_| BAD)?;
                let rows = continuation_rows(&data)?;
                let (more, continuation) = page(rows)?;
                tracks.extend(more);
                if tracks.len() > 10_000 {
                    return Err(BAD);
                }
                next = continuation;
            }
            Ok(Some(tracks))
        }.await;
        request.finish(result)
    }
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
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(BAD_PATH);
    }
    Ok(Some(id.into_owned()))
}

fn initial_data(html: &str) -> Result<Value, ResolveError> {
    let data = html
        .split_once("var ytInitialData =")
        .or_else(|| html.split_once(r#"window["ytInitialData"] ="#))
        .map(|(_, data)| data.trim_start())
        .ok_or(BAD)?;
    serde_json::Deserializer::from_str(data)
        .into_iter::<Value>()
        .next()
        .and_then(Result::ok)
        .ok_or(BAD)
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
        .ok_or(BAD)?;
    for tab in tabs {
        if let Some(sections) = tab
            .pointer("/tabRenderer/content/sectionListRenderer/contents")
            .and_then(Value::as_array)
        {
            for section in sections {
                if let Some(items) = section
                    .pointer("/itemSectionRenderer/contents")
                    .and_then(Value::as_array)
                {
                    for item in items {
                        if let Some(rows) = item
                            .pointer("/playlistVideoListRenderer/contents")
                            .and_then(Value::as_array)
                        {
                            return Ok(rows);
                        }
                    }
                }
            }
        }
    }
    Err(BAD)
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
        .ok_or(BAD)
}

fn text(value: &Value) -> Option<String> {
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

fn page(rows: &[Value]) -> Result<(Vec<Metadata>, Option<String>), ResolveError> {
    let mut tracks = Vec::new();
    let mut next = None;
    for row in rows {
        if let Some(item) = row.get("continuationItemRenderer") {
            let token = item
                .pointer("/continuationEndpoint/continuationCommand/token")
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
                .ok_or(BAD)?;
            if next.replace(token.to_owned()).is_some() {
                return Err(BAD);
            }
            continue;
        }
        let Some(video) = row.get("playlistVideoRenderer") else {
            return Err(BAD);
        };
        // Deleted/private entries and live videos do not describe usable tracks.
        if video.get("isPlayable").and_then(Value::as_bool) == Some(false)
            || video.get("upcomingEventData").is_some()
            || video.get("lengthSeconds").is_none()
        {
            continue;
        }
        let id = video
            .get("videoId")
            .and_then(Value::as_str)
            .filter(|id| valid_video_id(id))
            .ok_or(BAD)?;
        let title = video.get("title").and_then(text).ok_or(BAD)?;
        let duration_ms = video
            .get("lengthSeconds")
            .and_then(Value::as_str)
            .and_then(|seconds| seconds.parse::<u64>().ok())
            .and_then(|seconds| seconds.checked_mul(1000))
            .ok_or(BAD)?;
        tracks.push(Metadata {
            id: id.to_owned(),
            source: "youtube",
            title,
            artist: video.get("shortBylineText").and_then(text),
            duration_ms: Some(duration_ms),
            artwork_url: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        });
    }
    Ok((tracks, next))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let (tracks, next) = page(initial_rows(&data).unwrap()).unwrap();
            assert_eq!(tracks[0].id, "Dtbfj8uJyH4");
            assert!(next.is_none());
        }
        let continuation = serde_json::json!({"onResponseReceivedActions":[
            {"appendContinuationItemsAction":{"continuationItems":[row]}}
        ]});
        let (tracks, next) = page(continuation_rows(&continuation).unwrap()).unwrap();
        assert_eq!(tracks[0].duration_ms, Some(90_000));
        assert!(next.is_none());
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
        let (tracks, next) = page(&rows).unwrap();
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.title.as_str())
                .collect::<Vec<_>>(),
            ["First", "Again"]
        );
        assert_eq!(tracks[0].artist.as_deref(), Some("Artist"));
        assert_eq!(tracks[0].duration_ms, Some(123_000));
        assert_eq!(next.as_deref(), Some("next-page"));
        assert!(page(&[serde_json::json!({"unexpected": {}})]).is_err());
    }
}
