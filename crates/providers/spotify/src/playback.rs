//! Spotify-only source policy. Direct provider discovery and playback are unchanged.

use std::time::Duration;

use http::HeaderMap;
use volna_core::{AudioFormat, AudioStream, Metadata, Providers, ResolveError, SearchQuery};

use super::OpenMatch;

const CANDIDATES: usize = 5;
const SOUNDCLOUD_BUDGET: Duration = Duration::from_secs(8);
const YOUTUBE_BUDGET: Duration = Duration::from_secs(15);

pub(super) struct Playback {
    providers: Providers,
    youtube: Box<OpenMatch>,
    soundcloud_budget: Duration,
    youtube_budget: Duration,
}

impl Playback {
    pub(super) fn new(providers: Providers, youtube: Box<OpenMatch>) -> Self {
        Self {
            providers,
            youtube,
            soundcloud_budget: SOUNDCLOUD_BUDGET,
            youtube_budget: YOUTUBE_BUDGET,
        }
    }

    pub(super) async fn open(
        &self,
        track: Metadata,
        artist: Option<String>,
        format: AudioFormat,
    ) -> Result<AudioStream, ResolveError> {
        // Dropping either timed-out future cancels discovery/opening; no detached work.
        let soundcloud_failure =
            match tokio::time::timeout(self.soundcloud_budget, self.soundcloud(&track, format))
                .await
            {
                Ok(Ok(audio)) => {
                    log::debug!("spotify.playback.selected provider=soundcloud");
                    return Ok(audio);
                }
                Ok(Err(error)) => error,
                Err(_) => ResolveError::Upstream("soundcloud_resolution_timeout"),
            };
        let reason = soundcloud_failure.code();
        log::debug!(
            "spotify.playback.fallback provider=soundcloud next_provider=youtube reason={reason}"
        );
        let result =
            tokio::time::timeout(self.youtube_budget, (self.youtube)(track, artist, format)).await;
        match result {
            Ok(Ok(audio)) => {
                log::debug!("spotify.playback.selected provider=youtube");
                Ok(audio)
            }
            failure => {
                let error = match &failure {
                    Ok(Err(ResolveError::NotFound(_)))
                        if matches!(soundcloud_failure, ResolveError::NotFound(_)) =>
                    {
                        ResolveError::NotFound("spotify_playback_no_match")
                    }
                    Ok(Err(ResolveError::AudioFormatUnavailable)) => {
                        ResolveError::AudioFormatUnavailable
                    }
                    _ => ResolveError::Upstream("spotify_playback_unavailable"),
                };
                let reason = match failure {
                    Ok(Err(error)) => error.code(),
                    _ => "youtube_resolution_timeout",
                };
                log::debug!("spotify.playback.failed provider=youtube reason={reason}");
                Err(error)
            }
        }
    }

    async fn soundcloud(
        &self,
        track: &Metadata,
        format: AudioFormat,
    ) -> Result<AudioStream, ResolveError> {
        let query = SearchQuery::new(
            &format!("{} {}", track.title, track.artist.as_deref().unwrap_or("")),
            CANDIDATES,
        )?;
        // Never forward request credentials across playback providers.
        let headers = HeaderMap::new();
        let candidates = self
            .providers
            .search("soundcloud", &query, &headers)
            .await?;
        let mut failure = ResolveError::NotFound("soundcloud_no_suitable_match");
        for candidate in candidates
            .into_iter()
            .filter(|candidate| suitable(track, &candidate.metadata))
        {
            match self
                .providers
                .open_audio_as(&candidate.url, &headers, format)
                .await
            {
                Ok(audio) => return Ok(audio),
                Err(error) => failure = error,
            }
        }
        Err(failure)
    }
}

