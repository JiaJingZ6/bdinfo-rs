//! Port of `BDInfo/BDROM/TSStreamClipFile.cs`.
//!
//! The `.clpi` clip information file is where most of the report's field values
//! actually come from: resolution, interlace flag, frame rate, aspect ratio,
//! channel layout, sample rate and language. The bitstream parsers only fill in
//! what the container does not declare (profile, bit depth, HDR metadata and
//! the measured bitrates), which is why this module comes before the demuxer.
//!
//! # Fidelity notes
//!
//! The C# parser is deliberately shallow: it reads only the `ClipInfo` block and
//! relies on fixed offsets (`clipData[8]` for the stream count, `streamOffset`
//! starting at 10) rather than walking the documented block table. This port
//! keeps the same field extraction and the same skip rule, so the two produce
//! identical results, but turns every unchecked index into an error.
//!
//! Behaviour that is intentionally preserved:
//!
//! * `MVC_VIDEO` entries are skipped, because the C# `case` is an empty `// TODO`.
//!   On a 3D disc the MVC stream still appears later, added from the M2TS PMT.
//! * Unknown coding types are skipped rather than surfaced.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use crate::stream::{
    AspectRatio, ChannelLayout, FrameRate, SampleRate, Stream, StreamType, VideoFormat,
};

/// Clip file magic strings accepted by BDInfo.
const KNOWN_FILE_TYPES: [&str; 3] = ["HDMV0100", "HDMV0200", "HDMV0300"];

/// Length of the fixed header before the first block offset (8 magic + 4 + 4).
const HEADER_LEN: usize = 16;

/// Byte offset of the `ClipInfo` block pointer inside the header.
const CLIP_INFO_POINTER_OFFSET: usize = 12;

/// Errors produced while parsing a clip information file.
#[derive(Debug)]
pub enum ClpiError {
    /// The file is shorter than the fixed header.
    TooShort {
        /// Actual file length.
        actual: usize,
    },
    /// The 8-byte magic is not a clip info file type.
    UnknownFileType(String),
    /// An offset or block length points outside the file.
    OutOfBounds {
        /// What was being read.
        context: &'static str,
        /// The offset that failed.
        offset: usize,
        /// Bytes required from `offset`.
        needed: usize,
        /// Total buffer length.
        len: usize,
    },
    /// A structural field held an impossible value.
    Malformed {
        /// What was being read.
        context: &'static str,
    },
    /// Reading the file from disk failed.
    Io(std::io::Error),
}

impl fmt::Display for ClpiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { actual } => write!(
                f,
                "clip info file is {actual} bytes, shorter than the {HEADER_LEN}-byte header"
            ),
            Self::UnknownFileType(kind) => write!(f, "unknown clip info file type {kind:?}"),
            Self::OutOfBounds {
                context,
                offset,
                needed,
                len,
            } => write!(
                f,
                "clip info {context} at offset {offset} needs {needed} bytes, buffer holds {len}"
            ),
            Self::Malformed { context } => write!(f, "clip info {context} is malformed"),
            Self::Io(e) => write!(f, "reading clip info failed: {e}"),
        }
    }
}

impl std::error::Error for ClpiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ClpiError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Parsed contents of a `.clpi` file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClipInfo {
    /// One of `HDMV0100`, `HDMV0200`, `HDMV0300`.
    pub file_type: String,
    /// Streams keyed by PID.
    ///
    /// A `BTreeMap` rather than a hash map so iteration is PID-ordered and
    /// reports stay byte-stable across runs; the C# `Dictionary` gives no such
    /// guarantee, which is one of the reasons its report needs an explicit sort.
    pub streams: BTreeMap<u16, Stream>,
}

