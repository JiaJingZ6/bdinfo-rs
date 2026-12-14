//! Stage ⑤: the elementary-stream bitstream parsers.
//!
//! Each module is a transcription of one `TSCodec*.cs`, keeping the original's
//! read order bit for bit. The C# parsers mutate `TSStream` subclasses through
//! casts (`(TSAudioStream)stream`); here the per-kind payload is borrowed out of
//! [`StreamKind`] into a context struct that also exposes the fields the parsers
//! write on the base stream (bitrate, VBR flag, initialised flag).
//!
//! # Per-PID state lives in the probe, not in the stream
//!
//! `TSCodecHEVC` and `TSCodecPGS` carry state across PES packets in `static`
//! fields and in `stream.ExtendedData`. Both are keyed by the stream here
//! instead, in [`StdProbe`]. That is behaviourally identical for a single
//! demuxer and removes the original's cross-stream interference: two HEVC
//! streams scanned concurrently in the C# build share one set of `static`
//! parameter-set lists.

pub mod dolby;
pub mod dts;
pub mod hevc;
pub mod mpa;
pub mod pgs;
pub mod video;

use std::collections::HashMap;

use crate::buffer::StreamBuffer;
use crate::demux::CodecProbe;
use crate::stream::{AudioInfo, GraphicsInfo, Stream, StreamKind, StreamType, VideoInfo};

/// Bit-level writer used by the codec tests to lay out exact headers.
///
/// Hand-writing payload bytes for these parsers is error-prone (the AC-3 and
/// DTS headers are not byte aligned), so the tests build them field by field
/// the same way the parsers read them.
#[cfg(test)]
pub mod testbits {
    /// Accumulates bits and emits big-endian bytes, zero padded at the end.
    #[derive(Debug, Default)]
    pub struct BitWriter {
        bits: Vec<bool>,
    }

    impl BitWriter {
        /// An empty writer.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Append `count` bits of `value`, most significant bit first.
        pub fn put(&mut self, value: u64, count: u32) -> &mut Self {
            for i in (0..count).rev() {
                self.bits.push((value >> i) & 1 == 1);
            }
            self
        }

        /// Append a single flag bit.
        pub fn flag(&mut self, value: bool) -> &mut Self {
            self.bits.push(value);
            self
        }

        /// Zero-pad to a byte boundary and return the bytes.
        #[must_use]
        pub fn bytes(&self) -> Vec<u8> {
            let mut out = vec![0u8; self.bits.len().div_ceil(8)];
            for (index, bit) in self.bits.iter().enumerate() {
                if *bit {
                    out[index / 8] |= 0x80 >> (index % 8);
                }
            }
            out
        }
    }
}

/// Base-stream fields plus the audio payload, borrowed for one scan.
pub struct AudioCtx<'a> {
    pub stream_type: StreamType,
    pub bit_rate: &'a mut i64,
    pub is_vbr: &'a mut bool,
    pub is_initialized: &'a mut bool,
    pub info: &'a mut AudioInfo,
}

impl<'a> AudioCtx<'a> {
    /// Split an audio stream into its writable parts, or `None` if the coding
    /// type does not carry an audio payload.
    pub fn of(stream: &'a mut Stream) -> Option<Self> {
        let Stream {
            stream_type,
            bit_rate,
            is_vbr,
            is_initialized,
            kind,
            ..
        } = stream;
        match kind {
            StreamKind::Audio(info) => Some(Self {
                stream_type: *stream_type,
                bit_rate,
                is_vbr,
                is_initialized,
                info,
            }),
            _ => None,
        }
    }
}

/// Base-stream fields plus the video payload, borrowed for one scan.
pub struct VideoCtx<'a> {
    pub stream_type: StreamType,
    /// Packet identifier; the HEVC parser needs it for the Dolby Vision guess.
    pub pid: u16,
    pub bit_rate: &'a mut i64,
    pub is_vbr: &'a mut bool,
    pub is_initialized: &'a mut bool,
    pub info: &'a mut VideoInfo,
}

impl<'a> VideoCtx<'a> {
    /// Split a video stream into its writable parts.
    pub fn of(stream: &'a mut Stream) -> Option<Self> {
        let Stream {
            pid,
            stream_type,
            bit_rate,
            is_vbr,
            is_initialized,
            kind,
            ..
        } = stream;
        match kind {
            StreamKind::Video(info) => Some(Self {
                stream_type: *stream_type,
                pid: *pid,
                bit_rate,
                is_vbr,
                is_initialized,
                info,
            }),
            _ => None,
        }
    }
}

/// Graphics payload plus the initialised flag.
pub struct GraphicsCtx<'a> {
    pub is_vbr: &'a mut bool,
    pub is_initialized: &'a mut bool,
    pub info: &'a mut GraphicsInfo,
}

