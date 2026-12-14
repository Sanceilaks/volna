//! Caller-supplied OAuth token for a single Yandex Music request.
//!
//! The token is borrowed from the incoming header and is never written to a log line.
//! [`Debug`] and [`Display`] print a fixed redacted marker.

use std::fmt;

use http::HeaderValue;

/// Why a credential header cannot be used.
pub(crate) enum TokenError {
    /// The header is absent, empty, or only whitespace.
    Missing,
    /// The header is not visible ASCII, so it cannot be an OAuth token.
    Malformed,
}

/// OAuth token taken from `X-Yandex-Music-Token` for the current request.
pub(crate) struct Token<'a>(&'a str);

impl<'a> Token<'a> {
    /// Accepts a non-empty ASCII token. Surrounding whitespace is not part of the token.
    pub(crate) fn from_header(header: Option<&'a HeaderValue>) -> Result<Self, TokenError> {
        let Some(header) = header else {
            return Err(TokenError::Missing);
        };
        let raw = header.to_str().map_err(|_| TokenError::Malformed)?;
        let token = raw.trim();
        if token.is_empty() {
            Err(TokenError::Missing)
        } else {
            Ok(Self(token))
        }
    }

    /// Builds the `Authorization` value sent to the catalog.
    pub(crate) fn authorization(&self) -> Result<HeaderValue, TokenError> {
        let mut value = String::with_capacity(self.0.len() + 6);
        value.push_str("OAuth ");
        value.push_str(self.0);
        HeaderValue::from_str(&value).map_err(|_| TokenError::Malformed)
    }
}

impl fmt::Debug for Token<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Token(<redacted>)")
    }
}

impl fmt::Display for Token<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<redacted>")
    }
}