impl ClipInfo {
    /// Parse a clip information file from a byte slice.
    pub fn parse(data: &[u8]) -> Result<Self, ClpiError> {
        if data.len() < HEADER_LEN {
            return Err(ClpiError::TooShort { actual: data.len() });
        }

        let file_type = ascii(&data[0..8]);
        if !KNOWN_FILE_TYPES.contains(&file_type.as_str()) {
            return Err(ClpiError::UnknownFileType(file_type));
        }

        let clip_index = {
            let b = required_slice(data, CLIP_INFO_POINTER_OFFSET, 4, "ClipInfo pointer")?;
            u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
        };
        let clip_len = {
            let b = required_slice(data, clip_index, 4, "ClipInfo length")?;
            u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
        };

        let body_start = clip_index + 4;
        let body_end = body_start
            .checked_add(clip_len)
            .ok_or(ClpiError::Malformed {
                context: "ClipInfo length overflow",
            })?;
        if body_end > data.len() {
            return Err(ClpiError::OutOfBounds {
                context: "ClipInfo block",
                offset: body_start,
                needed: clip_len,
                len: data.len(),
            });
        }
        let body = &data[body_start..body_end];

        let stream_count = *body.get(8).ok_or(ClpiError::OutOfBounds {
            context: "ClipInfo stream count",
            offset: 8,
            needed: 1,
            len: body.len(),
        })? as usize;

        let mut streams = BTreeMap::new();

        // Stream entries start after the 8-byte block magic plus two reserved
        // bytes, matching `var streamOffset = 10;` in the original.
        let mut offset = 10usize;

        for _ in 0..stream_count {
            let pid_bytes = required_slice(body, offset, 2, "stream PID")?;
            let pid = u16::from_be_bytes([pid_bytes[0], pid_bytes[1]]);

            // `offset` now points at the coding-info length byte, so the coding
            // type sits one byte further on.
            let info_start = offset + 2;
            let info_len = required(body, info_start, "StreamCodingInfo length")?;

            // Coding info runs from the byte after the length to the end of the
            // buffer; per-entry bounds are enforced by the accessors below.
            let coding_start = info_start + 1;
            let coding = body.get(coding_start..).ok_or(ClpiError::OutOfBounds {
                context: "StreamCodingInfo",
                offset: coding_start,
                needed: 1,
                len: body.len(),
            })?;
            let stream_type =
                StreamType::from_u8(*coding.first().ok_or(ClpiError::OutOfBounds {
                    context: "StreamCodingInfo",
                    offset: coding_start,
                    needed: 1,
                    len: body.len(),
                })?);

            let mut stream = Stream::new(pid, stream_type);
            let mut keep = true;

            match stream_type {
                // Preserved C# behaviour: MVC is an empty `// TODO`, so no
                // stream is recorded here.
                StreamType::MvcVideo => keep = false,

                StreamType::HevcVideo
                | StreamType::AvcVideo
                | StreamType::Mpeg1Video
                | StreamType::Mpeg2Video
                | StreamType::Vc1Video => {
                    let format_and_rate = required(coding, 1, "video format/frame rate")?;
                    let aspect = required(coding, 2, "video aspect ratio")?;

                    let video = stream
                        .video_mut()
                        .expect("video coding type yields a video payload");
                    video.set_video_format(VideoFormat::from_u8(format_and_rate >> 4));
                    video.set_frame_rate(FrameRate::from_u8(format_and_rate & 0x0f));
                    video.aspect_ratio = AspectRatio::from_u8(aspect >> 4);
                }

                StreamType::Ac3Audio
                | StreamType::Ac3PlusAudio
                | StreamType::Ac3PlusSecondaryAudio
                | StreamType::Ac3TrueHdAudio
                | StreamType::DtsAudio
                | StreamType::DtsHdAudio
                | StreamType::DtsHdMasterAudio
                | StreamType::DtsHdSecondaryAudio
                | StreamType::LpcmAudio
                | StreamType::Mpeg1Audio
                | StreamType::Mpeg2Audio
                | StreamType::Mpeg2AacAudio
                | StreamType::Mpeg4AacAudio => {
                    let layout_and_rate = required(coding, 1, "audio layout/sample rate")?;
                    stream.language_code = ascii(required_slice(coding, 2, 3, "audio language")?);

                    let audio = stream
                        .audio_mut()
                        .expect("audio coding type yields an audio payload");
                    audio.channel_layout = ChannelLayout::from_u8(layout_and_rate >> 4);
                    audio.sample_rate = SampleRate::from_u8(layout_and_rate & 0x0f).to_hz();
                }

                StreamType::InteractiveGraphics | StreamType::PresentationGraphics => {
                    let language = ascii(required_slice(coding, 1, 3, "graphics language")?);
                    stream.language_code = language;
                }

                StreamType::Subtitle => {
                    let language = ascii(required_slice(coding, 2, 3, "subtitle language")?);
                    stream.language_code = language;
                }

                StreamType::Unknown => keep = false,
            }

            if keep {
                // The C# `Dictionary.Add` would throw on a duplicate PID and be
                // caught as a scan error; last-one-wins is close enough and
                // cannot abort an otherwise valid clip.
                streams.insert(pid, stream);
            }

            // `streamOffset += clipData[streamOffset] + 1` in the original: the
            // length byte counts its own payload but not itself.
            offset = info_start + 1 + info_len as usize;
        }

        Ok(Self { file_type, streams })
    }

