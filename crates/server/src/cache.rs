//! Optional Redis memory for successful metadata lookups.
//!
//! Each download resolves its own file address. The Redis key is a hash of the
//! canonical track URL and the caller credential. The credential bytes are not written.
//! When Redis is unset or does not answer at startup, lookups go to the source.

use std::{env, time::Duration};

use axum::http::HeaderMap;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use volna_core::{Metadata, MetadataIdentity, Providers, ResolveError, loggable_url};

const DEFAULT_TTL: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const KEY_PREFIX: &str = "volna:metadata:v1:";

pub(crate) struct MetadataCache {
    connection: ConnectionManager,
    ttl_secs: u64,
}

enum ConnectFailure {
    Url,
    Timeout,
    Unreachable,
}

impl ConnectFailure {
    fn reason(self) -> &'static str {
        match self {
            Self::Url => "redis_url",
            Self::Timeout => "timeout",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Connects to Redis when `VOLNA_REDIS_URL` is set and Redis answers.
///
/// A missing URL, a TTL of zero, or a Redis that does not answer leaves the
/// process without a metadata cache. A TTL that is not a whole number of
/// seconds is a startup failure.
pub(crate) async fn open_metadata_cache() -> Result<Option<MetadataCache>, TtlConfigError> {
    let url = match env::var("VOLNA_REDIS_URL") {
        Ok(url) if !url.trim().is_empty() => url,
        _ => {
            log::info!("volna.metadata.cache state=disabled reason=unconfigured");
            return Ok(None);
        }
    };
    let ttl_secs = metadata_ttl()?;
    if ttl_secs == 0 {
        log::info!("volna.metadata.cache state=disabled reason=ttl");
        return Ok(None);
    }
    let host = redis_host(&url);
    match MetadataCache::connect(&url, ttl_secs).await {
        Ok(cache) => {
            log::info!("volna.metadata.cache state=enabled host={host} ttl_secs={ttl_secs}");
            Ok(Some(cache))
        }
        Err(failure) => {
            log::warn!(
                "volna.metadata.cache state=disabled reason={} host={host}",
                failure.reason()
            );
            Ok(None)
        }
    }
}

/// Returns remembered metadata, or asks the provider and remembers a success.
///
/// A Redis read or write failure skips the cache for that request. The caller
/// still receives the provider result. Failures from the provider are not stored.
pub(crate) async fn cached_metadata(
    providers: &Providers,
    cache: Option<&MetadataCache>,
    input: &str,
    headers: &HeaderMap,
) -> Result<Metadata, ResolveError> {
    let Some(cache) = cache else {
        return providers.metadata(input, headers).await;
    };
    let identity = providers.metadata_identity(input, headers)?;
    let key = redis_key(&identity);
    let url = cached_url(&identity);
    if let Some(metadata) = cache.get(&key).await {
        log::debug!("volna.metadata.cache state=hit url={url}");
        return Ok(metadata);
    }
    log::debug!("volna.metadata.cache state=miss url={url}");
    let metadata = providers.metadata(input, headers).await?;
    if cache.put(&key, &metadata).await {
        log::debug!("volna.metadata.cache state=store url={url}");
    }
    Ok(metadata)
}

impl MetadataCache {
    async fn connect(url: &str, ttl_secs: u64) -> Result<Self, ConnectFailure> {
        let client = redis::Client::open(url).map_err(|_| ConnectFailure::Url)?;
        let connection = tokio::time::timeout(CONNECT_TIMEOUT, ConnectionManager::new(client))
            .await
            .map_err(|_| ConnectFailure::Timeout)?
            .map_err(|_| ConnectFailure::Unreachable)?;
        let mut probe = connection.clone();
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            redis::cmd("PING").query_async::<String>(&mut probe),
        )
        .await
        .map_err(|_| ConnectFailure::Timeout)?
        .map_err(|_| ConnectFailure::Unreachable)?;
        Ok(Self {
            connection,
            ttl_secs,
        })
    }

    async fn get(&self, key: &str) -> Option<Metadata> {
        let mut connection = self.connection.clone();
        let payload: Option<String> = match redis::cmd("GET")
            .arg(key)
            .query_async(&mut connection)
            .await
        {
            Ok(payload) => payload,
            Err(_) => {
                log::warn!("volna.metadata.cache state=bypass reason=read");
                return None;
            }
        };
        let payload = payload?;
        if let Some(metadata) = restore(&payload) {
            Some(metadata)
        } else {
            log::warn!("volna.metadata.cache state=bypass reason=decode");
            None
        }
    }

    async fn put(&self, key: &str, metadata: &Metadata) -> bool {
        let Ok(payload) = serde_json::to_string(&StoredMetadata::from(metadata)) else {
            return false;
        };
        let mut connection = self.connection.clone();
        match redis::cmd("SET")
            .arg(key)
            .arg(payload)
            .arg("EX")
            .arg(self.ttl_secs)
            .query_async::<()>(&mut connection)
            .await
        {
            Ok(()) => true,
            Err(_) => {
                log::warn!("volna.metadata.cache state=bypass reason=write");
                false
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct TtlConfigError;

impl std::fmt::Display for TtlConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("VOLNA_METADATA_TTL_SECS must be a whole number of seconds")
    }
}

impl std::error::Error for TtlConfigError {}

fn metadata_ttl() -> Result<u64, TtlConfigError> {
    match env::var("VOLNA_METADATA_TTL_SECS") {
        Err(_) => Ok(DEFAULT_TTL.as_secs()),
        Ok(raw) => raw.parse().map_err(|_| TtlConfigError),
    }
}

fn redis_host(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "-".to_owned())
}

fn cached_url(identity: &MetadataIdentity) -> String {
    url::Url::parse(identity.url())
        .map(|url| loggable_url(&url))
        .unwrap_or_else(|_| identity.url().to_owned())
}

fn redis_key(identity: &MetadataIdentity) -> String {
    redis_key_parts(identity.url(), identity.credential())
}

fn redis_key_parts(url: &str, credential: Option<&[u8]>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    match credential {
        None => hasher.update([0]),
        Some(credential) => {
            hasher.update([1]);
            hasher.update(credential);
        }
    }
    format!("{KEY_PREFIX}{}", hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0xf) as usize] as char);
    }
    encoded
}

