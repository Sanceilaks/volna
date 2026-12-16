//! Server-selected HTTP routing, independent of provider origin policy.
use std::{fmt, str::FromStr};

use reqwest::{ClientBuilder, Proxy};
use url::Url;

/// One validated, immutable outbound route. The default is explicit direct mode.
/// Debug output never includes proxy addresses.
#[derive(Default)]
pub struct OutboundRoute(Option<Box<Proxy>>);

impl fmt::Debug for OutboundRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match &self.0 {
            None => "Direct",
            Some(_) => "Proxy(<redacted>)",
        })
    }
}

/// Invalid startup configuration. Neither Display nor Debug retains input.
#[derive(Debug)]
pub struct TransportConfigError;

impl fmt::Display for TransportConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "expected direct or an HTTP/HTTPS proxy URL with a host and no path, query or fragment",
        )
    }
}

impl std::error::Error for TransportConfigError {}

impl FromStr for OutboundRoute {
    type Err = TransportConfigError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "direct" {
            return Ok(Self::default());
        }
        let url = Url::parse(value).map_err(|_| TransportConfigError)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !matches!(url.path(), "" | "/")
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(TransportConfigError);
        }
        let proxy = Proxy::all(url).map_err(|_| TransportConfigError)?;
        Ok(Self(Some(Box::new(proxy))))
    }
}

impl OutboundRoute {
    /// Whether this route ignores all proxies, including ambient settings.
    pub fn is_direct(&self) -> bool {
        self.0.is_none()
    }

    /// Apply routing without replacing provider timeouts or redirect checks.
    pub fn apply(&self, builder: ClientBuilder) -> ClientBuilder {
        let builder = builder.no_proxy();
        match self.0.as_deref() {
            None => builder,
            Some(proxy) => builder.proxy(proxy.clone()),
        }
    }
}

/// A safe diagnostic label, never an address, URL, or credential.
///
/// CONNECT authentication errors are opaque in reqwest's public API. Recognize
/// the pinned connector's exact diagnostic, without retaining or logging it.
/// Unknown connector errors still map to `connect`, never to a direct retry.
pub fn transport_failure_reason(error: &reqwest::Error) -> &'static str {
    use std::error::Error;
    let mut source = error.source();
    while let Some(cause) = source {
        if matches!(
            cause.to_string().as_str(),
            "proxy authorization required" | "tunnel error: proxy authorization required"
        ) {
            return "proxy_auth";
        }
        source = cause.source();
    }
    if error.is_timeout() {
        "timeout"
    } else if error.is_redirect() {
        "redirect"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() {
        "body"
    } else if error.is_decode() {
        "decode"
    } else {
        "transport"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_is_strict_and_redacted() {
        for value in [
            "",
            "socks5://localhost:1080",
            "http://",
            "http://host/path",
            "http://host?secret",
            "http://host/#secret",
            "DIRECT",
        ] {
            let error = value.parse::<OutboundRoute>().unwrap_err();
            assert!(!format!("{error:?} {error}").contains("secret"));
        }
        for value in [
            "http://user:secret@localhost:8080",
            "https://localhost:8443",
        ] {
            let route: OutboundRoute = value.parse().unwrap();
            assert_eq!(format!("{route:?}"), "Proxy(<redacted>)");
        }
        assert!("direct".parse::<OutboundRoute>().unwrap().is_direct());
    }
}
