//! Match catalog metadata against videos from the public YouTube search page.

use std::{cmp::Reverse, time::Instant};

use serde_json::Value;
use url::Url;
use volna_core::{AudioStream, Metadata, ResolveError};

use super::{YouTube, diagnostics::Request, document, link::valid_video_id};

const RESULTS: &str = "https://www.youtube.com/results";
const NO_MATCH: ResolveError = ResolveError::NotFound("youtube_no_music_match");
const BAD_SEARCH: ResolveError = ResolveError::Upstream("youtube_search_bad_response");

impl YouTube {
    /// Find a YouTube recording by title, lead artist and duration, then open
    /// its audio. A missing match is reported as an error.
    pub async fn open_music(
        &self,
        track: &Metadata,
        artist: &str,
    ) -> Result<AudioStream, ResolveError> {
        let song = Song::new(&track.title, artist, track.duration_ms).ok_or(NO_MATCH)?;
        let search = Request::start("-", "music_search");
        let matches =
            search.finish(self.search_music(search, &song, &track.title, artist).await)?;
        if matches.is_empty() {
            return Err(NO_MATCH);
        }
        let mut failure = None;
        for id in matches.into_iter().take(2) {
            log::debug!(
                "youtube.search.selected request_id={} video_id={id}",
                search.id
            );
            let request = Request::start(&id, "matched_audio");
            match request.finish(self.open(request).await) {
                Ok(audio) => return Ok(audio),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        Err(failure.unwrap_or(NO_MATCH))
    }

    async fn search_music(
        &self,
        request: Request<'_>,
        song: &Song,
        title: &str,
        artist: &str,
    ) -> Result<Vec<String>, ResolveError> {
        let mut endpoint = Url::parse(RESULTS).expect("constant YouTube search URL");
        endpoint
            .query_pairs_mut()
            .append_pair("search_query", &format!("{artist} {title} official audio"));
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
        let page = String::from_utf8_lossy(&body);
        let videos = videos(&page)?;
        let mut ids = ranked_matches(song, &videos);
        ids.truncate(2);
        log::debug!(
            "youtube.search.matched {request} candidates={} retained={}",
            videos.len(),
            ids.len()
        );
        Ok(ids)
    }
}

struct Song {
    title: String,
    artist: String,
    duration_ms: u64,
}

impl Song {
    fn new(title: &str, artist: &str, duration_ms: Option<u64>) -> Option<Self> {
        let title = normalize(title);
        let artist = normalize(artist);
        let duration_ms = duration_ms.filter(|duration| *duration > 0)?;
        (!title.is_empty() && !artist.is_empty()).then_some(Self {
            title,
            artist,
            duration_ms,
        })
    }

    fn rank(&self, video: &Video) -> Option<(bool, bool, Reverse<u64>)> {
        let title = normalize(&video.title);
        let channel = normalize(&video.channel);
        let artist_channel = artist_channel(&channel, &self.artist);
        let (recording, music_video) = strip_presentation(&title);
        let credited = recording
            .strip_prefix(&self.artist)
            .and_then(|tail| tail.strip_prefix(' '))
            .or_else(|| {
                recording
                    .strip_suffix(&self.artist)
                    .and_then(|head| head.strip_suffix(' '))
            });
        let title_matches = recording == self.title || title == self.title;
        if !(credited == Some(&self.title) || (artist_channel && title_matches)) {
            return None;
        }
        let difference = self.duration_ms.abs_diff(video.duration_ms);
        let tolerance = (self.duration_ms / 40).clamp(3000, 8000);
        (difference <= tolerance).then_some((artist_channel, !music_video, Reverse(difference)))
    }
}

struct Video {
    id: String,
    title: String,
    channel: String,
    duration_ms: u64,
}

fn ranked_matches(song: &Song, videos: &[Video]) -> Vec<String> {
    let mut ranked: Vec<_> = videos
        .iter()
        .filter_map(|video| Some((song.rank(video)?, &video.id)))
        .collect();
    ranked.sort_by_key(|(rank, _)| Reverse(*rank));
    let mut ids = Vec::new();
    for (_, id) in ranked {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

fn artist_channel(channel: &str, artist: &str) -> bool {
    if channel == artist
        || channel.strip_suffix(" topic") == Some(artist)
        || channel.strip_suffix(" official") == Some(artist)
    {
        return true;
    }
    channel.strip_suffix("vevo").is_some_and(|prefix| {
        prefix
            .chars()
            .filter(|ch| *ch != ' ')
            .eq(artist.chars().filter(|ch| *ch != ' '))
    })
}

fn strip_presentation(mut title: &str) -> (&str, bool) {
    let mut music_video = false;
    while let Some((base, suffix)) = [
        " official animated video",
        " official music video",
        " official lyric video",
        " official audio",
        " official video",
        " music video",
        " lyric video",
        " visualizer",
        " lyrics",
        " 4k",
        " hq",
        " hd",
    ]
    .iter()
    .find_map(|suffix| title.strip_suffix(suffix).map(|base| (base, *suffix)))
    {
        music_video |= suffix.contains("video") && !suffix.contains("lyric");
        title = base;
    }
    (title, music_video)
}

fn normalize(text: &str) -> String {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn videos(html: &str) -> Result<Vec<Video>, ResolveError> {
    let data = html
        .split_once("var ytInitialData =")
        .or_else(|| html.split_once(r#"window["ytInitialData"] ="#))
        .map(|(_, data)| data.trim_start())
        .ok_or(BAD_SEARCH)?;
    let data = serde_json::Deserializer::from_str(data)
        .into_iter::<Value>()
        .next()
        .and_then(Result::ok)
        .ok_or(BAD_SEARCH)?;
    let sections = data
        .pointer(
            "/contents/twoColumnSearchResultsRenderer/primaryContents/sectionListRenderer/contents",
        )
        .and_then(Value::as_array)
        .ok_or(BAD_SEARCH)?;
    Ok(sections
        .iter()
        .filter_map(|section| section.pointer("/itemSectionRenderer/contents")?.as_array())
        .flatten()
        .filter_map(|item| video(item.get("videoRenderer")?))
        .collect())
}

fn video(row: &Value) -> Option<Video> {
    let id = row
        .get("videoId")?
        .as_str()
        .filter(|id| valid_video_id(id))?;
    if row.get("upcomingEventData").is_some() {
        return None;
    }
    let title = text(row.get("title")?)?;
    let channel = ["ownerText", "shortBylineText", "longBylineText"]
        .into_iter()
        .find_map(|field| text(row.get(field)?))?;
    let duration_ms = duration_ms(&text(row.get("lengthText")?)?)?;
    Some(Video {
        id: id.into(),
        title,
        channel,
        duration_ms,
    })
}

fn text(value: &Value) -> Option<String> {
    if let Some(text) = value.get("simpleText").and_then(Value::as_str) {
        return Some(text.into());
    }
    Some(
        value
            .get("runs")?
            .as_array()?
            .iter()
            .filter_map(|run| run.get("text")?.as_str())
            .collect(),
    )
}

fn duration_ms(duration: &str) -> Option<u64> {
    let mut parts = duration.split(':');
    let first = parts.next()?.parse::<u64>().ok()?;
    let rest = parts
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if rest.is_empty() || rest.len() > 2 || rest.iter().any(|part| *part >= 60) {
        return None;
    }
    rest.into_iter()
        .try_fold(first, |value, part| {
            value.checked_mul(60)?.checked_add(part)
        })?
        .checked_mul(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(id: &str, title: &str, channel: &str, duration_ms: u64) -> Video {
        Video {
            id: id.into(),
            title: title.into(),
            channel: channel.into(),
            duration_ms,
        }
    }

    #[test]
    fn prefers_artist_audio_and_rejects_mislabeled_recordings() {
        let song = Song::new("Example Song", "Tyler, The Creator", Some(213_560)).expect("song");
        let videos = vec![
            fixture(
                "cover",
                "Tyler, The Creator - Example Song (Cover)",
                "A Cover Band",
                213_000,
            ),
            fixture(
                "remix",
                "Tyler, The Creator - Example Song (Remix)",
                "DJ",
                213_000,
            ),
            fixture(
                "bad_duration",
                "Example Song",
                "Tyler, The Creator - Topic",
                255_000,
            ),
            fixture(
                "wrong_artist",
                "Example Song",
                "A Different Artist",
                214_000,
            ),
            fixture(
                "video",
                "Tyler, The Creator - Example Song (Official Music Video)",
                "Tyler, The Creator",
                218_000,
            ),
            fixture(
                "audio",
                "Example Song",
                "Tyler, The Creator - Topic",
                214_000,
            ),
        ];
        assert_eq!(ranked_matches(&song, &videos), ["audio", "video"]);
    }

    #[test]
    fn parses_primary_results_and_ignores_playlist_and_upcoming_rows() {
        let page = r#"<script>var ytInitialData = {"contents":{"twoColumnSearchResultsRenderer":{"primaryContents":{"sectionListRenderer":{"contents":[{"itemSectionRenderer":{"contents":[
          {"videoRenderer":{"videoId":"aqz-KE-bpKQ","title":{"runs":[{"text":"Example Song"}]},"ownerText":{"runs":[{"text":"Example Artist - Topic"}]},"lengthText":{"simpleText":"3:34"}}},
          {"playlistRenderer":{"playlistId":"ignored"}},
          {"videoRenderer":{"videoId":"jNQXAC9IVRw","upcomingEventData":{},"title":{"simpleText":"Upcoming"},"ownerText":{"simpleText":"Example Artist"},"lengthText":{"simpleText":"3:34"}}}
        ]}}]}}}}};</script>"#;
        let results = videos(page).expect("results");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "aqz-KE-bpKQ");
        assert_eq!(results[0].duration_ms, 214_000);
    }
}
