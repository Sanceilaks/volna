//! Host checks for SoundCloud's own names.
//!
//! A suffix check is not enough on its own: `notsoundcloud.com` ends with the
//! same letters as `soundcloud.com`, but it is a different registrable name.

/// `host` is exactly `root`, or a subdomain of `root`.
pub(super) fn is_domain(host: &str, root: &str) -> bool {
    host == root
        || host
            .strip_suffix(root)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::is_domain;

    #[test]
    fn domain_match_requires_a_dot_boundary() {
        assert!(is_domain("soundcloud.com", "soundcloud.com"));
        assert!(is_domain("api-v2.soundcloud.com", "soundcloud.com"));
        assert!(is_domain("a-v2.sndcdn.com", "sndcdn.com"));
        assert!(is_domain(
            "playback.media-streaming.soundcloud.cloud",
            "soundcloud.cloud"
        ));
        assert!(!is_domain("notsoundcloud.com", "soundcloud.com"));
        assert!(!is_domain("soundcloud.com.evil", "soundcloud.com"));
        assert!(!is_domain("evil.example", "sndcdn.com"));
    }
}
