//! LavaPlayer's framed track metadata and Java modified UTF-8 strings.

use base64::{Engine, engine::general_purpose::STANDARD};
use cesu8::{from_java_cesu8, to_java_cesu8};

use super::TrackInfo;

const VERSION_FLAG: u32 = 1 << 30;
const LENGTH_MASK: u32 = VERSION_FLAG - 1;
const TRACK_VERSION: u8 = 3;

pub(super) fn encode(info: &TrackInfo) -> Option<String> {
    let mut frame = vec![0; 4];
    frame.push(TRACK_VERSION);
    write_text(&mut frame, &info.title)?;
    write_text(&mut frame, &info.author)?;
    frame.extend_from_slice(&info.length.to_be_bytes());
    write_text(&mut frame, &info.identifier)?;
    frame.push(u8::from(info.is_stream));
    write_optional_text(&mut frame, info.uri.as_deref())?;
    write_optional_text(&mut frame, info.artwork_url.as_deref())?;
    write_optional_text(&mut frame, info.isrc.as_deref())?;
    write_text(&mut frame, &info.source_name)?;
    // Volna sources attach no private source data to the track frame.
    frame.extend_from_slice(&info.position.to_be_bytes());

    let length = u32::try_from(frame.len() - 4).ok()?;
    frame[..4].copy_from_slice(&(VERSION_FLAG | length).to_be_bytes());
    Some(STANDARD.encode(frame))
}

pub(super) fn decode(encoded: &str) -> Option<TrackInfo> {
    let frame = STANDARD.decode(encoded).ok()?;
    let mut cursor = frame.as_slice();
    let header = u32::from_be_bytes(take(&mut cursor)?);
    if header >> 31 != 0 || (header & LENGTH_MASK) as usize != cursor.len() {
        return None;
    }

    let version = if header & VERSION_FLAG == 0 {
        1
    } else {
        take::<1>(&mut cursor)?[0]
    };
    if !(1..=TRACK_VERSION).contains(&version) {
        return None;
    }

    let title = read_text(&mut cursor)?;
    let author = read_text(&mut cursor)?;
    let length = u64::try_from(i64::from_be_bytes(take(&mut cursor)?)).ok()?;
    let identifier = read_text(&mut cursor)?;
    let is_stream = read_bool(&mut cursor)?;
    let uri = if version >= 2 {
        read_optional_text(&mut cursor)?
    } else {
        None
    };
    let artwork_url = if version >= 3 {
        read_optional_text(&mut cursor)?
    } else {
        None
    };
    let isrc = if version >= 3 {
        read_optional_text(&mut cursor)?
    } else {
        None
    };
    let source_name = read_text(&mut cursor)?;

    // Source managers may write opaque data between the source name and the
    // final playback position. Inspect metadata without executing source code.
    let position_bytes = cursor.last_chunk::<8>()?;
    let position = u64::try_from(i64::from_be_bytes(*position_bytes)).ok()?;

    Some(TrackInfo {
        identifier,
        // The metadata endpoint can describe finite tracks. Playback and seek
        // are separate capabilities that this server does not expose yet.
        is_seekable: false,
        author,
        length,
        is_stream,
        position,
        title,
        uri,
        artwork_url,
        isrc,
        source_name,
    })
}

fn write_text(out: &mut Vec<u8>, text: &str) -> Option<()> {
    let bytes = to_java_cesu8(text);
    out.extend_from_slice(&u16::try_from(bytes.len()).ok()?.to_be_bytes());
    out.extend_from_slice(&bytes);
    Some(())
}

fn write_optional_text(out: &mut Vec<u8>, text: Option<&str>) -> Option<()> {
    out.push(u8::from(text.is_some()));
    if let Some(text) = text {
        write_text(out, text)?;
    }
    Some(())
}

fn take<const N: usize>(cursor: &mut &[u8]) -> Option<[u8; N]> {
    let (value, rest) = cursor.split_first_chunk::<N>()?;
    *cursor = rest;
    Some(*value)
}

fn read_text(cursor: &mut &[u8]) -> Option<String> {
    let length = usize::from(u16::from_be_bytes(take(cursor)?));
    let (text, rest) = cursor.split_at_checked(length)?;
    *cursor = rest;
    Some(from_java_cesu8(text).ok()?.into_owned())
}

fn read_bool(cursor: &mut &[u8]) -> Option<bool> {
    Some(take::<1>(cursor)?[0] != 0)
}

fn read_optional_text(cursor: &mut &[u8]) -> Option<Option<String>> {
    if read_bool(cursor)? {
        Some(Some(read_text(cursor)?))
    } else {
        Some(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_lavalink_v2_track_frame() {
        // A v2 frame with three one-character strings, no URI, and a
        // source-specific byte between the source name and the position.
        let frame = [
            0x40, 0, 0, 32, 2, 0, 1, b'T', 0, 1, b'A', 0, 0, 0, 0, 0, 0, 0, 10, 0, 1, b'I', 0, 0,
            0, 1, b'S', 0xff, 0, 0, 0, 0, 0, 0, 0, 3,
        ];
        let info = decode(&STANDARD.encode(frame)).expect("track metadata");
        assert_eq!((info.title.as_str(), info.author.as_str()), ("T", "A"));
        assert_eq!((info.length, info.position), (10, 3));
        assert_eq!(info.source_name, "S");
        assert_eq!(info.artwork_url, None);
    }
}