impl<'a> GraphicsCtx<'a> {
    /// Split a graphics stream into its writable parts.
    pub fn of(stream: &'a mut Stream) -> Option<Self> {
        let Stream {
            is_vbr,
            is_initialized,
            kind,
            ..
        } = stream;
        match kind {
            StreamKind::Graphics(info) => Some(Self {
                is_vbr,
                is_initialized,
                info,
            }),
            _ => None,
        }
    }
}

/// The real codec probe: dispatches to the stage ⑤ parsers.
///
/// Mirrors `TSStreamFile.ScanStream`. `full_scan` gates the PGS parser exactly
/// as the original's `isFullScan` does: a quick scan just marks the stream
/// initialised without counting captions.
#[derive(Debug)]
pub struct StdProbe {
    /// Mirrors `isFullScan`; see [`crate::demux::DemuxOptions::full_scan`].
    pub full_scan: bool,
    /// Mirrors `BDInfoLibSettings.ExtendedStreamDiagnostics`.
    pub extended_diagnostics: bool,
    /// Per-PID PGS frame state, standing in for `TSGraphicsStream.LastFrame`.
    pgs_frames: HashMap<u16, pgs::Frame>,
    /// Per-PID HEVC parameter sets and SEI state.
    hevc_states: HashMap<u16, hevc::HevcState>,
}

impl Default for StdProbe {
    fn default() -> Self {
        Self::new(false)
    }
}

impl StdProbe {
    /// Build a probe for a quick (`false`) or full (`true`) scan.
    #[must_use]
    pub fn new(full_scan: bool) -> Self {
        Self {
            full_scan,
            extended_diagnostics: true,
            pgs_frames: HashMap::new(),
            hevc_states: HashMap::new(),
        }
    }

    /// The HEVC state accumulated so far for `pid`, if any.
    #[must_use]
    pub fn hevc_state(&self, pid: u16) -> Option<&hevc::HevcState> {
        self.hevc_states.get(&pid)
    }
}

impl CodecProbe for StdProbe {
    fn scan(
        &mut self,
        stream: &mut Stream,
        payload: &[u8],
        tag: &mut Option<String>,
        bitrate: i64,
    ) {
        let mut buffer = StreamBuffer::new(payload);
        buffer.begin_read();

        match stream.stream_type {
            StreamType::Mpeg2Video => {
                if let Some(mut ctx) = VideoCtx::of(stream) {
                    video::scan_mpeg2(&mut ctx, &mut buffer, tag);
                }
            }
            StreamType::Vc1Video => {
                if let Some(mut ctx) = VideoCtx::of(stream) {
                    video::scan_vc1(&mut ctx, &mut buffer, tag);
                }
            }
            StreamType::AvcVideo => {
                if let Some(mut ctx) = VideoCtx::of(stream) {
                    video::scan_avc(&mut ctx, &mut buffer, tag);
                }
            }
            StreamType::MvcVideo => {
                if let Some(mut ctx) = VideoCtx::of(stream) {
                    video::scan_mvc(&mut ctx, &mut buffer);
                }
            }
            StreamType::HevcVideo => {
                let pid = stream.pid;
                let state = self.hevc_states.entry(pid).or_default();
                let extended_diagnostics = self.extended_diagnostics;
                if let Some(mut ctx) = VideoCtx::of(stream) {
                    hevc::scan(&mut ctx, state, &mut buffer, tag, extended_diagnostics);
                }
            }
            StreamType::Mpeg1Audio | StreamType::Mpeg2Audio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    mpa::scan_mpa(&mut ctx, &mut buffer);
                }
            }
            StreamType::Mpeg2AacAudio | StreamType::Mpeg4AacAudio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    mpa::scan_aac(&mut ctx, &mut buffer);
                }
            }
            StreamType::Ac3Audio | StreamType::Ac3PlusAudio | StreamType::Ac3PlusSecondaryAudio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    dolby::scan_ac3(&mut ctx, &mut buffer, tag);
                }
            }
            StreamType::Ac3TrueHdAudio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    dolby::scan_truehd(&mut ctx, &mut buffer, tag);
                }
            }
            StreamType::LpcmAudio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    mpa::scan_lpcm(&mut ctx, &mut buffer);
                }
            }
            StreamType::DtsAudio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    dts::scan_dts(&mut ctx, &mut buffer, bitrate, tag);
                }
            }
            StreamType::DtsHdAudio
            | StreamType::DtsHdMasterAudio
            | StreamType::DtsHdSecondaryAudio => {
                if let Some(mut ctx) = AudioCtx::of(stream) {
                    dts::scan_dts_hd(&mut ctx, &mut buffer, bitrate, tag);
                }
            }
            StreamType::PresentationGraphics => {
                if self.full_scan {
                    let pid = stream.pid;
                    let mut frame = self.pgs_frames.get(&pid).copied().unwrap_or_default();
                    if let Some(mut ctx) = GraphicsCtx::of(stream) {
                        pgs::scan(&mut ctx, &mut frame, &mut buffer, tag);
                    }
                    self.pgs_frames.insert(pid, frame);
                } else {
                    stream.is_initialized = true;
                }
            }
            _ => stream.is_initialized = true,
        }
    }
}