    /// Read and parse a clip information file from disk.
    pub fn parse_path(path: impl AsRef<Path>) -> Result<Self, ClpiError> {
        let data = std::fs::read(path)?;
        Self::parse(&data)
    }

    /// Video streams in PID order.
    pub fn video_streams(&self) -> impl Iterator<Item = &Stream> {
        self.streams.values().filter(|s| s.stream_type.is_video())
    }

    /// Audio streams in PID order.
    pub fn audio_streams(&self) -> impl Iterator<Item = &Stream> {
        self.streams.values().filter(|s| s.stream_type.is_audio())
    }
}

fn required(slice: &[u8], index: usize, context: &'static str) -> Result<u8, ClpiError> {
    slice.get(index).copied().ok_or(ClpiError::OutOfBounds {
        context,
        offset: index,
        needed: 1,
        len: slice.len(),
    })
}

fn required_slice<'a>(
    slice: &'a [u8],
    index: usize,
    count: usize,
    context: &'static str,
) -> Result<&'a [u8], ClpiError> {
    let end = index + count;
    slice.get(index..end).ok_or(ClpiError::OutOfBounds {
        context,
        offset: index,
        needed: count,
        len: slice.len(),
    })
}

/// Decode bytes as 7-bit ASCII, mapping everything else to `?`.
///
/// This mirrors .NET's `Encoding.ASCII`, which replaces non-ASCII bytes rather
/// than failing, so language codes come out identical.
fn ascii(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| if *b < 0x80 { char::from(*b) } else { '?' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::AspectRatio;

    /// Build a minimal but structurally faithful clip info file.
    ///
    /// Layout follows what the parser walks: a 16-byte header whose field at
    /// offset 12 points at a big-endian block length, then a `ClipInfo` body
    /// where byte 8 is the stream count and entries begin at byte 10.
    struct ClipBuilder {
        body: Vec<u8>,
    }

    impl ClipBuilder {
        fn new() -> Self {
            let mut body = vec![0u8; 10];
            body[0..8].copy_from_slice(b"HDMV0200");
            Self { body }
        }

        fn push_entry(mut self, pid: u16, coding: &[u8]) -> Self {
            self.body.extend_from_slice(&pid.to_be_bytes());
            self.body.push(u8::try_from(coding.len()).unwrap());
            self.body.extend_from_slice(coding);
            self
        }

        fn finish(mut self) -> Vec<u8> {
            let count = u8::try_from(self.stream_count()).unwrap();
            self.body[8] = count;

            let clip_index = 40u32;
            let mut file = vec![0u8; clip_index as usize];
            file[0..8].copy_from_slice(b"HDMV0200");
            file[12..16].copy_from_slice(&clip_index.to_be_bytes());

            let len = u32::try_from(self.body.len()).unwrap();
            file.extend_from_slice(&len.to_be_bytes());
            file.extend_from_slice(&self.body);
            file
        }

        fn stream_count(&self) -> usize {
            // Each entry is PID(2) + length(1) + payload.
            let mut offset = 10;
            let mut count = 0;
            while offset < self.body.len() {
                let len = self.body[offset + 2] as usize;
                offset += 3 + len;
                count += 1;
            }
            count
        }
    }

    #[test]
    fn parses_avc_and_ac3() {
        let file = ClipBuilder::new()
            // 1080p23.976, 16:9
            .push_entry(0x1011, &[0x1b, 0x61, 0x30, 0x00, 0x00])
            // 5.1, 48 kHz, "eng"
            .push_entry(0x1100, &[0x81, 0x61, b'e', b'n', b'g', 0x00])
            .finish();

        let clip = ClipInfo::parse(&file).expect("parse");
        assert_eq!(clip.file_type, "HDMV0200");
        assert_eq!(clip.streams.len(), 2);

        let video = clip.streams.get(&0x1011).expect("video");
        assert_eq!(video.stream_type, StreamType::AvcVideo);
        assert_eq!(video.codec_name(), "MPEG-4 AVC Video");
        let info = video.video().expect("video payload");
        assert_eq!(info.height, 1080);
        assert!(!info.is_interlaced);
        assert_eq!(info.frame_rate_num, 24_000);
        assert_eq!(info.frame_rate_den, 1_001);
        assert_eq!(info.aspect_ratio, AspectRatio::R16x9);
        assert_eq!(video.description(), "1080p / 23.976 fps / 16:9");

        let audio = clip.streams.get(&0x1100).expect("audio");
        assert_eq!(audio.stream_type, StreamType::Ac3Audio);
        assert_eq!(audio.codec_name(), "Dolby Digital Audio");
        assert_eq!(audio.language_code, "eng");
        assert_eq!(audio.language_name(), "English");
        assert_eq!(audio.description(), "5.1 / 48 kHz");
    }

    #[test]
    fn parses_interlaced_and_exact_frame_rates() {
        let file = ClipBuilder::new()
            // 1080i, 25 fps, 16:9
            .push_entry(0x1011, &[0x02, 0x43, 0x30, 0x00, 0x00])
            .finish();

        let clip = ClipInfo::parse(&file).expect("parse");
        let video = clip.streams.get(&0x1011).expect("video");
        assert_eq!(video.description(), "1080i / 25 fps / 16:9");
    }

    #[test]
    fn parses_subtitle_and_graphics_languages() {
        let file = ClipBuilder::new()
            .push_entry(0x1200, &[0x90, b'f', b'r', b'a', 0x00])
            .push_entry(0x1a00, &[0x92, 0x00, b'd', b'e', b'u', 0x00])
            .finish();

        let clip = ClipInfo::parse(&file).expect("parse");
        assert_eq!(clip.streams[&0x1200].language_name(), "French");
        assert_eq!(clip.streams[&0x1200].codec_name(), "Presentation Graphics");
        assert_eq!(clip.streams[&0x1a00].language_name(), "German");
        assert_eq!(clip.streams[&0x1a00].codec_name(), "Subtitle");
    }

    #[test]
    fn skips_mvc_like_the_original() {
        let file = ClipBuilder::new()
            .push_entry(0x1011, &[0x1b, 0x61, 0x30, 0x00, 0x00])
            .push_entry(0x1012, &[0x20, 0x61, 0x30, 0x00, 0x00])
            .finish();

        let clip = ClipInfo::parse(&file).expect("parse");
        assert_eq!(clip.streams.len(), 1);
        assert!(clip.streams.contains_key(&0x1011));
        assert!(!clip.streams.contains_key(&0x1012));
    }

    #[test]
    fn rejects_short_file() {
        let err = ClipInfo::parse(&[0u8; 8]).unwrap_err();
        assert!(matches!(err, ClpiError::TooShort { actual: 8 }));
    }

    #[test]
    fn rejects_unknown_magic() {
        let mut file = vec![0u8; 64];
        file[0..8].copy_from_slice(b"HDMV0400");
        let err = ClipInfo::parse(&file).unwrap_err();
        assert!(matches!(err, ClpiError::UnknownFileType(ref t) if t == "HDMV0400"));
    }

    #[test]
    fn rejects_clip_block_past_end_of_file() {
        let mut file = vec![0u8; 64];
        file[0..8].copy_from_slice(b"HDMV0200");
        file[12..16].copy_from_slice(&40u32.to_be_bytes());
        // Block claims 4096 bytes but only 20 remain.
        file[40..44].copy_from_slice(&4096u32.to_be_bytes());
        let err = ClipInfo::parse(&file).unwrap_err();
        assert!(matches!(err, ClpiError::OutOfBounds { .. }));
    }

    #[test]
    fn ascii_replaces_non_ascii() {
        assert_eq!(ascii(&[0x65, 0xc3, 0x00]), "e?\u{0}");
    }
}
