use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
};

use bytes::Bytes;
use futures_core::Stream;
use mime::Mime;

use crate::ResolveError;

/// One HTTP byte range. Multipart ranges are deliberately not supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// Inclusive first and last byte offsets.
    Closed { start: u64, end: u64 },
    /// From the first offset through the representation's last byte.
    Open { start: u64 },
    /// At most this many bytes from the end of the representation.
    Suffix { length: u64 },
}

impl ByteRange {
    /// Parse a single range; malformed, overflowing and multipart values are ignored.
    pub fn parse(value: &str) -> Option<Self> {
        let (unit, value) = value.trim().split_once('=')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (start, end) = value.split_once('-')?;
        let number = |s: &str| {
            (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u64>().ok())
                .flatten()
        };
        match (start, end) {
            ("", end) => Some(Self::Suffix {
                length: number(end)?,
            }),
            (start, "") => Some(Self::Open {
                start: number(start)?,
            }),
            (start, end) => {
                let (start, end) = (number(start)?, number(end)?);
                (start <= end).then_some(Self::Closed { start, end })
            }
        }
    }

    /// Resolve inclusive boundaries against the complete representation length.
    pub fn resolve(self, length: u64) -> Option<ResolvedRange> {
        if length == 0 {
            return None;
        }
        let (start, end) = match self {
            Self::Closed { start, end } => (start, end.min(length - 1)),
            Self::Open { start } => (start, length - 1),
            Self::Suffix { length: 0 } => return None,
            Self::Suffix { length: count } => (length.saturating_sub(count), length - 1),
        };
        (start <= end && start < length).then_some(ResolvedRange { start, end, length })
    }

    /// Value suitable for an upstream Range header.
    pub fn header_value(self) -> String {
        match self {
            Self::Closed { start, end } => format!("bytes={start}-{end}"),
            Self::Open { start } => format!("bytes={start}-"),
            Self::Suffix { length } => format!("bytes=-{length}"),
        }
    }
}

/// Validated partial body boundaries and the full representation length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedRange {
    start: u64,
    end: u64,
    length: u64,
}

impl ResolvedRange {
    /// Inclusive first byte offset.
    pub fn start(self) -> u64 {
        self.start
    }

    /// Inclusive last byte offset.
    pub fn end(self) -> u64 {
        self.end
    }

    /// Exact number of bytes returned by this partial body.
    pub fn body_length(self) -> u64 {
        self.end - self.start + 1
    }

    /// Exact size of the complete encoded representation.
    pub fn representation_length(self) -> u64 {
        self.length
    }

    /// Validated value suitable for a Content-Range header.
    pub fn content_range(self) -> String {
        format!("bytes {}-{}/{}", self.start, self.end, self.length)
    }
}

/// Request-scoped range options. Validators are opaque and never cached.
#[derive(Clone, Debug, Default)]
pub struct AudioRequest {
    /// Requested offsets, or a full representation when absent.
    pub range: Option<ByteRange>,
    /// Only strong quoted ETags are supported; dates/weak validators use a full GET.
    pub if_range: Option<String>,
}

/// Opens a stream through the provider registry's type-erased interface.
pub type OpenAudioFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AudioStream, ResolveError>> + Send + 'a>>;

/// The encoded audio representation requested by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    /// Let the source choose a representation.
    Original,
    /// AAC in an MPEG-4 audio container.
    M4a,
    /// MPEG audio.
    Mp3,
    /// FLAC audio.
    Flac,
}

impl AudioFormat {
    /// Check whether an upstream MIME type describes the requested representation.
    pub fn accepts(self, mime: &Mime) -> bool {
        let essence = mime.essence_str();
        match self {
            Self::Original => true,
            Self::M4a => {
                matches!(essence, "audio/mp4" | "audio/m4a" | "audio/x-m4a")
                    && mime.get_param("codecs").is_none_or(|codecs| {
                        matches!(
                            codecs.as_str(),
                            "aac"
                                | "mp4a.40.1"
                                | "mp4a.40.2"
                                | "mp4a.40.3"
                                | "mp4a.40.4"
                                | "mp4a.40.5"
                                | "mp4a.40.6"
                                | "mp4a.40.17"
                                | "mp4a.40.23"
                                | "mp4a.40.29"
                                | "mp4a.40.39"
                                | "mp4a.66"
                                | "mp4a.67"
                                | "mp4a.68"
                        )
                    })
            }
            Self::Mp3 => essence == "audio/mpeg",
            Self::Flac => matches!(essence, "audio/flac" | "audio/x-flac"),
        }
    }
}

