//! Track links a caller can pass in.
//!
//! Profiles, sets, stations, and other listings live on the same hosts. They are
//! rejected before any API request. A secret token in the path or query is part
//! of a private track link and stays on the API request that resolves it.

use url::Url;

use crate::error::Failure;

/// One track the API can resolve, plus the secret token when the link has one.
pub(crate) struct Target {
    /// Page address passed to `/resolve`, without the fragment.
    pub(crate) page: String,
    pub(crate) secret: Option<String>,
}

const LISTINGS: &[&str] = &[
    "tracks",
    "albums",
    "sets",
    "reposts",
    "likes",
    "spotlight",
    "comments",
];

#[derive(Clone, Copy)]
pub(crate) enum Host {
    Player,
    Api,
    Short,
    Web,
}

pub(crate) fn classify_host(host: &str) -> Option<Host> {
    match host {
        "w.soundcloud.com" | "player.soundcloud.com" | "p.soundcloud.com" => Some(Host::Player),
        "api.soundcloud.com" | "api-v2.soundcloud.com" => Some(Host::Api),
        "on.soundcloud.com" | "snd.sc" | "www.snd.sc" => Some(Host::Short),
        "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com" => Some(Host::Web),
        _ => None,
    }
}

impl Target {
    /// Classifies a SoundCloud URL as one track.
    ///
    /// Player pages contribute the track address in their `url` query. Short
    /// `on.soundcloud.com` and `snd.sc` links are expanded to a canonical URL
    /// before this parser runs. If expansion cannot see a redirect, the short
    /// URL is resolved as-is and the API says whether the target is a track.
    pub(crate) fn parse(url: &Url) -> Result<Self, Failure> {
        match url.host_str().and_then(classify_host) {
            Some(Host::Player) => Self::parse(&player_url(url)?),
            Some(Host::Api) => parse_api(url),
            Some(Host::Short) => parse_short(url),
            Some(Host::Web) => parse_permalink(url),
            None => Err(Failure::UnsupportedPath),
        }
    }
}

/// Unwraps a player link, validating its destination before forwarding a secret.
pub(crate) fn player_url(url: &Url) -> Result<Url, Failure> {
    let mut segments = segments(url);
    if segments.next() != Some("player") || segments.next().is_some() {
        return Err(Failure::UnsupportedPath);
    }
    let inner = query(url, "url").ok_or(Failure::UnsupportedPath)?;
    let mut inner = Url::parse(&inner).map_err(|_| Failure::UnsupportedPath)?;
    if !matches!(inner.scheme(), "http" | "https")
        || inner.host_str().is_none()
        || !inner.username().is_empty()
        || inner.password().is_some()
        || inner.port().is_some()
        || !matches!(
            inner.host_str().and_then(classify_host),
            Some(Host::Api | Host::Short | Host::Web)
        )
    {
        return Err(Failure::UnsupportedPath);
    }
    if let Some(secret) = query(url, "secret_token") {
        inner.query_pairs_mut().append_pair("secret_token", &secret);
    }
    Ok(inner)
}

fn parse_api(url: &Url) -> Result<Target, Failure> {
    let mut segments = segments(url);
    match (segments.next(), segments.next(), segments.next()) {
        (Some("tracks"), Some(id), None) if is_track_id(id) => {
            Ok(target(url, query(url, "secret_token")))
        }
        _ => Err(Failure::UnsupportedPath),
    }
}

fn parse_short(url: &Url) -> Result<Target, Failure> {
    if segments(url).next().is_none() {
        Err(Failure::UnsupportedPath)
    } else {
        Ok(target(url, query(url, "secret_token")))
    }
}