fn normalized(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Deliberately conservative until #10 supplies richer recording evidence.
/// Missing artist/duration is unknown, not positive evidence. Exact normalized
/// credits and title preserve version qualifiers rather than stripping them.
fn suitable(track: &Metadata, candidate: &Metadata) -> bool {
    if candidate.source != "soundcloud" {
        return false;
    }
    let title = normalized(&track.title);
    if title.is_empty() || title != normalized(&candidate.title) {
        return false;
    }
    let (Some(artist), Some(other_artist)) = (&track.artist, &candidate.artist) else {
        return false;
    };
    let artist = normalized(artist);
    if artist.is_empty() || artist != normalized(other_artist) {
        return false;
    }
    match (track.duration_ms, candidate.duration_ms) {
        (Some(duration), Some(other)) if duration > 0 && other > 0 => {
            duration.abs_diff(other) <= 5_000.min(duration / 20)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures_util::{StreamExt, stream};
    use http::HeaderValue;
    use std::sync::{Arc, Mutex};
    use url::Url;
    use volna_core::{MetadataFuture, OpenAudioFuture, Provider, SearchFuture, SearchTrack};

    #[derive(Clone, Copy, Debug)]
    enum Scenario {
        Match,
        Empty,
        Unsuitable,
        Unplayable,
        Error,
        SearchTimeout,
        OpenTimeout,
        NextCandidate,
        Format,
    }

    struct Mock {
        scenario: Scenario,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    struct Cancelled(Arc<Mutex<Vec<&'static str>>>);
    impl Drop for Cancelled {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("soundcloud.cancelled");
        }
    }

    fn metadata(source: &'static str) -> Metadata {
        Metadata {
            id: "original-id".into(),
            source,
            title: "Night Tide".into(),
            artist: Some("Harbor, Guest".into()),
            duration_ms: Some(185_000),
            artwork_url: Some("https://example.invalid/art".into()),
        }
    }

    fn audio(body: &'static [u8]) -> AudioStream {
        AudioStream::new(
            "audio/mpeg".parse().unwrap(),
            Some(body.len() as u64),
            stream::iter([Ok(Bytes::from_static(body))]),
        )
    }

    impl Provider for Mock {
        fn source(&self) -> &'static str {
            "soundcloud"
        }
        fn supports(&self, url: &Url) -> bool {
            url.host_str() == Some("soundcloud.com")
        }
        fn metadata<'a>(&'a self, _: &'a Url, _: Option<&'a HeaderValue>) -> MetadataFuture<'a> {
            Box::pin(async { panic!("matching must use metadata-only search") })
        }
        fn search<'a>(
            &'a self,
            query: &'a SearchQuery,
            credential: Option<&'a HeaderValue>,
        ) -> SearchFuture<'a> {
            Box::pin(async move {
                assert!(credential.is_none());
                assert_eq!(query.limit(), 5);
                assert_eq!(query.query(), "Night Tide Harbor, Guest");
                self.calls.lock().unwrap().push("soundcloud.search");
                match self.scenario {
                    Scenario::SearchTimeout => {
                        let _cancelled = Cancelled(Arc::clone(&self.calls));
                        std::future::pending().await
                    }
                    Scenario::Error => Err(ResolveError::Upstream("soundcloud_unavailable")),
                    Scenario::Empty => Ok(vec![]),
                    _ => {
                        let mut track = metadata("soundcloud");
                        if matches!(self.scenario, Scenario::Unsuitable) {
                            track.title.push_str(" remix");
                        }
                        let mut tracks = vec![SearchTrack {
                            metadata: track,
                            url: "https://soundcloud.com/artist/first".into(),
                        }];
                        if matches!(self.scenario, Scenario::NextCandidate) {
                            let mut second = metadata("soundcloud");
                            second.id = "second-id".into();
                            tracks.push(SearchTrack {
                                metadata: second,
                                url: "https://soundcloud.com/artist/second".into(),
                            });
                        }
                        Ok(tracks)
                    }
                }
            })
        }
        fn open_audio_as<'a>(
            &'a self,
            url: &'a Url,
            credential: Option<&'a HeaderValue>,
            format: AudioFormat,
        ) -> OpenAudioFuture<'a> {
            Box::pin(async move {
                assert!(credential.is_none());
                assert_eq!(format, AudioFormat::Mp3);
                self.calls.lock().unwrap().push("soundcloud.open");
                match self.scenario {
                    Scenario::OpenTimeout => {
                        let _cancelled = Cancelled(Arc::clone(&self.calls));
                        std::future::pending().await
                    }
                    Scenario::Unplayable => Err(ResolveError::NotFound("soundcloud_not_found")),
                    Scenario::Format => Err(ResolveError::AudioFormatUnavailable),
                    Scenario::NextCandidate if url.path().ends_with("first") => {
                        Err(ResolveError::Upstream("soundcloud_unavailable"))
                    }
                    _ => Ok(audio(b"soundcloud")),
                }
            })
        }
    }

    fn playback(
        scenario: Scenario,
        youtube_failure: Option<&'static str>,
    ) -> (Playback, Arc<Mutex<Vec<&'static str>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut providers = Providers::default();
        providers.register(Mock {
            scenario,
            calls: Arc::clone(&calls),
        });
        let youtube_calls = Arc::clone(&calls);
        let mut playback = Playback::new(
            providers,
            Box::new(move |track, artist, format| {
                assert_eq!(track.source, "spotify");
                assert_eq!(track.id, "original-id");
                assert_eq!(track.artist.as_deref(), Some("Harbor, Guest"));
                assert_eq!(track.duration_ms, Some(185_000));
                assert_eq!(
                    track.artwork_url.as_deref(),
                    Some("https://example.invalid/art")
                );
                assert_eq!(artist.as_deref(), Some("Harbor"));
                assert_eq!(format, AudioFormat::Mp3);
                youtube_calls.lock().unwrap().push("youtube");
                Box::pin(async move {
                    match youtube_failure {
                        Some("missing") => Err(ResolveError::NotFound("youtube_no_music_match")),
                        Some("timeout") => std::future::pending().await,
                        Some(_) => Err(ResolveError::Upstream("youtube_unavailable")),
                        None => Ok(audio(b"youtube")),
                    }
                })
            }),
        );
        playback.soundcloud_budget = Duration::from_secs(1);
        playback.youtube_budget = Duration::from_secs(1);
        (playback, calls)
    }

    async fn open(playback: &Playback) -> Result<AudioStream, ResolveError> {
        playback
            .open(metadata("spotify"), Some("Harbor".into()), AudioFormat::Mp3)
            .await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn transport_constructor_preserves_soundcloud_priority_and_youtube_fallback() {
        for (scenario, expected) in [
            (Scenario::Match, b"soundcloud".as_slice()),
            (Scenario::Empty, b"youtube".as_slice()),
        ] {
            let (playback, calls) = playback(scenario, None);
            let route = "http://127.0.0.1:1".parse().unwrap();
            let spotify = crate::Spotify::with_playback_and_transport(
                &route,
                playback.providers,
                playback.youtube,
            )
            .unwrap();
            let mut audio =
                (spotify.open_match)(metadata("spotify"), Some("Harbor".into()), AudioFormat::Mp3)
                    .await
                    .unwrap();
            assert_eq!(
                audio.next().await.unwrap().unwrap(),
                expected,
                "{scenario:?}"
            );
            let expected_calls = match scenario {
                Scenario::Match => vec!["soundcloud.search", "soundcloud.open"],
                _ => vec!["soundcloud.search", "youtube"],
            };
            assert_eq!(*calls.lock().unwrap(), expected_calls, "{scenario:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn soundcloud_has_priority_and_short_circuits_youtube() {
        let (playback, calls) = playback(Scenario::Match, None);
        let mut audio = open(&playback).await.unwrap();
        assert_eq!(audio.next().await.unwrap().unwrap(), b"soundcloud"[..]);
        assert_eq!(
            *calls.lock().unwrap(),
            ["soundcloud.search", "soundcloud.open"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn empty_unsuitable_unplayable_errors_and_format_trigger_fallback() {
        for scenario in [
            Scenario::Empty,
            Scenario::Unsuitable,
            Scenario::Unplayable,
            Scenario::Error,
            Scenario::Format,
        ] {
            let (playback, calls) = playback(scenario, None);
            let mut audio = open(&playback).await.unwrap();
            assert_eq!(
                audio.next().await.unwrap().unwrap(),
                b"youtube"[..],
                "{scenario:?}"
            );
            let expected = if matches!(scenario, Scenario::Unplayable | Scenario::Format) {
                vec!["soundcloud.search", "soundcloud.open", "youtube"]
            } else {
                vec!["soundcloud.search", "youtube"]
            };
            assert_eq!(*calls.lock().unwrap(), expected, "{scenario:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tries_next_suitable_candidate_before_youtube() {
        let (playback, calls) = playback(Scenario::NextCandidate, None);
        assert!(open(&playback).await.is_ok());
        assert_eq!(
            *calls.lock().unwrap(),
            ["soundcloud.search", "soundcloud.open", "soundcloud.open"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn search_and_audio_startup_timeouts_are_bounded() {
        for scenario in [Scenario::SearchTimeout, Scenario::OpenTimeout] {
            let (playback, calls) = playback(scenario, None);
            let start = tokio::time::Instant::now();
            assert!(open(&playback).await.is_ok());
            assert_eq!(start.elapsed(), Duration::from_secs(1));
            let calls = calls.lock().unwrap();
            assert_eq!(
                &calls[calls.len() - 2..],
                ["soundcloud.cancelled", "youtube"]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn both_fail_with_meaningful_bounded_errors() {
        for (scenario, failure, code) in [
            (Scenario::Empty, "missing", "spotify_playback_no_match"),
            (
                Scenario::SearchTimeout,
                "missing",
                "spotify_playback_unavailable",
            ),
            (Scenario::Error, "error", "spotify_playback_unavailable"),
            (
                Scenario::SearchTimeout,
                "timeout",
                "spotify_playback_unavailable",
            ),
        ] {
            let (playback, _) = playback(scenario, Some(failure));
            let start = tokio::time::Instant::now();
            let error = match open(&playback).await {
                Err(error) => error,
                Ok(_) => panic!("both failed"),
            };
            assert_eq!(error.code(), code);
            assert!(start.elapsed() <= Duration::from_secs(2));
        }
    }

    #[test]
    fn conservative_recording_evidence_preserves_versions_and_rejects_unknowns() {
        let track = metadata("spotify");
        for title in [
            "Unrelated",
            "Night Tide cover",
            "Night Tide remix",
            "Night Tide live",
            "Night Tide remaster",
            "Night Tide explicit",
            "Night Tide 1 hour loop",
        ] {
            let mut candidate = metadata("soundcloud");
            candidate.title = title.into();
            assert!(!suitable(&track, &candidate), "{title}");
        }
        for (artist, duration, expected) in [
            (Some("Harbor, Guest"), Some(190_000), true),
            (Some("Harbor, Guest"), Some(190_001), false),
            (Some("Cover Band"), Some(185_000), false),
            (Some("Harbor"), Some(185_000), false),
            (None, Some(185_000), false),
            (Some("Harbor, Guest"), None, false),
            (Some("Harbor, Guest"), Some(0), false),
        ] {
            let mut candidate = metadata("soundcloud");
            candidate.artist = artist.map(str::to_owned);
            candidate.duration_ms = duration;
            assert_eq!(
                suitable(&track, &candidate),
                expected,
                "{artist:?} {duration:?}"
            );
        }
        for title in ["Night Tide (Live)", "Night Tide - Remix", "Ночная волна"] {
            let mut requested = metadata("spotify");
            requested.title = title.into();
            let mut candidate = metadata("soundcloud");
            candidate.title = title.to_uppercase();
            assert!(suitable(&requested, &candidate));
        }
        let mut candidate = metadata("soundcloud");
        candidate.title = "night--tide!".into();
        assert!(suitable(&track, &candidate));
        let mut short = metadata("spotify");
        short.duration_ms = Some(20_000);
        candidate.duration_ms = Some(21_000);
        assert!(suitable(&short, &candidate));
        candidate.duration_ms = Some(21_001);
        assert!(!suitable(&short, &candidate));
        short.duration_ms = None;
        assert!(!suitable(&short, &candidate));
    }
}