/// An opened stream of encoded audio bytes and its representation metadata.
///
/// Chunks are transport buffers. They can split codec frames or contain several
/// frames. Consumers pull chunks at their own pace. The source must release
/// its resources when this value is dropped, including on client disconnect.
/// If a read fails, yield an error and stop. Keep credentials and signed URLs
/// out of the error.
///
/// # Examples
///
/// ```
/// use bytes::Bytes;
/// use futures_util::stream;
/// use volna_core::AudioStream;
///
/// // In a provider, use chunks from the opened source. This fixture uses two
/// // in-memory buffers to demonstrate how the encoded payload is described.
/// let chunks = stream::iter([
///     Ok(Bytes::from_static(&[0x49, 0x44, 0x33])),
///     Ok(Bytes::from_static(&[0x04, 0x00])),
/// ]);
/// let audio = AudioStream::new("audio/mpeg".parse().unwrap(), Some(5), chunks);
/// assert_eq!(audio.content_type().as_ref(), "audio/mpeg");
/// assert_eq!(audio.content_length(), Some(5));
/// ```
pub struct AudioStream {
    content_type: Mime,
    content_length: Option<u64>,
    range: Option<ResolvedRange>,
    accepts_ranges: bool,
    etag: Option<http::HeaderValue>,
    chunks: Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>,
}

impl AudioStream {
    /// Wraps an owned stream. Supply a length only when it is the exact number
    /// of bytes this stream will yield on success.
    pub fn new(
        content_type: Mime,
        content_length: Option<u64>,
        chunks: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    ) -> Self {
        Self {
            content_type,
            content_length,
            range: None,
            accepts_ranges: false,
            etag: None,
            chunks: Box::pin(chunks),
        }
    }

    /// The MIME type of the encoded audio representation.
    pub fn content_type(&self) -> &Mime {
        &self.content_type
    }

    /// The exact payload length in bytes, when known before streaming.
    pub fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    /// Full encoded representation length, not the partial response body length.
    pub fn representation_length(&self) -> Option<u64> {
        self.range
            .map(ResolvedRange::representation_length)
            .or(self.content_length)
    }

    /// Verified partial boundaries; absent for a full response.
    pub fn range(&self) -> Option<ResolvedRange> {
        self.range
    }

    /// Whether this selected representation supports verified byte retrieval.
    pub fn accepts_ranges(&self) -> bool {
        self.accepts_ranges
    }

    /// Strong representation validator, when supplied by the adapter.
    pub fn etag(&self) -> Option<&http::HeaderValue> {
        self.etag.as_ref()
    }

    /// Attach metadata only after checking upstream status and exact boundaries.
    pub fn with_range_metadata(
        mut self,
        range: Option<ResolvedRange>,
        accepts_ranges: bool,
        etag: Option<http::HeaderValue>,
    ) -> Self {
        self.range = range;
        self.accepts_ranges = accepts_ranges;
        self.etag = etag;
        self
    }
}

impl Stream for AudioStream {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.chunks.as_mut().poll_next(cx)
    }
}

#[cfg(test)]
mod range_tests {
    use super::ByteRange;

    #[test]
    fn single_range_parser_and_resolution_cover_empty_and_overflow_edges() {
        for value in [
            "bytes=",
            "bytes=-",
            "bytes=3-2",
            "bytes=+1-2",
            "bytes=1-2,3-4",
            "bytes=18446744073709551616-",
            "items=0-1",
            "bytes=0--1",
        ] {
            assert_eq!(ByteRange::parse(value), None, "{value}");
        }
        for (value, length, expected) in [
            ("bytes=0-0", 1, Some((0, 0, 1))),
            ("Bytes=0-999", 8, Some((0, 7, 8))),
            ("bytes=-999", 8, Some((0, 7, 8))),
            ("bytes=-0", 8, None),
            ("bytes=0-", 0, None),
            ("bytes=-1", 0, None),
            ("bytes=8-", 8, None),
            ("bytes=18446744073709551615-", u64::MAX, None),
            ("bytes=0-", u64::MAX, Some((0, u64::MAX - 1, u64::MAX))),
        ] {
            let actual = ByteRange::parse(value)
                .unwrap()
                .resolve(length)
                .map(|r| (r.start(), r.end(), r.body_length()));
            assert_eq!(actual, expected, "{value} length={length}");
        }
    }
}
