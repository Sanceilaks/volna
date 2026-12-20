//! Short-link expansion for `on.soundcloud.com` and `snd.sc`.
//!
//! The short host is fetched without the public client id. Redirects stay on
//! SoundCloud hosts, then the canonical URL is resolved as a track or collection.

use http::header::LOCATION;
use url::Url;

use super::{
    SoundCloud,
    error::Failure,
    link::{Host, classify_host, player_url},
};

const MAX_HOPS: usize = 3;

impl SoundCloud {
    /// Replaces a short link with the canonical SoundCloud URL it redirects to.
    pub(super) async fn canonical_url(&self, url: &Url) -> Result<Url, Failure> {
        let inspected = match url.host_str().and_then(classify_host) {
            Some(Host::Player) => player_url(url)?,
            _ => url.clone(),
        };
        if !is_short(&inspected) {
            return Ok(url.clone());
        }
        let mut canonical = self.expand_short(&inspected).await?;
        if let Some(secret) = query_secret(url).or_else(|| query_secret(&inspected))
            && query_secret(&canonical).is_none()
        {
            canonical
                .query_pairs_mut()
                .append_pair("secret_token", &secret);
        }
        Ok(canonical)
    }

    async fn expand_short(&self, url: &Url) -> Result<Url, Failure> {
        let mut current = url.clone();
        current.set_fragment(None);
        for _ in 0..MAX_HOPS {
            if !is_short(&current) {
                if canonical_destination(&self.web_base, &current) {
                    return Ok(current);
                }
                log::warn!(
                    "soundcloud.short.failed reason=redirect scheme={} host={}",
                    current.scheme(),
                    current.host_str().unwrap_or("-")
                );
                return Err(Failure::Unavailable);
            }
            let fetch = self.short_fetch_url(&current);
            let response = self
                .short
                .get(fetch)
                .send()
                .await
                .map_err(crate::upstream::api_transport)?;
            let status = response.status();
            if status.is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or(Failure::BadResponse)?;
                let next = current.join(location).map_err(|_| Failure::BadResponse)?;
                if !short_destination(&self.web_base, &next) {
                    log::warn!(
                        "soundcloud.short.failed reason=redirect scheme={} host={}",
                        next.scheme(),
                        next.host_str().unwrap_or("-")
                    );
                    return Err(Failure::Unavailable);
                }
                current = next;
                current.set_fragment(None);
                continue;
            }
            if status.is_success() {
                // Some short hosts answer with the target page instead of a hop.
                return Ok(url.clone());
            }
            return Err(match status.as_u16() {
                404 => Failure::NotFound,
                400..=499 => Failure::BadResponse,
                _ => Failure::Unavailable,
            });
        }
        Err(Failure::Unavailable)
    }

    fn short_fetch_url(&self, url: &Url) -> Url {
        if self.web_base.host_str() == Some("soundcloud.com") {
            return url.clone();
        }
        let mut mapped = self.web_base.clone();
        mapped.set_path(url.path());
        mapped.set_query(url.query());
        mapped.set_fragment(None);
        mapped
    }
}

fn is_short(url: &Url) -> bool {
    matches!(url.host_str().and_then(classify_host), Some(Host::Short))
}

fn query_secret(url: &Url) -> Option<String> {
    url.query_pairs().find_map(|(name, value)| {
        (name == "secret_token" && !value.is_empty()).then(|| value.into_owned())
    })
}

fn canonical_destination(web_base: &Url, url: &Url) -> bool {
    allowed_scheme(web_base, url)
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && matches!(
            url.host_str().and_then(classify_host),
            Some(Host::Web | Host::Api | Host::Player | Host::Short)
        )
}

fn short_destination(web_base: &Url, url: &Url) -> bool {
    canonical_destination(web_base, url) || same_fixture_origin(web_base, url)
}

fn allowed_scheme(web_base: &Url, url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && (url.scheme() == "https" || web_base.scheme() == "http")
}

