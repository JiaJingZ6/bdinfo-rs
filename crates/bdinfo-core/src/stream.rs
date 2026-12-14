//! Port of `BDInfo/BDROM/TSStream.cs`.
//!
//! The C# original models streams with an abstract base class plus derived
//! classes and downcasts such as `(TSAudioStream)this` inside `CodecName`.
//! Rust cannot downcast, so the per-kind payload lives in a [`StreamKind`] enum
//! and the display helpers take the [`StreamType`] as an explicit argument.
//! That keeps a single source of truth for the type instead of duplicating it
//! into every payload struct, where it could drift out of sync.
//!
//! Every display string here is reproduced **character for character** from the
//! C# `Description` / `CodecName` getters, including the odd ones: the
//! `{value,5:D}` alignment in the audio bitrate yields a leading space for
//! 4-digit values, so `5.1 / 48 kHz /  1536 kbps` really does have two spaces.

use crate::lang;

/// Stream type byte from the TS PMT / CLPI `stream_coding_type` field.
///
/// Discriminants are the on-disc values from the C# `TSStreamType` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(u8)]
pub enum StreamType {
    /// Unrecognised or missing coding type.
    #[default]
    Unknown = 0x00,
    /// MPEG-1 video.
    Mpeg1Video = 0x01,
    /// MPEG-2 video.
    Mpeg2Video = 0x02,
    /// MPEG-4 AVC (H.264) video.
    AvcVideo = 0x1b,
    /// MPEG-4 MVC video, the second eye of a 3D presentation.
    MvcVideo = 0x20,
    /// MPEG-H HEVC (H.265) video.
    HevcVideo = 0x24,
    /// VC-1 video.
    Vc1Video = 0xea,
    /// MPEG-1 audio.
    Mpeg1Audio = 0x03,
    /// MPEG-2 audio.
    Mpeg2Audio = 0x04,
    /// MPEG-2 AAC audio.
    Mpeg2AacAudio = 0x0f,
    /// MPEG-4 AAC audio.
    Mpeg4AacAudio = 0x11,
    /// Linear PCM audio.
    LpcmAudio = 0x80,
    /// Dolby Digital (AC-3) audio.
    Ac3Audio = 0x81,
    /// Dolby Digital Plus (E-AC-3) audio.
    Ac3PlusAudio = 0x84,
    /// Dolby Digital Plus secondary audio.
    Ac3PlusSecondaryAudio = 0xa1,
    /// Dolby TrueHD audio, optionally carrying an AC-3 core.
    Ac3TrueHdAudio = 0x83,
    /// DTS audio.
    DtsAudio = 0x82,
    /// DTS-HD High Resolution audio.
    DtsHdAudio = 0x85,
    /// DTS Express secondary audio.
    DtsHdSecondaryAudio = 0xa2,
    /// DTS-HD Master Audio.
    DtsHdMasterAudio = 0x86,
    /// Presentation graphics (PGS subtitles).
    PresentationGraphics = 0x90,
    /// Interactive graphics.
    InteractiveGraphics = 0x91,
    /// Text subtitle.
    Subtitle = 0x92,
}

impl StreamType {
    /// Map a raw on-disc byte to a known variant.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            0x01 => Self::Mpeg1Video,
            0x02 => Self::Mpeg2Video,
            0x1b => Self::AvcVideo,
            0x20 => Self::MvcVideo,
            0x24 => Self::HevcVideo,
            0xea => Self::Vc1Video,
            0x03 => Self::Mpeg1Audio,
            0x04 => Self::Mpeg2Audio,
            0x0f => Self::Mpeg2AacAudio,
            0x11 => Self::Mpeg4AacAudio,
            0x80 => Self::LpcmAudio,
            0x81 => Self::Ac3Audio,
            0x83 => Self::Ac3TrueHdAudio,
            0x84 => Self::Ac3PlusAudio,
            0x85 => Self::DtsHdAudio,
            0x86 => Self::DtsHdMasterAudio,
            0x82 => Self::DtsAudio,
            0x90 => Self::PresentationGraphics,
            0x91 => Self::InteractiveGraphics,
            0x92 => Self::Subtitle,
            0xa1 => Self::Ac3PlusSecondaryAudio,
            0xa2 => Self::DtsHdSecondaryAudio,
            _ => Self::Unknown,
        }
    }

    /// True for the five video coding types plus MVC.
    #[must_use]
    pub const fn is_video(self) -> bool {
        matches!(
            self,
            Self::Mpeg1Video
                | Self::Mpeg2Video
                | Self::AvcVideo
                | Self::MvcVideo
                | Self::Vc1Video
                | Self::HevcVideo
        )
    }

    /// True for every audio coding type, including secondary streams.
    #[must_use]
    pub const fn is_audio(self) -> bool {
        matches!(
            self,
            Self::Mpeg1Audio
                | Self::Mpeg2Audio
                | Self::Mpeg2AacAudio
                | Self::Mpeg4AacAudio
                | Self::LpcmAudio
                | Self::Ac3Audio
                | Self::Ac3PlusAudio
                | Self::Ac3PlusSecondaryAudio
                | Self::Ac3TrueHdAudio
                | Self::DtsAudio
                | Self::DtsHdAudio
                | Self::DtsHdSecondaryAudio
                | Self::DtsHdMasterAudio
        )
    }

    /// True for presentation and interactive graphics.
    #[must_use]
    pub const fn is_graphics(self) -> bool {
        matches!(self, Self::PresentationGraphics | Self::InteractiveGraphics)
    }

    /// True for the text subtitle type.
    #[must_use]
    pub const fn is_text(self) -> bool {
        matches!(self, Self::Subtitle)
    }
}

/// Video format enumeration from the CLPI `video_format` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum VideoFormat {
    /// Not declared.
    #[default]
    Unknown = 0,
    /// 480i.
    Format480i = 1,
    /// 576i.
    Format576i = 2,
    /// 480p.
    Format480p = 3,
    /// 1080i.
    Format1080i = 4,
    /// 720p.
    Format720p = 5,
    /// 1080p.
    Format1080p = 6,
    /// 576p.
    Format576p = 7,
    /// 2160p.
    Format2160p = 8,
}

