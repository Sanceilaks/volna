//! Open the first playable video from the public YouTube search page.

use std::{collections::HashSet, time::Instant};

use serde_json::Value;
use url::Url;
use volna_core::{AudioFormat, AudioStream, ResolveError};

use super::{YouTube, diagnostics::Request, document, link::valid_video_id};

const RESULTS: &str = "https://www.youtube.com/results";
const NO_MATCH: ResolveError = ResolveError::NotFound("youtube_no_music_match");
const BAD_SEARCH: ResolveError = ResolveError::Upstream("youtube_search_bad_response");

impl YouTube {
    pub(super) async fn discover(
        &self,
        query: &volna_core::SearchQuery,
    ) -> Result<Vec<volna_core::SearchTrack>, ResolveError> {
        let request = Request::start("-", "search_metadata");
        let page = self.search_page(request, query.query()).await?;
        search_tracks(&page, query.limit())
    }

    /// Search for a track by title and optional artist, and open the first
    /// playable audio from the initial YouTube results page.
    pub async fn open_music(
        &self,
        title: &str,
        artist: Option<&str>,
        format: AudioFormat,
    ) -> Result<AudioStream, ResolveError> {
        let query = music_query(title, artist).ok_or(NO_MATCH)?;
        let search = Request::start("-", "music_search");
        let ids = search.finish(self.search_music(search, &query).await)?;
        let mut failure = None;
        for (index, id) in ids.into_iter().enumerate() {
            let position = index + 1;
            log::debug!(
                "youtube.search.attempt request_id={} position={position} video_id={id}",
                search.id
            );
            let request = Request::start(&id, "search_audio");
            match request.finish(self.open(request, format).await) {
                Ok(audio) => {
                    log::debug!(
                        "youtube.search.selected request_id={} position={position} video_id={id}",
                        search.id
                    );
                    return Ok(audio);
                }
                Err(ResolveError::AudioFormatUnavailable) => {
                    if failure.is_none() {
                        failure = Some(ResolveError::AudioFormatUnavailable);
                    }
                }
                Err(error) => {
                    if matches!(failure, None | Some(ResolveError::AudioFormatUnavailable)) {
                        failure = Some(error);
                    }
                }
            }
        }
        Err(failure.unwrap_or(NO_MATCH))
    }

    async fn search_music(
        &self,
        request: Request<'_>,
        query: &str,
    ) -> Result<Vec<String>, ResolveError> {
        let page = self.search_page(request, query).await?;
        let ids = video_ids(&page)?;
        log::debug!("youtube.search.results {request} candidates={}", ids.len());
        Ok(ids)
    }

    async fn search_page(&self, request: Request<'_>, query: &str) -> Result<String, ResolveError> {
        let mut endpoint = Url::parse(RESULTS).expect("constant YouTube search URL");
        endpoint
            .query_pairs_mut()
            .append_pair("search_query", query);
        let started = Instant::now();
        let response = self
            .http
            .get(endpoint)
            .header(http::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await
            .map_err(|error| {
                request.transport("search", &error);
                ResolveError::Upstream("youtube_search_unavailable")
            })?;
        let body = document(response, request, "search", started)
            .await
            .map_err(|error| match error.code() {
                "youtube_bad_response" => BAD_SEARCH,
                _ => ResolveError::Upstream("youtube_search_unavailable"),
            })?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }
}

fn search_tracks(html: &str, limit: usize) -> Result<Vec<volna_core::SearchTrack>, ResolveError> {
    let data = super::initial_data(html).map_err(|_| BAD_SEARCH)?;
    let sections = data
        .pointer(
            "/contents/twoColumnSearchResultsRenderer/primaryContents/sectionListRenderer/contents",
        )
        .and_then(Value::as_array)
        .ok_or(BAD_SEARCH)?;
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    for row in sections
        .iter()
        .filter_map(|section| section.pointer("/itemSectionRenderer/contents")?.as_array())
        .flatten()
        .filter_map(|item| item.get("videoRenderer"))
    {
        if row.get("upcomingEventData").is_some()
            || row.get("lengthText").is_none()
            || row.get("isPlayable").and_then(Value::as_bool) == Some(false)
        {
            continue;
        }
        let id = row
            .get("videoId")
            .and_then(Value::as_str)
            .filter(|id| valid_video_id(id))
            .ok_or(BAD_SEARCH)?;
        if !seen.insert(id) {
            continue;
        }
        let title = row
            .get("title")
            .and_then(super::playlist::text)
            .ok_or(BAD_SEARCH)?;
        let duration_ms = row
            .get("lengthText")
            .and_then(super::playlist::text)
            .and_then(|text| super::playlist::timestamp_ms(&text))
            .ok_or(BAD_SEARCH)?;
        tracks.push(volna_core::SearchTrack {
            url: format!("https://www.youtube.com/watch?v={id}"),
            metadata: volna_core::Metadata {
                id: id.into(),
                source: "youtube",
                title,
                artist: row
                    .get("ownerText")
                    .or_else(|| row.get("shortBylineText"))
                    .and_then(super::playlist::text),
                duration_ms: Some(duration_ms),
                artwork_url: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
            },
        });
        if tracks.len() == limit {
            break;
        }
    }
    Ok(tracks)
}

fn music_query(title: &str, artist: Option<&str>) -> Option<String> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let artist = artist.map(str::trim).filter(|artist| !artist.is_empty());
    Some(match artist {
        Some(artist) => format!("{title} {artist}"),
        None => title.to_owned(),
    })
}

