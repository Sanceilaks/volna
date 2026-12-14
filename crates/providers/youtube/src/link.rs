use url::Url;
use volna_core::ResolveError;

const WATCH: &str = "https://www.youtube.com/watch";

pub(super) fn supports(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some(
            "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be"
        )
    )
}

pub(super) fn video_id(url: &Url) -> Result<String, ResolveError> {
    let candidate = match (url.host_str(), url.path()) {
        (Some("youtu.be"), path) => Some(path.strip_prefix('/').unwrap_or(path).into()),
        (_, "/watch") => {
            let mut ids = url.query_pairs().filter(|(key, _)| key == "v");
            let id = ids.next().map(|(_, value)| value);
            id.filter(|_| ids.next().is_none())
        }
        _ => None,
    };
    candidate
        .filter(|id| valid_video_id(id))
        .map(std::borrow::Cow::into_owned)
        .ok_or(ResolveError::UnsupportedPath("youtube_unsupported_path"))
}

pub(super) fn valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn watch_url(id: &str) -> Url {
    let mut url = Url::parse(WATCH).expect("constant YouTube URL");
    url.query_pairs_mut().append_pair("v", id);
    url
}