impl VideoFormat {
    /// Map a raw nibble to a variant.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Format480i,
            2 => Self::Format576i,
            3 => Self::Format480p,
            4 => Self::Format1080i,
            5 => Self::Format720p,
            6 => Self::Format1080p,
            7 => Self::Format576p,
            8 => Self::Format2160p,
            _ => Self::Unknown,
        }
    }

    /// Frame height implied by the format, or 0 when unknown.
    #[must_use]
    pub const fn height(self) -> i32 {
        match self {
            Self::Format480i | Self::Format480p => 480,
            Self::Format576i | Self::Format576p => 576,
            Self::Format720p => 720,
            Self::Format1080i | Self::Format1080p => 1080,
            Self::Format2160p => 2160,
            Self::Unknown => 0,
        }
    }

    /// Whether the format is interlaced.
    #[must_use]
    pub const fn is_interlaced(self) -> bool {
        matches!(
            self,
            Self::Format480i | Self::Format576i | Self::Format1080i
        )
    }
}

/// Frame rate enumeration from the CLPI `frame_rate` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum FrameRate {
    /// Not declared.
    #[default]
    Unknown = 0,
    /// 23.976 fps.
    Fps23_976 = 1,
    /// 24 fps.
    Fps24 = 2,
    /// 25 fps.
    Fps25 = 3,
    /// 29.97 fps.
    Fps29_97 = 4,
    /// 50 fps.
    Fps50 = 6,
    /// 59.94 fps.
    Fps59_94 = 7,
}

impl FrameRate {
    /// Map a raw nibble to a variant.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Fps23_976,
            2 => Self::Fps24,
            3 => Self::Fps25,
            4 => Self::Fps29_97,
            6 => Self::Fps50,
            7 => Self::Fps59_94,
            _ => Self::Unknown,
        }
    }

    /// Exact rational form as `(numerator, denominator)`, or `(0, 0)`.
    #[must_use]
    pub const fn numerator_denominator(self) -> (i32, i32) {
        match self {
            Self::Fps23_976 => (24_000, 1_001),
            Self::Fps24 => (24_000, 1_000),
            Self::Fps25 => (25_000, 1_000),
            Self::Fps29_97 => (30_000, 1_001),
            Self::Fps50 => (50_000, 1_000),
            Self::Fps59_94 => (60_000, 1_001),
            Self::Unknown => (0, 0),
        }
    }
}

/// Display aspect ratio from the CLPI `aspect_ratio` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum AspectRatio {
    /// Not declared.
    #[default]
    Unknown = 0,
    /// 4:3.
    R4x3 = 2,
    /// 16:9.
    R16x9 = 3,
    /// 2.21:1.
    R2_21 = 4,
}

impl AspectRatio {
    /// Map a raw nibble to a variant.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            2 => Self::R4x3,
            3 => Self::R16x9,
            4 => Self::R2_21,
            _ => Self::Unknown,
        }
    }
}

/// Audio channel layout from the CLPI `channel_layout` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ChannelLayout {
    /// Not declared.
    #[default]
    Unknown = 0,
    /// Mono.
    Mono = 1,
    /// Stereo.
    Stereo = 3,
    /// Multi-channel (reported as 5.1 when the count is unknown).
    Multi = 6,
    /// Combination of layouts.
    Combo = 12,
}

impl ChannelLayout {
    /// Map a raw nibble to a variant.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Mono,
            3 => Self::Stereo,
            6 => Self::Multi,
            12 => Self::Combo,
            _ => Self::Unknown,
        }
    }
}

/// Audio sample rate from the CLPI `sample_rate` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum SampleRate {
    /// Not declared.
    #[default]
    Unknown = 0,
    /// 48 kHz.
    Khz48 = 1,
    /// 96 kHz.
    Khz96 = 4,
    /// 192 kHz.
    Khz192 = 5,
    /// 48 or 192 kHz.
    Khz48Or192 = 12,
    /// 48 or 96 kHz.
    Khz48Or96 = 14,
}

impl SampleRate {
    /// Map a raw nibble to a variant.
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Khz48,
            4 => Self::Khz96,
            5 => Self::Khz192,
            12 => Self::Khz48Or192,
            14 => Self::Khz48Or96,
            _ => Self::Unknown,
        }
    }

    /// Resolve to a concrete rate in Hz, or 0 for the ambiguous/unknown cases.
    #[must_use]
    pub const fn to_hz(self) -> i32 {
        match self {
            Self::Khz48 => 48_000,
            Self::Khz96 | Self::Khz48Or96 => 96_000,
            Self::Khz192 | Self::Khz48Or192 => 192_000,
            Self::Unknown => 0,
        }
    }
}

/// Audio mode inferred by the bitstream parsers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioMode {
    /// Not determined.
    #[default]
    Unknown,
    /// Two independent mono channels.
    DualMono,
    /// Plain stereo.
    Stereo,
    /// Dolby Surround matrixed stereo.
    Surround,
    /// Extended (AC-3 EX / DTS-ES) layout.
    Extended,
    /// Joint stereo.
    JointStereo,
    /// Single channel.
    Mono,
}

/// A PMT descriptor attached to a stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Descriptor {
    /// Descriptor tag.
    pub name: u8,
    /// Descriptor payload.
    pub value: Vec<u8>,
}

/// HEVC-specific metadata gathered from VPS/SPS/PPS/SEI.
///
/// Populated by the HEVC codec parser in a later stage; this stage only needs
/// the format-summary list that feeds [`VideoInfo::description`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HevcExtended {
    /// Short human-readable format tags, joined with `" / "` in descriptions.
    ///
    /// Typical entries: `"4:2:0"`, `"10 bits"`, `"HDR10"`, `"BT.2020"`.
    pub extended_format_info: Vec<String>,
}