fn video_ids(html: &str) -> Result<Vec<String>, ResolveError> {
    let data = super::initial_data(html).map_err(|_| BAD_SEARCH)?;
    let sections = data
        .pointer(
            "/contents/twoColumnSearchResultsRenderer/primaryContents/sectionListRenderer/contents",
        )
        .and_then(Value::as_array)
        .ok_or(BAD_SEARCH)?;
    let mut seen = HashSet::new();
    Ok(sections
        .iter()
        .filter_map(|section| section.pointer("/itemSectionRenderer/contents")?.as_array())
        .flatten()
        .filter_map(|item| item.get("videoRenderer"))
        .filter(|row| row.get("upcomingEventData").is_none())
        .filter_map(|row| row.get("videoId")?.as_str())
        .filter(|id| valid_video_id(id) && seen.insert(*id))
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_keeps_versions_and_metadata_but_skips_live_upcoming_and_duplicates() {
        let rows = serde_json::json!([
            {"videoRenderer":{"videoId":"f0gl-UEP6Lg","title":{"simpleText":"Музыка"},"ownerText":{"runs":[{"text":"Artist"}]},"lengthText":{"simpleText":"3:05"}}},
            {"videoRenderer":{"videoId":"f0gl-UEP6Lg","title":{"simpleText":"Duplicate"},"lengthText":{"simpleText":"3:05"}}},
            {"videoRenderer":{"videoId":"aqz-KE-bpKQ","title":{"simpleText":"Live"}}},
            {"videoRenderer":{"videoId":"aqz-KE-bpKQ","title":{"simpleText":"Upcoming"},"upcomingEventData":{},"lengthText":{"simpleText":"3:05"}}},
            {"videoRenderer":{"videoId":"EGlUlSZqtKE","title":{"simpleText":"Музыка (remix)"},"lengthText":{"simpleText":"1:02:03"}}}
        ]);
        let data = serde_json::json!({"contents":{"twoColumnSearchResultsRenderer":{"primaryContents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents": rows}}]}}}}});
        let page = format!("<script>var ytInitialData = {data};</script>");
        let tracks = search_tracks(&page, 10).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].metadata.duration_ms, Some(185_000));
        assert_eq!(tracks[0].metadata.artist.as_deref(), Some("Artist"));
        assert_eq!(tracks[1].metadata.duration_ms, Some(3_723_000));
        assert_eq!(tracks[1].url, "https://www.youtube.com/watch?v=EGlUlSZqtKE");
        assert_eq!(search_tracks(&page, 1).unwrap().len(), 1);
        let empty = r#"<script>var ytInitialData = {"contents":{"twoColumnSearchResultsRenderer":{"primaryContents":{"sectionListRenderer":{"contents":[]}}}}};</script>"#;
        assert!(search_tracks(empty, 10).unwrap().is_empty());
        assert!(search_tracks("<script>var ytInitialData = {};</script>", 10).is_err());
    }

    #[test]
    fn keeps_video_order_without_requiring_title_channel_or_duration_matches() {
        let page = r#"<script>var ytInitialData = {"contents":{"twoColumnSearchResultsRenderer":{"primaryContents":{"sectionListRenderer":{"contents":[
          {"itemSectionRenderer":{"contents":[
            {"videoRenderer":{"videoId":"f0gl-UEP6Lg","title":{"simpleText":"Vintovka eto prazdnik (eng sub)"}}},
            {"playlistRenderer":{"playlistId":"ignored"}},
            {"videoRenderer":{"videoId":"aqz-KE-bpKQ","upcomingEventData":{}}},
            {"videoRenderer":{"videoId":"EGlUlSZqtKE","title":{"simpleText":"Винтовка"}}}
          ]}},
          {"itemSectionRenderer":{"contents":[
            {"videoRenderer":{"videoId":"f0gl-UEP6Lg"}},
            {"videoRenderer":{"videoId":"ZHLKas5tQFA"}}
          ]}}
        ]}}}}};</script>"#;
        assert_eq!(
            video_ids(page).expect("results"),
            ["f0gl-UEP6Lg", "EGlUlSZqtKE", "ZHLKas5tQFA"]
        );
    }

    #[test]
    fn searches_using_the_title_with_the_artist_when_available() {
        assert_eq!(
            music_query("Винтовка", Some("Grazhdanskaya Oborona")).as_deref(),
            Some("Винтовка Grazhdanskaya Oborona")
        );
        assert_eq!(music_query("Винтовка", None).as_deref(), Some("Винтовка"));
        assert!(music_query(" ", Some("Grazhdanskaya Oborona")).is_none());
    }
}