fn restore(payload: &str) -> Option<Metadata> {
    let stored: StoredMetadata = serde_json::from_str(payload).ok()?;
    Some(Metadata {
        id: stored.id,
        source: static_source(&stored.source)?,
        title: stored.title,
        artist: stored.artist,
        duration_ms: stored.duration_ms,
        artwork_url: stored.artwork_url,
    })
}

/// Provider names written by this process. An unknown name is ignored so a
/// value Redis did not get from a current adapter cannot choose the source label.
fn static_source(source: &str) -> Option<&'static str> {
    match source {
        "yandex-music" => Some("yandex-music"),
        "youtube" => Some("youtube"),
        "spotify" => Some("spotify"),
        _ => None,
    }
}

#[derive(Serialize, Deserialize)]
struct StoredMetadata {
    id: String,
    source: String,
    title: String,
    artist: Option<String>,
    duration_ms: Option<u64>,
    artwork_url: Option<String>,
}

impl From<&Metadata> for StoredMetadata {
    fn from(metadata: &Metadata) -> Self {
        Self {
            id: metadata.id.clone(),
            source: metadata.source.to_owned(),
            title: metadata.title.clone(),
            artist: metadata.artist.clone(),
            duration_ms: metadata.duration_ms,
            artwork_url: metadata.artwork_url.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{redis_key_parts, restore};

    #[test]
    fn redis_key_hides_the_credential_and_changes_when_it_changes() {
        let url = "https://music.yandex.ru/track/20";
        let token = b"secret-token";
        let with_token = redis_key_parts(url, Some(token));
        let other_token = redis_key_parts(url, Some(b"other-token"));
        let without_token = redis_key_parts(url, None);
        assert!(!with_token.contains("secret-token"));
        assert!(with_token.starts_with("volna:metadata:v1:"));
        assert_ne!(with_token, other_token);
        assert_ne!(with_token, without_token);
    }

    #[test]
    fn restore_reads_a_yandex_track_and_drops_an_unknown_source() {
        let payload = r#"{"id":"20","source":"yandex-music","title":"Night Tide","artist":"Harbor","duration_ms":185000,"artwork_url":null}"#;
        let metadata = restore(payload).expect("metadata");
        assert_eq!(metadata.id, "20");
        assert_eq!(metadata.source, "yandex-music");
        assert_eq!(metadata.title, "Night Tide");
        assert_eq!(metadata.artist.as_deref(), Some("Harbor"));
        assert_eq!(metadata.duration_ms, Some(185_000));
        assert!(restore(r#"{"id":"1","source":"other","title":"x"}"#).is_none());
        assert!(restore("not-json").is_none());
    }
}