fn same_fixture_origin(web_base: &Url, url: &Url) -> bool {
    web_base.host_str() != Some("soundcloud.com")
        && url.scheme() == web_base.scheme()
        && url.host() == web_base.host()
        && url.port_or_known_default() == web_base.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SoundCloud;
    use crate::fixture::{Reply, serve};
    use std::time::Duration;
    use tokio::time::timeout;
    use volna_core::{Provider, ResolveError};

    const TRACK: &str = r#"{
        "kind": "track",
        "id": 20,
        "title": "Night Tide",
        "duration": 185000,
        "user": {"username": "Uploader"}
    }"#;

    #[test]
    fn accepts_only_soundcloud_redirect_targets() {
        let web = Url::parse("https://soundcloud.com").unwrap();
        assert!(short_destination(
            &web,
            &Url::parse("https://soundcloud.com/artist/track").unwrap()
        ));
        assert!(short_destination(
            &web,
            &Url::parse("https://on.soundcloud.com/abc").unwrap()
        ));
        assert!(!short_destination(
            &web,
            &Url::parse("https://evil.example/artist/track").unwrap()
        ));
        assert!(!short_destination(
            &web,
            &Url::parse("http://soundcloud.com/artist/track").unwrap()
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expands_a_track_short_link_then_resolves_metadata() {
        let (origin, hits) = serve(|_, path, query| match path {
            "/abc" => Reply::redirect("https://soundcloud.com/artist/track"),
            "/" => Reply::body(
                200,
                "text/html",
                r#"<script src="/assets/app.js"></script>"#,
            ),
            "/assets/app.js" => Reply::body(
                200,
                "text/javascript",
                r#"client_id:"0123456789abcdef0123456789abcdef""#,
            ),
            "/resolve" => {
                assert!(query.contains("soundcloud.com%2Fartist%2Ftrack"));
                assert!(!query.contains("snd.sc"));
                Reply::body(200, "application/json", TRACK)
            }
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://snd.sc/abc").unwrap();
        let metadata = provider.metadata(&url, None).await.unwrap();
        assert_eq!(metadata.id, "20");
        assert_eq!(metadata.title, "Night Tide");
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert!(paths.contains(&"/abc".to_owned()));
        assert!(paths.contains(&"/resolve".to_owned()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejects_an_off_site_short_link_redirect() {
        let trap = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("trap");
        let trap_addr = trap.local_addr().expect("trap address");
        let location = format!("http://{trap_addr}/steal");
        let (origin, hits) = serve(move |_, path, _| match path {
            "/abc" => Reply::redirect(&location),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        let url = Url::parse("https://snd.sc/abc").unwrap();
        let err = provider.metadata(&url, None).await.unwrap_err();
        assert!(matches!(
            err,
            ResolveError::Upstream("soundcloud_unavailable")
        ));
        let followed = timeout(Duration::from_millis(200), trap.accept()).await;
        assert!(
            followed.is_err(),
            "short link followed an off-site redirect"
        );
        let paths: Vec<_> = hits
            .lock()
            .unwrap()
            .iter()
            .map(|hit| hit.path.clone())
            .collect();
        assert_eq!(paths, ["/abc"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expands_a_short_link_to_a_supported_collection() {
        let (origin, _) = serve(|_, path, _| match path {
            "/likes" => Reply::redirect("https://soundcloud.com/artist/likes"),
            "/resolve" => Reply::body(200, "application/json", r#"{"kind":"user","id":7}"#),
            "/users/7/likes" => Reply::body(
                200,
                "application/json",
                r#"{"collection":[{"kind":"track","id":1,"title":"First"}]}"#,
            ),
            other => panic!("unexpected path {other}"),
        })
        .await;
        let provider = SoundCloud::with_origins(origin.clone(), origin);
        *provider.cached_id.lock().unwrap() = Some("0123456789abcdef0123456789abcdef".into());
        let tracks = provider
            .playlist(&Url::parse("https://snd.sc/likes").unwrap(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tracks[0].id, "1");
    }
}
