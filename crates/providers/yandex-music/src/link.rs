//! Track links a caller can pass in.
//!
//! Album, artist, and playlist pages on the same host are not tracks. They are rejected
//! before any catalog request, so a token is not spent on them.

use url::Url;

use crate::error::Failure;

/// One track named by a Yandex Music URL.
pub(crate) struct TrackLink<'a> {
    track_id: &'a str,
    album_id: Option<&'a str>,
}

impl<'a> TrackLink<'a> {
    /// Reads a track id from `/album/<album>/track/<track>` or `/track/<track>`.
    ///
    /// Ids are decimal. A query string is ignored. Any other path is not a track link.
    pub(crate) fn parse(url: &'a Url) -> Result<Self, Failure> {
        let mut segments = url.path().split('/').filter(|segment| !segment.is_empty());
        let link = match (
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
        ) {
            (Some("album"), Some(album), Some("track"), Some(track)) => Self {
                track_id: numeric_id(track)?,
                album_id: Some(numeric_id(album)?),
            },
            (Some("track"), Some(track), None, None) => Self {
                track_id: numeric_id(track)?,
                album_id: None,
            },
            _ => return Err(Failure::UnsupportedPath),
        };
        if segments.next().is_some() {
            return Err(Failure::UnsupportedPath);
        }
        Ok(link)
    }

    /// Decimal track id from the link. Download info is requested for this id.
    pub(crate) fn track_id(&self) -> &str {
        self.track_id
    }

    /// Form body for `POST /tracks`.
    ///
    /// The catalog id is `track:album` when the link names an album. The colon is
    /// percent-encoded because this body is `application/x-www-form-urlencoded`.
    /// `with-positions=True` matches the spelling the catalog client sends.
    pub(crate) fn form_body(&self) -> String {
        let mut body = String::from("track-ids=");
        body.push_str(self.track_id);
        if let Some(album) = self.album_id {
            body.push_str("%3A");
            body.push_str(album);
        }
        body.push_str("&with-positions=True");
        body
    }
}

/// A path segment that is a decimal id. Anything else is not a track link.
fn numeric_id(segment: &str) -> Result<&str, Failure> {
    if !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(segment)
    } else {
        Err(Failure::UnsupportedPath)
    }
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::TrackLink;

    #[test]
    fn parses_track_links() {
        let cases = [
            (
                "https://music.yandex.ru/album/10/track/20",
                Some(("20", Some("10"))),
            ),
            (
                "https://music.yandex.com/album/10/track/20/",
                Some(("20", Some("10"))),
            ),
            (
                "https://music.yandex.ru/album/10/track/20?utm_source=copy",
                Some(("20", Some("10"))),
            ),
            ("https://music.yandex.ru/track/20", Some(("20", None))),
            ("https://music.yandex.ru/album/10", None),
            ("https://music.yandex.ru/artist/10", None),
            ("https://music.yandex.ru/users/alice/playlists/3", None),
            ("https://music.yandex.ru/album/10/track/20/similar", None),
            ("https://music.yandex.ru/album/abc/track/20", None),
            ("https://music.yandex.ru/track/", None),
        ];

        for (input, expected) in cases {
            let url = Url::parse(input).expect("fixture url");
            let actual = TrackLink::parse(&url)
                .ok()
                .map(|link| (link.track_id, link.album_id));
            assert_eq!(actual, expected, "{input}");
        }
    }

    #[test]
    fn form_body_pairs_the_track_with_its_album() {
        let album = Url::parse("https://music.yandex.ru/album/10/track/20").expect("fixture url");
        let link = TrackLink::parse(&album).expect("track link");
        assert_eq!(link.form_body(), "track-ids=20%3A10&with-positions=True");

        let bare = Url::parse("https://music.yandex.ru/track/20").expect("fixture url");
        let link = TrackLink::parse(&bare).expect("track link");
        assert_eq!(link.form_body(), "track-ids=20&with-positions=True");
    }
}