fn parse_permalink(url: &Url) -> Result<Target, Failure> {
    let parts: Vec<&str> = segments(url).collect();
    let path_secret = match parts.as_slice() {
        ["stations", ..] | ["discover", ..] | [_, "sets", ..] => {
            return Err(Failure::UnsupportedPath);
        }
        [user, title] if is_name(user) && is_name(title) && !is_listing(title) => None,
        [user, title, token]
            if is_name(user) && is_name(title) && !is_listing(title) && is_secret(token) =>
        {
            Some((*token).to_owned())
        }
        _ => return Err(Failure::UnsupportedPath),
    };
    Ok(target(url, query(url, "secret_token").or(path_secret)))
}

fn target(url: &Url, secret: Option<String>) -> Target {
    let mut page = url.clone();
    page.set_fragment(None);
    Target {
        page: page.to_string(),
        secret,
    }
}

fn is_track_id(id: &str) -> bool {
    let id = id.strip_prefix("soundcloud:tracks:").unwrap_or(id);
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_listing(segment: &str) -> bool {
    LISTINGS.contains(&segment)
}

fn is_secret(segment: &str) -> bool {
    is_name(segment) && !matches!(segment, "albums" | "sets" | "recommended")
}

fn is_name(segment: &str) -> bool {
    !segment.is_empty() && segment != "." && segment != ".."
}

fn segments(url: &Url) -> impl Iterator<Item = &str> {
    url.path().split('/').filter(|segment| !segment.is_empty())
}

fn query(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find_map(|(name, value)| (name == key && !value.is_empty()).then(|| value.into_owned()))
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::Target;
    use crate::error::Failure;

    #[test]
    fn classifies_track_links() {
        let cases = [
            ("https://soundcloud.com/artist/track", Some(None)),
            (
                "https://soundcloud.com/artist/track/s-8Pjrp",
                Some(Some("s-8Pjrp")),
            ),
            ("https://m.soundcloud.com/artist/track?si=copy", Some(None)),
            (
                "https://api.soundcloud.com/tracks/123998367?secret_token=s-8Pjrp",
                Some(Some("s-8Pjrp")),
            ),
            (
                "https://api-v2.soundcloud.com/tracks/soundcloud:tracks:20",
                Some(None),
            ),
            ("https://on.soundcloud.com/abc", Some(None)),
            ("https://snd.sc/abc", Some(None)),
            (
                "https://w.soundcloud.com/player/?url=https%3A%2F%2Fsoundcloud.com%2Fartist%2Ftrack",
                Some(None),
            ),
            (
                "https://w.soundcloud.com/player/?url=https%3A%2F%2Fapi.soundcloud.com%2Ftracks%2F20&secret_token=s-8Pjrp",
                Some(Some("s-8Pjrp")),
            ),
        ];
        for (input, secret) in cases {
            let url = Url::parse(input).expect("fixture");
            let target = Target::parse(&url).unwrap_or_else(|_| panic!("track: {input}"));
            assert_eq!(target.secret.as_deref(), secret.expect("track"), "{input}");
            assert!(!target.page.contains('#'), "{input}");
        }
    }

    #[test]
    fn rejects_listings_and_foreign_player_targets() {
        let cases = [
            "https://soundcloud.com/artist",
            "https://soundcloud.com/artist/tracks",
            "https://soundcloud.com/artist/sets/ep",
            "https://soundcloud.com/artist/track/recommended",
            "https://soundcloud.com/stations/track/artist/name",
            "https://soundcloud.com/discover/sets/weekly",
            "https://api.soundcloud.com/playlists/4110309",
            "https://api.soundcloud.com/users/30909869",
            "https://on.soundcloud.com/",
            "https://w.soundcloud.com/player/?url=https%3A%2F%2Fsoundcloud.com%2Fartist%2Fsets%2Fep",
            "https://w.soundcloud.com/player/?url=https%3A%2F%2Fevil.example%2Ftrack",
            "https://w.soundcloud.com/player/",
        ];
        for input in cases {
            let url = Url::parse(input).expect("fixture");
            let err = match Target::parse(&url) {
                Ok(_) => panic!("listing accepted: {input}"),
                Err(err) => err,
            };
            assert!(matches!(err, Failure::UnsupportedPath), "{input}");
        }
    }
}
