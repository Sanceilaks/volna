use url::Url;
use volna_core::ResolveError;

use super::BAD_PATH;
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
        .ok_or(BAD_PATH)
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

/// Album browse IDs from `/browse/{id}` on YouTube and YouTube Music hosts.
///
/// `MPREb_…` is an album catalog ID. `OLAK5uy_…` and `VLOLAK5uy_…` are the
/// equivalent album playlist IDs when they appear in the same path form.
/// Other browse IDs, including channels and ordinary playlists, return `None`.
pub(super) fn album_browse_id(url: &Url) -> Result<Option<String>, ResolveError> {
    if !matches!(
        url.host_str(),
        Some("youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com")
    ) {
        return Ok(None);
    }
    let mut segments = url.path().split('/').filter(|segment| !segment.is_empty());
    if segments.next() != Some("browse") {
        return Ok(None);
    }
    let Some(id) = segments.next() else {
        return Err(BAD_PATH);
    };
    if segments.next().is_some() {
        return Err(BAD_PATH);
    }
    let id = id.strip_prefix("VL").unwrap_or(id);
    if valid_album_browse_id(id) {
        Ok(Some(id.to_owned()))
    } else if id.starts_with("MPRE") || id.starts_with("OLAK") {
        Err(BAD_PATH)
    } else {
        Ok(None)
    }
}

fn valid_album_browse_id(id: &str) -> bool {
    valid_browse_token(id)
        && ((id.starts_with("MPREb_") && id.len() > "MPREb_".len())
            || (id.starts_with("OLAK5uy_") && id.len() > "OLAK5uy_".len()))
}

fn valid_browse_token(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use url::Url;

    #[test]
    fn recognizes_album_browse_ids_and_rejects_malformed_browse_links() {
        for input in [
            "https://music.youtube.com/browse/MPREb_gTAcphH99wE",
            "https://www.youtube.com/browse/MPREb_gTAcphH99wE/",
            "https://youtube.com/browse/OLAK5uy_l1m0thk3g31NmIIz_vMIbWtyv7eZixlH0",
            "https://m.youtube.com/browse/VLOLAK5uy_l1m0thk3g31NmIIz_vMIbWtyv7eZixlH0?si=copy",
        ] {
            let url = Url::parse(input).expect("fixture URL");
            assert!(super::album_browse_id(&url).unwrap().is_some(), "{input}");
        }
        assert_eq!(
            super::album_browse_id(
                &Url::parse("https://music.youtube.com/browse/VLOLAK5uy_album").unwrap()
            )
            .unwrap()
            .as_deref(),
            Some("OLAK5uy_album")
        );
        for input in [
            "https://music.youtube.com/browse/UC1a8OFewdjuLq6KlF8M_8Ng",
            "https://music.youtube.com/browse/VLPLRBp0Fe2GpgmgoscNFLxNyBVSFVdYmFkq",
            "https://youtu.be/browse/MPREb_gTAcphH99wE",
            "https://www.youtube.com/watch?v=Dtbfj8uJyH4",
        ] {
            let url = Url::parse(input).expect("fixture URL");
            assert!(super::album_browse_id(&url).unwrap().is_none(), "{input}");
        }
        for input in [
            "https://music.youtube.com/browse/",
            "https://music.youtube.com/browse/MPREb_",
            "https://music.youtube.com/browse/MPREb_bad/id",
            "https://music.youtube.com/browse/MPREb_bad$id",
            "https://music.youtube.com/browse/OLAK5uy_",
        ] {
            let url = Url::parse(input).expect("fixture URL");
            assert!(super::album_browse_id(&url).is_err(), "{input}");
        }
    }
}