/// Video stream attributes.
///
/// `width` is never populated by the CLPI path (the on-disc field only carries
/// the format, not a pixel width); it is reserved for codec-level parsing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoInfo {
    /// Pixel width, 0 when unknown.
    pub width: i32,
    /// Frame height, derived from [`VideoFormat`].
    pub height: i32,
    /// Interlaced flag, derived from [`VideoFormat`].
    pub is_interlaced: bool,
    /// Frame rate numerator, e.g. 24000 for 23.976 fps.
    pub frame_rate_num: i32,
    /// Frame rate denominator, e.g. 1001 for 23.976 fps.
    pub frame_rate_den: i32,
    /// Declared video format.
    pub video_format: VideoFormat,
    /// Declared frame rate.
    pub frame_rate: FrameRate,
    /// Declared aspect ratio.
    pub aspect_ratio: AspectRatio,
    /// Codec profile string, e.g. `"High Profile 4.1"`.
    pub encoding_profile: Option<String>,
    /// `Some(true)` for the right eye, `Some(false)` for the left, `None` if 2D.
    pub base_view: Option<bool>,
    /// HEVC-only extended metadata.
    pub extended: Option<HevcExtended>,
}

impl VideoInfo {
    /// Apply a [`VideoFormat`], updating height and the interlace flag.
    ///
    /// Mirrors the C# `VideoFormat` setter: the stored enum always updates, but
    /// `Unknown` falls through every `switch` arm and therefore touches neither
    /// height nor the interlace flag.
    pub fn set_video_format(&mut self, format: VideoFormat) {
        self.video_format = format;
        if format != VideoFormat::Unknown {
            self.height = format.height();
            self.is_interlaced = format.is_interlaced();
        }
    }

    /// Apply a [`FrameRate`], updating the rational numerator/denominator.
    pub fn set_frame_rate(&mut self, rate: FrameRate) {
        self.frame_rate = rate;
        let (num, den) = rate.numerator_denominator();
        self.frame_rate_num = num;
        self.frame_rate_den = den;
    }

    /// The `Description` column, e.g. `1080p / 23.976 fps / 16:9 / High Profile 4.1`.
    ///
    /// Bug-compatible with C#: an unrecognised aspect ratio contributes nothing,
    /// and the trailing `" / "` separator is stripped once at the end.
    #[must_use]
    pub fn description(&self) -> String {
        let mut out = String::new();

        if let Some(base_view) = self.base_view {
            out.push_str(if base_view { "Right Eye" } else { "Left Eye" });
            out.push_str(" / ");
        }

        if self.height > 0 {
            out.push_str(&format!(
                "{}{} / ",
                self.height,
                if self.is_interlaced { "i" } else { "p" }
            ));
        }

        if self.frame_rate_num > 0 && self.frame_rate_den > 0 {
            if self.frame_rate_num % self.frame_rate_den == 0 {
                out.push_str(&format!(
                    "{} fps / ",
                    self.frame_rate_num / self.frame_rate_den
                ));
            } else {
                out.push_str(&format!(
                    "{:.3} fps / ",
                    f64::from(self.frame_rate_num) / f64::from(self.frame_rate_den)
                ));
            }
        }

        match self.aspect_ratio {
            AspectRatio::R4x3 => out.push_str("4:3 / "),
            AspectRatio::R16x9 => out.push_str("16:9 / "),
            _ => {}
        }

        if let Some(profile) = &self.encoding_profile {
            out.push_str(profile);
            out.push_str(" / ");
        }

        // The C# path gates this on `StreamType == HEVC_VIDEO`; only the HEVC
        // parser ever attaches `extended`, so the check is implicit here.
        if let Some(extended) = &self.extended {
            if !extended.extended_format_info.is_empty() {
                out.push_str(&extended.extended_format_info.join(" / "));
            }
        }

        if out.ends_with(" / ") {
            out.truncate(out.len() - 3);
        }
        out
    }
}

/// Audio stream attributes.
///
/// `channel_count` excludes the LFE channel, matching BDInfo: a 5.1 track is
/// stored as `channel_count = 5`, `lfe = 1` and displays as `5.1`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioInfo {
    /// Sample rate in Hz, 0 when unknown.
    pub sample_rate: i32,
    /// Channel count excluding LFE.
    pub channel_count: i32,
    /// Bit depth, 0 when unknown.
    pub bit_depth: i32,
    /// LFE channel count.
    pub lfe: i32,
    /// Dialogue normalisation in dB, 0 when absent.
    pub dial_norm: i32,
    /// True when the stream carries extensions such as Atmos or DTS:X.
    pub has_extensions: bool,
    /// Channel mode.
    pub audio_mode: AudioMode,
    /// Layout declared by the CLPI.
    pub channel_layout: ChannelLayout,
    /// Embedded core stream (AC-3 inside TrueHD, DTS core inside DTS-HD MA).
    pub core_stream: Option<Box<AudioCore>>,
    /// Mirrors C# `TSAudioStream.ExtendedData`, which is a `string` for MPEG
    /// audio and AAC and a metadata struct for AC-3 / DTS / TrueHD.
    ///
    /// Only the string form is modelled for now, because the string is what
    /// `CodecName` returns for those types.
    pub extended_name: Option<String>,
}

/// An embedded core stream carried inside another audio stream.
///
/// C#'s `TSAudioStream.CoreStream` is a full stream object, so it carries its
/// own coding type and bitrate in addition to the audio attributes. Modelling
/// it as a bare [`AudioInfo`] would lose the bitrate, which the TrueHD
/// description subtracts to show only the extension-layer rate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioCore {
    /// Coding type of the core (AC-3, DTS, ...).
    pub stream_type: StreamType,
    /// Bitrate of the core in bits per second.
    pub bit_rate: i64,
    /// True for variable-bitrate cores.
    pub is_vbr: bool,
    /// True once the core parser has read enough of the stream.
    pub is_initialized: bool,
    /// Core stream attributes.
    pub info: AudioInfo,
}

