//! Startup-only outbound configuration; request headers cannot change routing.
use std::{env, fmt};

use volna_core::OutboundRoute;

#[derive(Debug)]
pub(crate) struct Outbound {
    default: OutboundRoute,
    soundcloud: Option<OutboundRoute>,
    yandex_music: Option<OutboundRoute>,
    youtube: Option<OutboundRoute>,
    spotify: Option<OutboundRoute>,
}

#[derive(Debug)]
pub(crate) struct ConfigError(&'static str);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid outbound transport configuration in {}", self.0)
    }
}

impl std::error::Error for ConfigError {}

impl Outbound {
    pub(crate) fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| match env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => Err(ConfigError(name)),
        })
    }

    fn from_lookup(
        mut lookup: impl FnMut(&'static str) -> Result<Option<String>, ConfigError>,
    ) -> Result<Self, ConfigError> {
        let mut read = |name| {
            lookup(name)?
                .map(|value| value.parse().map_err(|_| ConfigError(name)))
                .transpose()
        };
        Ok(Self {
            default: read("VOLNA_OUTBOUND_PROXY")?.unwrap_or_default(),
            soundcloud: read("VOLNA_SOUNDCLOUD_PROXY")?,
            yandex_music: read("VOLNA_YANDEX_MUSIC_PROXY")?,
            youtube: read("VOLNA_YOUTUBE_PROXY")?,
            spotify: read("VOLNA_SPOTIFY_PROXY")?,
        })
    }

    pub(crate) fn soundcloud(&self) -> &OutboundRoute {
        self.soundcloud.as_ref().unwrap_or(&self.default)
    }
    pub(crate) fn yandex_music(&self) -> &OutboundRoute {
        self.yandex_music.as_ref().unwrap_or(&self.default)
    }
    pub(crate) fn youtube(&self) -> &OutboundRoute {
        self.youtube.as_ref().unwrap_or(&self.default)
    }
    pub(crate) fn spotify(&self) -> &OutboundRoute {
        self.spotify.as_ref().unwrap_or(&self.default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_inherit_unless_explicitly_direct() {
        let config = Outbound::from_lookup(|name| {
            Ok(match name {
                "VOLNA_OUTBOUND_PROXY" => Some("http://user:secret@localhost:8080".into()),
                "VOLNA_YOUTUBE_PROXY" => Some("direct".into()),
                "VOLNA_SPOTIFY_PROXY" => Some("https://localhost:8443".into()),
                _ => None,
            })
        })
        .unwrap();
        assert!(std::ptr::eq(config.soundcloud(), config.yandex_music()));
        assert!(!config.soundcloud().is_direct());
        assert!(config.youtube().is_direct());
        assert!(!std::ptr::eq(config.spotify(), config.soundcloud()));
        assert!(!format!("{config:?}").contains("secret"));
    }

    #[test]
    fn all_configuration_is_validated_and_errors_are_redacted() {
        for name in [
            "VOLNA_OUTBOUND_PROXY",
            "VOLNA_SOUNDCLOUD_PROXY",
            "VOLNA_YANDEX_MUSIC_PROXY",
            "VOLNA_YOUTUBE_PROXY",
            "VOLNA_SPOTIFY_PROXY",
        ] {
            let error = Outbound::from_lookup(|key| {
                Ok((key == name).then(|| "socks5://user:secret@private-host:1080".into()))
            })
            .unwrap_err();
            assert!(error.to_string().contains(name));
            assert!(!format!("{error:?} {error}").contains("secret"));
            assert!(!format!("{error:?} {error}").contains("private-host"));
        }
        let direct = Outbound::from_lookup(|_| Ok(None)).unwrap();
        assert!(direct.spotify().is_direct());
    }
}
