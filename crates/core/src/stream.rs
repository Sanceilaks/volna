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
}

impl Stream for AudioStream {
    type Item = io::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.chunks.as_mut().poll_next(cx)
    }
}