impl AudioInfo {
    /// Channel layout column, e.g. `5.1`, `5.1-EX`, `2.0`.
    ///
    /// `ty` is passed in rather than stored to keep [`StreamType`] single-sourced.
    #[must_use]
    pub fn channel_description(&self, ty: StreamType) -> String {
        let mut out = String::new();

        if self.channel_count > 0 {
            out.push_str(&format!("{}.{}", self.channel_count, self.lfe));
        } else {
            match self.channel_layout {
                ChannelLayout::Mono => out.push_str("1.0"),
                ChannelLayout::Stereo => out.push_str("2.0"),
                ChannelLayout::Multi => out.push_str("5.1"),
                _ => {}
            }
        }

        if self.audio_mode != AudioMode::Extended {
            return out;
        }

        match ty {
            StreamType::Ac3Audio => out.push_str("-EX"),
            StreamType::DtsAudio | StreamType::DtsHdAudio | StreamType::DtsHdMasterAudio => {
                out.push_str("-ES");
            }
            _ => {}
        }

        out
    }

    /// The `Description` column, e.g. `5.1 / 48 kHz /  1536 kbps / 16-bit`.
    ///
    /// `ty` and `bit_rate` are passed in because C# reads both off the stream
    /// object itself rather than off the audio attributes.
    ///
    /// Note the double space before a 4-digit bitrate: C# formats it as
    /// `{value,5:D}`, i.e. right-aligned to width 5.
    #[must_use]
    pub fn description(&self, ty: StreamType, bit_rate: i64) -> String {
        let mut out = self.channel_description(ty);

        if self.sample_rate > 0 {
            out.push_str(&format!(" / {} kHz", self.sample_rate / 1000));
        }

        if bit_rate > 0 {
            // TrueHD reports only its extension layer, so the embedded AC-3
            // core rate is subtracted first.
            let core_bit_rate = match (&self.core_stream, ty) {
                (Some(core), StreamType::Ac3TrueHdAudio) => core.bit_rate,
                _ => 0,
            };
            let kbps = ((bit_rate - core_bit_rate) as f64 / 1000.0).round() as u64;
            out.push_str(&format!(" / {kbps:>5} kbps"));
        }

        if self.bit_depth > 0 {
            out.push_str(&format!(" / {}-bit", self.bit_depth));
        }

        if self.dial_norm != 0 {
            out.push_str(&format!(" / DN {}dB", self.dial_norm));
        }

        if self.channel_count == 2 {
            match self.audio_mode {
                AudioMode::DualMono => out.push_str(" / Dual Mono"),
                AudioMode::Surround => out.push_str(" / Dolby Surround"),
                AudioMode::JointStereo => out.push_str(" / Joint Stereo"),
                _ => {}
            }
        }

        if out.ends_with(" / ") {
            out.truncate(out.len() - 3);
        }

        let Some(core) = &self.core_stream else {
            return out;
        };

        let codec = match core.stream_type {
            StreamType::Ac3Audio => "AC3 Embedded",
            StreamType::DtsAudio => "DTS Core",
            StreamType::Ac3PlusAudio => "DD+ Embedded",
            _ => "",
        };

        out.push_str(&format!(
            " ({codec}: {})",
            core.info.description(core.stream_type, core.bit_rate)
        ));
        out
    }
}

/// Graphics (PGS / IGS) stream attributes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphicsInfo {
    /// Graphics plane width, 0 when unknown.
    pub width: i32,
    /// Graphics plane height, 0 when unknown.
    pub height: i32,
    /// Number of caption frames.
    pub captions: i32,
    /// Number of forced caption frames.
    pub forced_captions: i32,
}

impl GraphicsInfo {
    /// The `Description` column, e.g. `1920x1080 / 24 Captions (2 Forced Captions)`.
    #[must_use]
    pub fn description(&self) -> String {
        let mut out = String::new();

        if self.width > 0 || self.height > 0 {
            out = format!("{}x{}", self.width, self.height);
        }

        if self.captions <= 0 && self.forced_captions <= 0 {
            return out;
        }

        if self.captions > 0 {
            out.push_str(&format!(
                " / {} Caption{}",
                self.captions,
                if self.captions > 1 { "s" } else { "" }
            ));
        }

        if self.forced_captions > 0 {
            let forced = format!(
                "{} Forced Caption{}",
                self.forced_captions,
                if self.forced_captions > 1 { "s" } else { "" }
            );
            if self.captions > 0 {
                out.push_str(&format!(" ({forced})"));
            } else {
                out.push_str(&format!(" / {forced}"));
            }
        }

        out
    }
}

/// Text subtitle stream attributes. Currently carries nothing beyond the base
/// stream fields, matching the empty `TSTextStream` in C#.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextInfo;

/// Per-kind stream payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamKind {
    /// Video stream.
    Video(VideoInfo),
    /// Audio stream.
    Audio(AudioInfo),
    /// Graphics stream.
    Graphics(GraphicsInfo),
    /// Text subtitle stream.
    Text(TextInfo),
    /// Coding type BDInfo does not model in detail.
    Other,
}

/// A single elementary stream, equivalent to C# `TSStream`.
///
/// `PartialEq` only, because `packet_seconds` is an `f64`.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    /// Packet identifier.
    pub pid: u16,
    /// Coding type.
    pub stream_type: StreamType,
    /// PMT descriptors.
    pub descriptors: Vec<Descriptor>,
    /// Average bitrate in bits per second.
    pub bit_rate: i64,
    /// Peak bitrate measured over the PTS window, in bits per second.
    pub active_bit_rate: i64,
    /// True for variable-bitrate streams.
    pub is_vbr: bool,
    /// True once the codec parser has read enough of the stream.
    pub is_initialized: bool,
    /// Three-letter language code, empty when absent.
    pub language_code: String,
    /// Hidden-track flag set by playlist parsing.
    pub is_hidden: bool,
    /// Payload bytes accumulated so far.
    pub payload_bytes: u64,
    /// Transport packets accumulated so far.
    pub packet_count: u64,
    /// Presentation seconds accumulated over video windows.
    pub packet_seconds: f64,
    /// 3D angle index, 0 for the base presentation.
    pub angle_index: usize,
    /// Per-kind payload.
    pub kind: StreamKind,
}

