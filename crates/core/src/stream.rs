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