impl Stream {
    /// Build a stream with the given coding type and an empty payload of the
    /// matching kind, mirroring the C# constructors.
    #[must_use]
    pub fn new(pid: u16, stream_type: StreamType) -> Self {
        let kind = if stream_type.is_video() {
            StreamKind::Video(VideoInfo::default())
        } else if stream_type.is_audio() {
            StreamKind::Audio(AudioInfo::default())
        } else if stream_type.is_graphics() {
            StreamKind::Graphics(GraphicsInfo::default())
        } else if stream_type.is_text() {
            StreamKind::Text(TextInfo)
        } else {
            StreamKind::Other
        };

        Self {
            pid,
            stream_type,
            descriptors: Vec::new(),
            bit_rate: 0,
            active_bit_rate: 0,
            // `TSGraphicsStream` and `TSTextStream` set `IsVBR = true` in their
            // constructors; video overrides it in the codec, audio in its own.
            is_vbr: stream_type.is_graphics() || stream_type.is_text(),
            is_initialized: false,
            language_code: String::new(),
            is_hidden: false,
            payload_bytes: 0,
            packet_count: 0,
            packet_seconds: 0.0,
            angle_index: 0,
            kind,
        }
    }

    /// The audio layout column, or an empty string for other kinds.
    ///
    /// The C# report reads `TSAudioStream.ChannelDescription` directly off a
    /// `TSStream`; keeping it here avoids a cast at every call site.
    #[must_use]
    pub fn channel_description(&self) -> String {
        match &self.kind {
            StreamKind::Audio(info) => info.channel_description(self.stream_type),
            _ => String::new(),
        }
    }

    /// Bytes carried by this stream's transport packets (192 per packet).
    #[must_use]
    pub const fn packet_size(&self) -> u64 {
        self.packet_count * 192
    }

    /// Resolved language name, or the raw code when it is not in the table.
    ///
    /// C# caches this in a `LanguageName` field set by the `LanguageCode`
    /// setter; resolving on demand removes the chance of the two drifting.
    #[must_use]
    pub fn language_name(&self) -> &str {
        lang::get_name(&self.language_code)
    }

    /// Borrow the video payload, if this is a video stream.
    #[must_use]
    pub const fn video(&self) -> Option<&VideoInfo> {
        match &self.kind {
            StreamKind::Video(v) => Some(v),
            _ => None,
        }
    }

    /// Mutably borrow the video payload, if this is a video stream.
    pub fn video_mut(&mut self) -> Option<&mut VideoInfo> {
        match &mut self.kind {
            StreamKind::Video(v) => Some(v),
            _ => None,
        }
    }

    /// Borrow the audio payload, if this is an audio stream.
    #[must_use]
    pub const fn audio(&self) -> Option<&AudioInfo> {
        match &self.kind {
            StreamKind::Audio(a) => Some(a),
            _ => None,
        }
    }

    /// Mutably borrow the audio payload, if this is an audio stream.
    pub fn audio_mut(&mut self) -> Option<&mut AudioInfo> {
        match &mut self.kind {
            StreamKind::Audio(a) => Some(a),
            _ => None,
        }
    }

    /// Borrow the graphics payload, if this is a graphics stream.
    #[must_use]
    pub const fn graphics(&self) -> Option<&GraphicsInfo> {
        match &self.kind {
            StreamKind::Graphics(g) => Some(g),
            _ => None,
        }
    }

    /// Mutably borrow the graphics payload, if this is a graphics stream.
    pub fn graphics_mut(&mut self) -> Option<&mut GraphicsInfo> {
        match &mut self.kind {
            StreamKind::Graphics(g) => Some(g),
            _ => None,
        }
    }

    /// Full codec name, equivalent to C# `CodecName`.
    #[must_use]
    pub fn codec_name(&self) -> String {
        let audio = || self.audio();

        match self.stream_type {
            StreamType::Mpeg1Video => "MPEG-1 Video".into(),
            StreamType::Mpeg2Video => "MPEG-2 Video".into(),
            StreamType::AvcVideo => "MPEG-4 AVC Video".into(),
            StreamType::MvcVideo => "MPEG-4 MVC Video".into(),
            StreamType::HevcVideo => "MPEG-H HEVC Video".into(),
            StreamType::Vc1Video => "VC-1 Video".into(),

            // C# returns `(string)ExtendedData` here, which is null until the
            // audio parser fills it in.
            StreamType::Mpeg1Audio
            | StreamType::Mpeg2Audio
            | StreamType::Mpeg2AacAudio
            | StreamType::Mpeg4AacAudio => audio()
                .and_then(|a| a.extended_name.clone())
                .unwrap_or_default(),

            StreamType::LpcmAudio => "LPCM Audio".into(),
            StreamType::Ac3Audio => {
                if audio().is_some_and(|a| a.audio_mode == AudioMode::Extended) {
                    "Dolby Digital EX Audio".into()
                } else {
                    "Dolby Digital Audio".into()
                }
            }
            StreamType::Ac3PlusAudio => {
                if audio().is_some_and(|a| a.has_extensions) {
                    "Dolby Digital Plus/Atmos Audio".into()
                } else {
                    "Dolby Digital Plus Audio".into()
                }
            }
            StreamType::Ac3PlusSecondaryAudio => "Dolby Digital Plus Audio".into(),
            StreamType::Ac3TrueHdAudio => {
                if audio().is_some_and(|a| a.has_extensions) {
                    "Dolby TrueHD/Atmos Audio".into()
                } else {
                    "Dolby TrueHD Audio".into()
                }
            }
            StreamType::DtsAudio => {
                if audio().is_some_and(|a| a.audio_mode == AudioMode::Extended) {
                    "DTS-ES Audio".into()
                } else {
                    "DTS Audio".into()
                }
            }
            StreamType::DtsHdAudio => {
                if audio().is_some_and(|a| a.has_extensions) {
                    "DTS:X High-Res Audio".into()
                } else {
                    "DTS-HD High-Res Audio".into()
                }
            }
            StreamType::DtsHdSecondaryAudio => "DTS Express".into(),
            StreamType::DtsHdMasterAudio => {
                if audio().is_some_and(|a| a.has_extensions) {
                    "DTS:X Master Audio".into()
                } else {
                    "DTS-HD Master Audio".into()
                }
            }

            StreamType::PresentationGraphics => "Presentation Graphics".into(),
            StreamType::InteractiveGraphics => "Interactive Graphics".into(),
            StreamType::Subtitle => "Subtitle".into(),
            StreamType::Unknown => "UNKNOWN".into(),
        }
    }

    /// Short codec name used in quick summaries, equivalent to `CodecAltName`.
    #[must_use]
    pub fn codec_alt_name(&self) -> &'static str {
        let audio = self.audio();
        let has_ext = audio.is_some_and(|a| a.has_extensions);

        match self.stream_type {
            StreamType::Mpeg1Video => "MPEG-1",
            StreamType::Mpeg2Video => "MPEG-2",
            StreamType::AvcVideo => "AVC",
            StreamType::MvcVideo => "MVC",
            StreamType::HevcVideo => "HEVC",
            StreamType::Vc1Video => "VC-1",
            StreamType::Mpeg1Audio => "MP1",
            StreamType::Mpeg2Audio => "MP2",
            StreamType::Mpeg2AacAudio => "MPEG-2 AAC",
            StreamType::Mpeg4AacAudio => "MPEG-4 AAC",
            StreamType::LpcmAudio => "LPCM",
            StreamType::Ac3Audio => "DD AC3",
            StreamType::Ac3PlusAudio | StreamType::Ac3PlusSecondaryAudio => "DD AC3+",
            StreamType::Ac3TrueHdAudio => {
                if has_ext {
                    "Dolby Atmos"
                } else {
                    "Dolby TrueHD"
                }
            }
            StreamType::DtsAudio => "DTS",
            StreamType::DtsHdAudio => {
                if has_ext {
                    "DTS:X Hi-Res"
                } else {
                    "DTS-HD Hi-Res"
                }
            }
            StreamType::DtsHdSecondaryAudio => "DTS Express",
            StreamType::DtsHdMasterAudio => {
                if has_ext {
                    "DTS:X Master"
                } else {
                    "DTS-HD Master"
                }
            }
            StreamType::PresentationGraphics => "PGS",
            StreamType::InteractiveGraphics => "IGS",
            StreamType::Subtitle => "SUB",
            StreamType::Unknown => "UNKNOWN",
        }
    }

    /// Compact codec name, equivalent to `CodecShortName`.
    #[must_use]
    pub fn codec_short_name(&self) -> &'static str {
        let audio = self.audio();
        let has_ext = audio.is_some_and(|a| a.has_extensions);
        let extended = audio.is_some_and(|a| a.audio_mode == AudioMode::Extended);

        match self.stream_type {
            StreamType::Mpeg1Video => "MPEG-1",
            StreamType::Mpeg2Video => "MPEG-2",
            StreamType::AvcVideo => "AVC",
            StreamType::MvcVideo => "MVC",
            StreamType::HevcVideo => "HEVC",
            StreamType::Vc1Video => "VC-1",
            StreamType::Mpeg1Audio => "MP1",
            StreamType::Mpeg2Audio => "MP2",
            StreamType::Mpeg2AacAudio => "MPEG-2 AAC",
            StreamType::Mpeg4AacAudio => "MPEG-4 AAC",
            StreamType::LpcmAudio => "LPCM",
            StreamType::Ac3Audio => {
                if extended {
                    "AC3-EX"
                } else {
                    "AC3"
                }
            }
            StreamType::Ac3PlusAudio | StreamType::Ac3PlusSecondaryAudio => "AC3+",
            StreamType::Ac3TrueHdAudio => {
                if has_ext {
                    "Atmos"
                } else {
                    "TrueHD"
                }
            }
            StreamType::DtsAudio => {
                if extended {
                    "DTS-ES"
                } else {
                    "DTS"
                }
            }
            StreamType::DtsHdAudio => {
                if has_ext {
                    "DTS:X HR"
                } else {
                    "DTS-HD HR"
                }
            }
            StreamType::DtsHdSecondaryAudio => "DTS Express",
            StreamType::DtsHdMasterAudio => {
                if has_ext {
                    "DTS:X MA"
                } else {
                    "DTS-HD MA"
                }
            }
            StreamType::PresentationGraphics => "PGS",
            StreamType::InteractiveGraphics => "IGS",
            StreamType::Subtitle => "SUB",
            StreamType::Unknown => "UNKNOWN",
        }
    }

    /// The `Description` column for this stream, dispatching by kind.
    #[must_use]
    pub fn description(&self) -> String {
        match &self.kind {
            StreamKind::Video(v) => v.description(),
            StreamKind::Audio(a) => a.description(self.stream_type, self.bit_rate),
            StreamKind::Graphics(g) => g.description(),
            StreamKind::Text(_) | StreamKind::Other => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(format: VideoFormat, rate: FrameRate, aspect: AspectRatio) -> VideoInfo {
        let mut info = VideoInfo::default();
        info.set_video_format(format);
        info.set_frame_rate(rate);
        info.aspect_ratio = aspect;
        info
    }

    fn audio(
        channels: i32,
        lfe: i32,
        sample_rate: i32,
        bit_depth: i32,
        bit_rate: i64,
    ) -> (AudioInfo, i64) {
        let info = AudioInfo {
            channel_count: channels,
            lfe,
            sample_rate,
            bit_depth,
            ..AudioInfo::default()
        };
        (info, bit_rate)
    }

    #[test]
    fn video_description_matches_csharp() {
        assert_eq!(
            video(
                VideoFormat::Format1080p,
                FrameRate::Fps23_976,
                AspectRatio::R16x9
            )
            .description(),
            "1080p / 23.976 fps / 16:9"
        );

        // Exact frame rates lose the fractional part.
        assert_eq!(
            video(
                VideoFormat::Format2160p,
                FrameRate::Fps24,
                AspectRatio::Unknown
            )
            .description(),
            "2160p / 24 fps"
        );

        assert_eq!(
            video(
                VideoFormat::Format1080i,
                FrameRate::Fps29_97,
                AspectRatio::R16x9
            )
            .description(),
            "1080i / 29.970 fps / 16:9"
        );

        // An unhandled aspect ratio contributes nothing.
        assert_eq!(
            video(
                VideoFormat::Format576p,
                FrameRate::Fps25,
                AspectRatio::Unknown
            )
            .description(),
            "576p / 25 fps"
        );
    }

    #[test]
    fn video_description_appends_profile() {
        let mut info = video(
            VideoFormat::Format1080p,
            FrameRate::Fps23_976,
            AspectRatio::R16x9,
        );
        info.encoding_profile = Some("High Profile 4.1".into());
        assert_eq!(
            info.description(),
            "1080p / 23.976 fps / 16:9 / High Profile 4.1"
        );
    }

    #[test]
    fn video_description_prefixes_eye_for_3d() {
        let mut info = video(
            VideoFormat::Format1080p,
            FrameRate::Fps23_976,
            AspectRatio::R16x9,
        );
        info.base_view = Some(true);
        assert_eq!(info.description(), "Right Eye / 1080p / 23.976 fps / 16:9");

        info.base_view = Some(false);
        assert_eq!(info.description(), "Left Eye / 1080p / 23.976 fps / 16:9");
    }

    #[test]
    fn video_description_appends_hevc_format_tags() {
        let mut info = video(
            VideoFormat::Format2160p,
            FrameRate::Fps23_976,
            AspectRatio::R16x9,
        );
        info.extended = Some(HevcExtended {
            extended_format_info: vec![
                "Main 10 @ Level 5.1 @ High".into(),
                "4:2:0".into(),
                "10 bits".into(),
                "HDR10".into(),
            ],
        });
        assert_eq!(
            info.description(),
            "2160p / 23.976 fps / 16:9 / Main 10 @ Level 5.1 @ High / 4:2:0 / 10 bits / HDR10"
        );
    }

    #[test]
    fn video_format_drives_height_and_interlace() {
        let mut info = VideoInfo::default();
        info.set_video_format(VideoFormat::Format1080i);
        assert_eq!(info.height, 1080);
        assert!(info.is_interlaced);

        info.set_video_format(VideoFormat::Format2160p);
        assert_eq!(info.height, 2160);
        assert!(!info.is_interlaced);

        // Unknown is a no-op, matching the C# setter's unhandled default arm.
        info.set_video_format(VideoFormat::Unknown);
        assert_eq!(info.height, 2160);
        assert!(!info.is_interlaced);
    }

    #[test]
    fn audio_description_matches_csharp() {
        let (info, rate) = audio(5, 1, 48_000, 16, 1_536_000);
        // The leading space before a 4-digit bitrate comes from C#'s
        // `{value,5:D}` alignment; the double space is real output.
        assert_eq!(
            info.description(StreamType::Ac3Audio, rate),
            "5.1 / 48 kHz /  1536 kbps / 16-bit"
        );

        let (info, rate) = audio(2, 0, 48_000, 16, 448_000);
        assert_eq!(
            info.description(StreamType::Ac3Audio, rate),
            "2.0 / 48 kHz /   448 kbps / 16-bit"
        );

        let (info, rate) = audio(5, 1, 96_000, 24, 2_000_000);
        assert_eq!(
            info.description(StreamType::DtsHdMasterAudio, rate),
            "5.1 / 96 kHz /  2000 kbps / 24-bit"
        );
    }

    #[test]
    fn audio_description_uses_clpi_layout_when_count_unknown() {
        let info = AudioInfo {
            channel_layout: ChannelLayout::Multi,
            sample_rate: 48_000,
            ..AudioInfo::default()
        };
        assert_eq!(info.description(StreamType::DtsAudio, 0), "5.1 / 48 kHz");

        let info = AudioInfo {
            channel_layout: ChannelLayout::Mono,
            ..AudioInfo::default()
        };
        assert_eq!(info.description(StreamType::LpcmAudio, 0), "1.0");
    }

    #[test]
    fn audio_description_marks_extended_layouts() {
        let info = AudioInfo {
            channel_count: 5,
            lfe: 1,
            audio_mode: AudioMode::Extended,
            ..AudioInfo::default()
        };
        assert_eq!(info.channel_description(StreamType::Ac3Audio), "5.1-EX");
        assert_eq!(
            info.channel_description(StreamType::DtsHdMasterAudio),
            "5.1-ES"
        );

        let info = AudioInfo {
            channel_count: 2,
            audio_mode: AudioMode::DualMono,
            ..AudioInfo::default()
        };
        assert_eq!(info.description(StreamType::Ac3Audio, 0), "2.0 / Dual Mono");
    }

    #[test]
    fn audio_description_reports_dialnorm() {
        let info = AudioInfo {
            channel_count: 5,
            lfe: 1,
            sample_rate: 48_000,
            dial_norm: -27,
            ..AudioInfo::default()
        };
        assert_eq!(
            info.description(StreamType::Ac3Audio, 0),
            "5.1 / 48 kHz / DN -27dB"
        );
    }

    #[test]
    fn truehd_description_subtracts_and_names_its_core() {
        let core = AudioCore {
            stream_type: StreamType::Ac3Audio,
            bit_rate: 640_000,
            info: AudioInfo {
                channel_count: 5,
                lfe: 1,
                sample_rate: 48_000,
                bit_depth: 16,
                ..AudioInfo::default()
            },
            ..AudioCore::default()
        };
        let info = AudioInfo {
            channel_count: 7,
            lfe: 1,
            sample_rate: 48_000,
            bit_depth: 24,
            core_stream: Some(Box::new(core)),
            ..AudioInfo::default()
        };

        assert_eq!(
            info.description(StreamType::Ac3TrueHdAudio, 3_000_000),
            "7.1 / 48 kHz /  2360 kbps / 24-bit (AC3 Embedded: 5.1 / 48 kHz /   640 kbps / 16-bit)"
        );
    }

    #[test]
    fn dts_hd_description_names_dts_core() {
        let core = AudioCore {
            stream_type: StreamType::DtsAudio,
            bit_rate: 1_509_000,
            info: AudioInfo {
                channel_count: 5,
                lfe: 1,
                sample_rate: 48_000,
                bit_depth: 24,
                ..AudioInfo::default()
            },
            ..AudioCore::default()
        };
        let info = AudioInfo {
            channel_count: 7,
            lfe: 1,
            sample_rate: 48_000,
            bit_depth: 24,
            core_stream: Some(Box::new(core)),
            ..AudioInfo::default()
        };

        // Only TrueHD subtracts its core rate; DTS-HD reports the figure the
        // DTS-HD parser already computed.
        assert_eq!(
            info.description(StreamType::DtsHdMasterAudio, 4_000_000),
            "7.1 / 48 kHz /  4000 kbps / 24-bit (DTS Core: 5.1 / 48 kHz /  1509 kbps / 24-bit)"
        );
    }

    #[test]
    fn graphics_description_matches_csharp() {
        let info = GraphicsInfo {
            width: 1920,
            height: 1080,
            captions: 24,
            forced_captions: 2,
        };
        assert_eq!(
            info.description(),
            "1920x1080 / 24 Captions (2 Forced Captions)"
        );

        let info = GraphicsInfo {
            width: 1920,
            height: 1080,
            captions: 0,
            forced_captions: 1,
        };
        assert_eq!(info.description(), "1920x1080 / 1 Forced Caption");

        let info = GraphicsInfo {
            width: 1920,
            height: 1080,
            ..GraphicsInfo::default()
        };
        assert_eq!(info.description(), "1920x1080");
    }

    #[test]
    fn codec_names_match_csharp() {
        let cases = [
            (StreamType::Mpeg2Video, "MPEG-2 Video"),
            (StreamType::AvcVideo, "MPEG-4 AVC Video"),
            (StreamType::MvcVideo, "MPEG-4 MVC Video"),
            (StreamType::HevcVideo, "MPEG-H HEVC Video"),
            (StreamType::Vc1Video, "VC-1 Video"),
            (StreamType::LpcmAudio, "LPCM Audio"),
            (StreamType::Ac3Audio, "Dolby Digital Audio"),
            (StreamType::Ac3PlusAudio, "Dolby Digital Plus Audio"),
            (
                StreamType::Ac3PlusSecondaryAudio,
                "Dolby Digital Plus Audio",
            ),
            (StreamType::Ac3TrueHdAudio, "Dolby TrueHD Audio"),
            (StreamType::DtsAudio, "DTS Audio"),
            (StreamType::DtsHdAudio, "DTS-HD High-Res Audio"),
            (StreamType::DtsHdMasterAudio, "DTS-HD Master Audio"),
            (StreamType::DtsHdSecondaryAudio, "DTS Express"),
            (StreamType::PresentationGraphics, "Presentation Graphics"),
            (StreamType::InteractiveGraphics, "Interactive Graphics"),
            (StreamType::Subtitle, "Subtitle"),
            (StreamType::Unknown, "UNKNOWN"),
        ];
        for (ty, expected) in cases {
            assert_eq!(Stream::new(0, ty).codec_name(), expected, "{ty:?}");
        }
    }

    #[test]
    fn codec_names_reflect_extensions() {
        let mut stream = Stream::new(0x1100, StreamType::Ac3TrueHdAudio);
        stream.audio_mut().unwrap().has_extensions = true;
        assert_eq!(stream.codec_name(), "Dolby TrueHD/Atmos Audio");
        assert_eq!(stream.codec_alt_name(), "Dolby Atmos");
        assert_eq!(stream.codec_short_name(), "Atmos");

        let mut stream = Stream::new(0x1100, StreamType::DtsHdMasterAudio);
        stream.audio_mut().unwrap().has_extensions = true;
        assert_eq!(stream.codec_name(), "DTS:X Master Audio");
        assert_eq!(stream.codec_short_name(), "DTS:X MA");

        let mut stream = Stream::new(0x1100, StreamType::Ac3Audio);
        stream.audio_mut().unwrap().audio_mode = AudioMode::Extended;
        assert_eq!(stream.codec_name(), "Dolby Digital EX Audio");
        assert_eq!(stream.codec_short_name(), "AC3-EX");
    }

    #[test]
    fn mpeg_audio_codec_name_comes_from_extended_data() {
        let mut stream = Stream::new(0x1100, StreamType::Mpeg1Audio);
        assert_eq!(stream.codec_name(), "");
        stream.audio_mut().unwrap().extended_name = Some("MPEG-1 Layer 2".into());
        assert_eq!(stream.codec_name(), "MPEG-1 Layer 2");
    }

    #[test]
    fn text_stream_description_is_empty() {
        let stream = Stream::new(0x1a00, StreamType::Subtitle);
        assert_eq!(stream.description(), "");
        assert_eq!(stream.codec_alt_name(), "SUB");
    }

    #[test]
    fn stream_carries_language_and_packet_maths() {
        let mut stream = Stream::new(0x1200, StreamType::PresentationGraphics);
        stream.language_code = "jpn".into();
        assert_eq!(stream.language_name(), "Japanese");

        stream.packet_count = 3;
        assert_eq!(stream.packet_size(), 576);
    }

    #[test]
    fn stream_kind_matches_coding_type() {
        assert!(matches!(
            Stream::new(0, StreamType::HevcVideo).kind,
            StreamKind::Video(_)
        ));
        assert!(matches!(
            Stream::new(0, StreamType::Ac3Audio).kind,
            StreamKind::Audio(_)
        ));
        assert!(matches!(
            Stream::new(0, StreamType::PresentationGraphics).kind,
            StreamKind::Graphics(_)
        ));
        assert!(matches!(
            Stream::new(0, StreamType::Subtitle).kind,
            StreamKind::Text(_)
        ));
        assert!(matches!(
            Stream::new(0, StreamType::Unknown).kind,
            StreamKind::Other
        ));
    }
}
