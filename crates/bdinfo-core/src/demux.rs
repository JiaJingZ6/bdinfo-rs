//! Port of `BDInfo/BDROM/TSStreamFile.cs` — the transport stream demuxer.
//!
//! # What this stage does
//!
//! Reads a `.m2ts` file packet by packet, builds the stream list from the PAT and
//! PMT, parses PES headers for PTS/DTS, and accumulates per-PID payload byte and
//! packet counters. Codec-level parsing (profile, bit depth, HDR) is stage ⑤ and
//! plugs in through [`CodecProbe`]; playlist-level accounting is stage ④ and is
//! deliberately absent here.
//!
//! # File framing
//!
//! Blu-ray `.m2ts` uses **192-byte packets**: a 4-byte arrival timestamp
//! followed by one 188-byte MPEG-2 transport packet. The original encodes this by
//! resetting `TimeCodeParse = 4` every time it re-syncs, then scanning for the
//! next `0x47`. This port keeps that exact cadence, so plain 188-byte `.ts` files
//! are **not** supported — same as the original.
//!
//! # Counter semantics (the part that matters for differential testing)
//!
//! * [`Stream::packet_count`] — one per 188-byte packet whose PID header was
//!   parsed. Counted before the payload is inspected, so PIDs that turn out to
//!   carry nothing useful still accrue packets.
//! * [`Stream::payload_bytes`] — PES payload only: the 4-byte TS header, the
//!   adaptation field and the PES header are all excluded.
//!
//! Both accumulate into a per-PID window that only moves onto the stream object
//! when video PTS parsing triggers a flush. Consequences preserved on purpose:
//!
//! * A file with **no video stream declared in the PMT never flushes**, so
//!   `payload_bytes` and `packet_count` both stay 0.
//! * A window is only flushed when the original's `WindowPackets != 0` guard
//!   passes. A PUSI packet is counted into the window *before* the flush that
//!   precedes its own payload, so a file whose final packet is a PES header
//!   leaves a window holding payload bytes but zero packets — that window is
//!   skipped, and the last PES's payload is lost. In practice the final PES
//!   spans several packets, so the counters do cover the whole file; one-packet
//!   PES arrangements hit the quirk, and [`tests`](crate) pins that behaviour.
//! * Media packets arriving before the PMT are counted as packets but their
//!   payload is dropped, because there is no stream object to route them to.
//!
//! # Deviation from the original
//!
//! The original assembles PTS with `(uint)(Parse & 0xE) << 29`, which is 32-bit
//! arithmetic and silently drops bit 32. This port keeps full 64-bit precision,
//! so values differ only for PTS at or beyond 2^32 ticks — about 13.3 hours in.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{self, Read};
use std::path::Path;

use crate::mpls::Playlist;
use crate::stream::{Stream, StreamType};

/// Read buffer size, matching the original's `dataSize = 5242880`.
const BUFFER_SIZE: usize = 5_242_880;

/// MPEG-2 TS packet size in bytes.
const PACKET_SIZE: usize = 188;

/// Largest PAT/PMT section the original accepts; longer ones are discarded.
const MAX_SECTION_LENGTH: usize = 1021;

/// Size of the PAT/PMT scratch buffers, matching `new byte[1024]`.
const SECTION_BUFFER: usize = 1024;

/// Errors produced while demuxing.
#[derive(Debug)]
pub enum DemuxError {
    /// Reading the underlying file failed.
    Io(io::Error),
}

impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "reading transport stream failed: {e}"),
        }
    }
}

impl std::error::Error for DemuxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
        }
    }
}

impl From<io::Error> for DemuxError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Callback into a codec parser, the counterpart of `TSStreamFile.ScanStream`.
///
/// Stage ⑤ supplies the real implementation. Until then [`NoProbe`] leaves every
/// stream uninitialised, which means the scan never stops early and therefore
/// always reads to end of file.
pub trait CodecProbe {
    /// Inspect the payload bytes of one completed PES packet.
    ///
    /// `bitrate` is the PES-level estimate the original computes for audio
    /// streams only: `TransferLength * 8 / (PTSTransfer / 90000)`. DTS and
    /// DTS-HD use it to fill in "open" or high-resolution bitrates.
    fn scan(&mut self, stream: &mut Stream, payload: &[u8], tag: &mut Option<String>, bitrate: i64);
}

/// A probe that does nothing, leaving `is_initialized` false.
///
/// With this probe the demuxer behaves like `isFullScan = true` in the original:
/// no stream ever reports itself finished, so scanning runs to end of file.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProbe;

impl CodecProbe for NoProbe {
    fn scan(
        &mut self,
        _stream: &mut Stream,
        _payload: &[u8],
        _tag: &mut Option<String>,
        _bitrate: i64,
    ) {
    }
}

/// One bitrate sample, the counterpart of `TSStreamDiagnostics`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamDiagnostic {
    /// Presentation timestamp in seconds.
    pub marker: f64,
    /// Length of the sampling interval in seconds.
    pub interval: f64,
    /// Payload bytes in this window.
    pub bytes: u64,
    /// Packets in this window.
    pub packets: u64,
    /// Slice/frame tag recorded by the codec probe.
    pub tag: Option<String>,
}

/// Result of demuxing one transport stream file.
#[derive(Debug, Clone, Default)]
pub struct DemuxResult {
    /// Total bytes read, including the 4-byte prefixes.
    pub size: u64,
    /// Presentation length in seconds, derived from first and last DTS.
    pub length_seconds: f64,
    /// Streams keyed by PID, in PID order.
    pub streams: BTreeMap<u16, Stream>,
    /// Per-PID bitrate samples, video only.
    pub diagnostics: BTreeMap<u16, Vec<StreamDiagnostic>>,
    /// Playlists handed to the demuxer, with their clip windows filled in.
    pub playlists: Vec<Playlist>,
}

/// The playlists a single stream file participates in, plus the name used to
/// match a clip to this file.
///
/// The original reaches into `TSPlaylistFile` objects held by reference; owning
/// them here avoids threading lifetimes through the packet loop.
#[derive(Debug, Clone, Default)]
pub struct PlaylistSet {
    /// Stream file name, e.g. `"00001.M2TS"`, matched against `clip.name`.
    pub file_name: String,
    /// Playlists that reference this file.
    pub playlists: Vec<Playlist>,
}

impl PlaylistSet {
    /// Wrap the playlists that reference `file_name`.
    #[must_use]
    pub const fn new(file_name: String, playlists: Vec<Playlist>) -> Self {
        Self {
            file_name,
            playlists,
        }
    }

    /// True when there is nothing to account against.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.playlists.is_empty()
    }

    /// Accumulate one flush window onto every clip the window's timestamp falls
    /// inside, then onto that clip's playlist streams.
    ///
    /// Mirrors the clip loop of `TSStreamFile.UpdateStreamBitrate`. In the
    /// original the merged `Streams` map and the `SortedStreams` list share the
    /// same objects, so updating one updates the other; here the list is the
    /// observable copy, so that is what gets measured.
    pub fn apply_window(
        &mut self,
        pid: u16,
        pts: i64,
        pts_diff: i64,
        window_bytes: u64,
        window_packets: u64,
    ) {
        if self.playlists.is_empty() {
            return;
        }

        let name = self.file_name.as_str();
        let stream_time = pts as f64 / 90_000.0;
        let stream_interval = pts_diff as f64 / 90_000.0;
        let stream_offset = stream_time + stream_interval;

        for playlist in &mut self.playlists {
            for clip in &mut playlist.clips {
                if clip.name != name {
                    continue;
                }
                // A zero timestamp means "not yet known" and matches every clip.
                if stream_time != 0.0 && (stream_time < clip.time_in || stream_time > clip.time_out)
                {
                    continue;
                }

                clip.payload_bytes += window_bytes;
                clip.packet_count += window_packets;

                if stream_offset > clip.time_in
                    && stream_offset - clip.time_in > clip.packet_seconds
                {
                    clip.packet_seconds = stream_offset - clip.time_in;
                }

                let angle_index = clip.angle_index;
                let Some(stream) = playlist
                    .sorted_streams
                    .iter_mut()
                    .find(|s| s.pid == pid && s.angle_index == angle_index)
                else {
                    continue;
                };

                stream.payload_bytes += window_bytes;
                stream.packet_count += window_packets;

                if stream.stream_type.is_video() {
                    stream.packet_seconds += stream_interval;
                    if stream.packet_seconds > 0.0 {
                        stream.active_bit_rate = (stream.payload_bytes as f64 * 8.0
                            / stream.packet_seconds)
                            .round() as i64;
                    }
                }

                if stream.stream_type == StreamType::Ac3TrueHdAudio {
                    if let Some(core) = stream.audio().and_then(|a| a.core_stream.as_ref()) {
                        stream.active_bit_rate -= core.bit_rate;
                    }
                }

                // The original keeps one object per PID in both `Streams` and
                // `SortedStreams`, so a single update feeds the report's stream
                // tables and the angle rows alike. Here they are separate
                // copies, so the base-view map is updated alongside.
                if angle_index == 0 {
                    if let Some(mapped) = playlist.streams.get_mut(&pid) {
                        mapped.payload_bytes += window_bytes;
                        mapped.packet_count += window_packets;
                        if mapped.stream_type.is_video() {
                            mapped.packet_seconds += stream_interval;
                            if mapped.packet_seconds > 0.0 {
                                mapped.active_bit_rate =
                                    (mapped.payload_bytes as f64 * 8.0 / mapped.packet_seconds)
                                        .round() as i64;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Recompute every VBR playlist stream from the accumulated clip windows.
    pub fn recompute_vbr_bitrates(&mut self) {
        for playlist in &mut self.playlists {
            playlist.recompute_vbr_bitrates();
        }
    }
}

/// Options controlling a demux run.
#[derive(Debug, Clone, Copy, Default)]
pub struct DemuxOptions {
    /// Mirrors the original's `isFullScan` argument.
    ///
    /// When false, a probe that reports every stream initialised stops the scan
    /// early. With [`NoProbe`] this has no effect.
    pub full_scan: bool,
}

/// Per-PID parser state, the counterpart of `TSStreamState`.
#[derive(Debug, Clone, Default)]
struct StreamState {
    total_packets: u64,
    window_packets: u64,
    total_bytes: u64,
    window_bytes: u64,
    tag: Option<String>,

    transfer_state: bool,
    transfer_count: u64,
    /// Bytes carried by the current chunk, the original's `TransferLength`.
    transfer_length: usize,
    /// Accumulated payload held for the codec probe, `StreamBuffer.TransferLength`.
    buffered_bytes: usize,
    buffer: Vec<u8>,

    packet_length: i32,
    packet_length_variable: bool,
    packet_length_parse: u8,
    packet_parse: u8,

    pts_parse: u8,
    pts: i64,
    pts_last: i64,
    pts_diff: i64,
    pts_count: u64,
    pts_transfer: i64,

    dts_parse: u8,
    dts_temp: i64,
    dts_prev: i64,

    pes_header_length: u8,
    pes_header_flags: u8,

    parse: u32,
}

/// Packet-level parser state, the counterpart of `TSPacketParser`.
///
/// The handful of independent flags mirrors the original's one-field-per-step
/// state machine; collapsing them into an enum would hide the correspondence.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
struct Parser {
    sync: bool,
    time_code_parse: u8,
    packet_length: i32,
    header_parse: u8,

    pusi: u8,
    pid: u16,
    scrambling: u8,
    adaptation_control: u8,

    adaptation_state: bool,
    adaptation_parse: u8,
    variable_packet_end: bool,

    pcr_parse: u8,
    pcr: u64,

    pat: [u8; SECTION_BUFFER],
    pat_offset: usize,
    pat_section_start: bool,
    pat_pointer_field: u8,
    pat_section_length_parse: u8,
    pat_section_length: usize,
    pat_section_parse: u8,
    pat_transfer_state: bool,
    pat_section_number: u8,
    pat_last_section_number: u8,

    pmt_pid: u16,
    pmt: [u8; SECTION_BUFFER],
    pmt_offset: usize,
    pmt_section_start: bool,
    pmt_pointer_field: u8,
    pmt_section_length_parse: u8,
    pmt_section_length: usize,
    pmt_section_parse: u8,
    pmt_transfer_state: bool,
    pmt_section_number: u8,
    pmt_last_section_number: u8,
    pmt_program_info_length: usize,
    pmt_program_descriptor_length_parse: u8,
    pmt_program_descriptor_length: usize,
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            sync: false,
            time_code_parse: 4,
            packet_length: 0,
            header_parse: 0,
            pusi: 0,
            pid: 0,
            scrambling: 0,
            adaptation_control: 0,
            adaptation_state: false,
            adaptation_parse: 0,
            variable_packet_end: false,
            pcr_parse: 0,
            pcr: 0,
            pat: [0; SECTION_BUFFER],
            pat_offset: 0,
            pat_section_start: false,
            pat_pointer_field: 0,
            pat_section_length_parse: 0,
            pat_section_length: 0,
            pat_section_parse: 0,
            pat_transfer_state: false,
            pat_section_number: 0,
            pat_last_section_number: 0,
            pmt_pid: 0xFFFF,
            pmt: [0; SECTION_BUFFER],
            pmt_offset: 0,
            pmt_section_start: false,
            pmt_pointer_field: 0,
            pmt_section_length_parse: 0,
            pmt_section_length: 0,
            pmt_section_parse: 0,
            pmt_transfer_state: false,
            pmt_section_number: 0,
            pmt_last_section_number: 0,
            pmt_program_info_length: 0,
            pmt_program_descriptor_length_parse: 0,
            pmt_program_descriptor_length: 0,
        }
    }
}

/// Transport stream demuxer.
pub struct Demuxer<P: CodecProbe> {
    parser: Parser,
    states: HashMap<u16, StreamState>,
    streams: BTreeMap<u16, Stream>,
    diagnostics: BTreeMap<u16, Vec<StreamDiagnostic>>,
    probe: P,
    options: DemuxOptions,
    playlists: PlaylistSet,

    size: u64,
    length_seconds: f64,
    pts_first: i64,
    pts_last: i64,
    stopped: bool,
}

impl<P: CodecProbe> Demuxer<P> {
    /// Create a demuxer with the given codec probe and options.
    pub fn new(probe: P, options: DemuxOptions) -> Self {
        Self::with_playlists(PlaylistSet::default(), probe, options)
    }

    /// Create a demuxer that also accounts against the given playlists.
    pub fn with_playlists(playlists: PlaylistSet, probe: P, options: DemuxOptions) -> Self {
        Self {
            parser: Parser::default(),
            states: HashMap::new(),
            streams: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            probe,
            options,
            playlists,
            size: 0,
            length_seconds: 0.0,
            pts_first: i64::MAX,
            pts_last: i64::MIN,
            stopped: false,
        }
    }

    /// Flush the trailing window and return everything collected.
    pub fn finish(mut self) -> DemuxResult {
        self.flush_trailing_windows();
        DemuxResult {
            size: self.size,
            length_seconds: self.length_seconds,
            streams: self.streams,
            diagnostics: self.diagnostics,
            playlists: self.playlists.playlists,
        }
    }

    /// Streams discovered so far, in PID order.
    #[must_use]
    pub const fn streams(&self) -> &BTreeMap<u16, Stream> {
        &self.streams
    }

    /// Feed the whole stream from a reader.
    pub fn run<R: Read>(&mut self, reader: &mut R) -> Result<(), DemuxError> {
        let mut buffer = vec![0u8; BUFFER_SIZE];
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            self.feed(&buffer[..read]);
            self.size += read as u64;
            if self.stopped {
                break;
            }
        }
        Ok(())
    }

    /// Walk one buffer of raw bytes, replicating the original's branch order.
    fn feed(&mut self, buf: &[u8]) {
        let len = buf.len();
        let mut i = 0usize;

        while i < len {
            if self.stopped {
                return;
            }

            if !self.parser.sync {
                if self.parser.time_code_parse > 0 {
                    self.parser.time_code_parse -= 1;
                } else if buf[i] == 0x47 {
                    self.parser.sync = true;
                    self.parser.packet_length = PACKET_SIZE as i32 - 1;
                    self.parser.time_code_parse = 4;
                    self.parser.header_parse = 3;
                }
                i += 1;
                continue;
            }

            if self.parser.header_parse > 0 {
                self.header_byte(buf[i]);
                i += 1;
            } else if self.parser.adaptation_state {
                self.parser.packet_length -= 1;
                self.parser.adaptation_parse = buf[i];
                self.parser.adaptation_state = false;
                self.parser.variable_packet_end = true;
                i += 1;
            } else if self.parser.adaptation_parse > 0 {
                self.parser.packet_length -= 1;
                self.parser.adaptation_parse -= 1;
                // PCR occupies 6 bytes once its flag is seen; the original only
                // tracks the count, and nothing downstream consumes the value.
                if self.parser.pcr_parse > 0 {
                    self.parser.pcr_parse -= 1;
                    self.parser.pcr = (self.parser.pcr << 8) | u64::from(buf[i]);
                }
                i += 1;
            } else if self.parser.pid == 0 {
                self.pat_byte(buf[i]);
                i += 1;
            } else if self.parser.pid == self.parser.pmt_pid {
                self.pmt_byte(buf[i]);
                i += 1;
            } else if self.parser.scrambling == 0 && self.streams.contains_key(&self.parser.pid) {
                i += self.pes_chunk(buf, i);
            } else if self.parser.packet_length > 1 {
                // No routable stream: drop the rest of the packet.
                self.parser.packet_length -= 1;
                let remaining = len - i;
                if remaining >= self.parser.packet_length as usize {
                    i += self.parser.packet_length as usize + 1;
                    self.parser.packet_length = 0;
                } else {
                    self.parser.packet_length -= remaining as i32;
                    i = len;
                }
            } else {
                self.parser.packet_length -= 1;
                i += 1;
            }

            if self.parser.packet_length <= 0 {
                self.parser.sync = false;
            }
        }
    }

    /// Parse one of the three fixed header bytes that follow the sync byte.
    fn header_byte(&mut self, byte: u8) {
        self.parser.packet_length -= 1;
        self.parser.header_parse -= 1;

        match self.parser.header_parse {
            2 => {
                self.parser.pusi = (byte >> 6) & 0x1;
                self.parser.pid = u16::from(byte & 0x1f) << 8;
            }
            1 => {
                self.parser.pid |= u16::from(byte);
                let pid = self.parser.pid;

                // The original allocates a state for every PID it sees, not just
                // the ones that end up carrying a stream.
                let state = self.states.entry(pid).or_default();
                state.total_packets += 1;
                state.window_packets += 1;

                if self.parser.pusi != 1 {
                    return;
                }
                if pid == 0 {
                    self.parser.pat_section_start = true;
                    return;
                }
                if pid == self.parser.pmt_pid {
                    self.parser.pmt_section_start = true;
                    return;
                }

                // A new PES began before the previous declared length ran out.
                let open = self
                    .states
                    .get_mut(&pid)
                    .is_some_and(|state| state.transfer_state);
                if open {
                    if let Some(state) = self.states.get_mut(&pid) {
                        state.transfer_state = false;
                        state.transfer_count += 1;
                    }
                    if self.scan_stream(pid) && !self.options.full_scan {
                        self.stopped = true;
                    }
                }
            }
            _ => {
                self.parser.scrambling = (byte >> 6) & 0x3;
                self.parser.adaptation_control = (byte >> 4) & 0x3;
                if (self.parser.adaptation_control & 0x2) == 0x2 {
                    self.parser.adaptation_state = true;
                }
            }
        }
    }

    /// Handle the payload portion of a packet belonging to a tracked stream.
    ///
    /// Returns the number of bytes consumed from `buf` starting at `i`.
    fn pes_chunk(&mut self, buf: &[u8], i: usize) -> usize {
        let remaining = buf.len() - i;
        let pid = self.parser.pid;

        let Some(state) = self.states.get_mut(&pid) else {
            return 1;
        };
        state.parse = (state.parse << 8) + u32::from(buf[i]);

        if state.transfer_state {
            let mut offset = remaining;
            if remaining >= state.packet_length.max(0) as usize
                && state.packet_length > 0
                && !state.packet_length_variable
            {
                offset = state.packet_length as usize;
            } else if remaining >= self.parser.packet_length.max(0) as usize
                && self.parser.packet_length > 0
                && state.packet_length_variable
            {
                offset = self.parser.packet_length as usize;
            }
            if self.parser.packet_length <= offset as i32 {
                offset = self.parser.packet_length.max(0) as usize;
            }
            if offset == 0 {
                // No room left in this packet; let the framing logic re-sync.
                return 1;
            }

            state.transfer_length = offset;
            state.packet_length -= offset as i32;
            self.parser.packet_length -= offset as i32;

            state.total_bytes += offset as u64;
            state.window_bytes += offset as u64;

            // The original keeps the bytes in a buffer for the codec unless the
            // stream is already parsed and is plain audio or text.
            let store = match self.streams.get(&pid) {
                Some(stream) => {
                    !stream.is_initialized
                        || stream.stream_type.is_video()
                        || stream.stream_type.is_graphics()
                }
                None => false,
            };
            if store {
                state.buffer.extend_from_slice(&buf[i..i + offset]);
            } else {
                state.buffered_bytes += offset;
            }

            if state.packet_length_variable && self.parser.variable_packet_end {
                self.parser.variable_packet_end = false;
                state.packet_length_variable = false;
            }

            if state.packet_length != 0 {
                return offset;
            }

            state.transfer_state = false;
            state.transfer_count += 1;
            if self.scan_stream(pid) && !self.options.full_scan {
                self.stopped = true;
            }
            return offset;
        }

        self.parser.packet_length -= 1;

        let stream = self.streams.get(&pid);
        let is_video = stream.is_some_and(|s| s.stream_type.is_video());
        let is_audio = stream.is_some_and(|s| s.stream_type.is_audio());

        if pes_header_found(state.parse, is_video, is_audio) {
            state.packet_length_parse = 2;
            return 1;
        }

        if state.packet_length_parse > 0 {
            state.packet_length_parse -= 1;
            if state.packet_length_parse == 0 {
                state.packet_length = (state.parse & 0xffff) as i32;
                if state.packet_length == 0 {
                    self.parser.variable_packet_end = false;
                    state.packet_length_variable = true;
                }
                state.packet_parse = 3;
            }
            return 1;
        }

        if state.packet_parse > 0 {
            state.packet_length -= 1;
            state.packet_parse -= 1;
            match state.packet_parse {
                2 => {}
                1 => state.pes_header_flags = (state.parse & 0xff) as u8,
                _ => {
                    state.pes_header_length = (state.parse & 0xff) as u8;
                    if (state.pes_header_flags & 0xc0) == 0x80 {
                        state.pts_parse = 5;
                    } else if (state.pes_header_flags & 0xc0) == 0xc0 {
                        state.dts_parse = 10;
                    }
                    if state.pes_header_length == 0 {
                        state.transfer_state = true;
                    }
                }
            }
            return 1;
        }

        if state.pts_parse > 0 {
            state.packet_length -= 1;
            state.pes_header_length = state.pes_header_length.saturating_sub(1);
            state.pts_parse -= 1;

            match state.pts_parse {
                4 => state.pts = i64::from(state.parse & 0xe) << 29,
                3 => state.pts |= i64::from(state.parse & 0xff) << 22,
                2 => state.pts |= i64::from(state.parse & 0xfe) << 14,
                1 => state.pts |= i64::from(state.parse & 0xff) << 7,
                _ => {
                    state.pts |= i64::from((state.parse & 0xfe) >> 1);
                    self.record_pts(pid, is_video, false);
                }
            }
            return 1;
        }

        if state.dts_parse > 0 {
            state.packet_length -= 1;
            state.pes_header_length = state.pes_header_length.saturating_sub(1);
            state.dts_parse -= 1;

            match state.dts_parse {
                9 => state.pts = i64::from(state.parse & 0xe) << 29,
                8 => state.pts |= i64::from(state.parse & 0xff) << 22,
                7 => state.pts |= i64::from(state.parse & 0xfe) << 14,
                6 => state.pts |= i64::from(state.parse & 0xff) << 7,
                5 => {
                    state.pts |= i64::from((state.parse & 0xfe) >> 1);
                    if state.pts > state.pts_last {
                        state.pts_last = state.pts;
                    }
                }
                4 => state.dts_temp = i64::from(state.parse & 0xe) << 29,
                3 => state.dts_temp |= i64::from(state.parse & 0xff) << 22,
                2 => state.dts_temp |= i64::from(state.parse & 0xfe) << 14,
                1 => state.dts_temp |= i64::from(state.parse & 0xff) << 7,
                _ => {
                    state.dts_temp |= i64::from((state.parse & 0xfe) >> 1);
                    self.record_pts(pid, is_video, true);
                }
            }
            return 1;
        }

        if state.pes_header_length > 0 {
            state.packet_length -= 1;
            state.pes_header_length -= 1;
            if state.pes_header_length == 0 {
                state.transfer_state = true;
            }
        }

        1
    }

    /// Book-keeping shared by the PTS-only and PTS+DTS paths.
    fn record_pts(&mut self, pid: u16, is_video: bool, from_dts: bool) {
        let Some(state) = self.states.get_mut(&pid) else {
            return;
        };

        if from_dts {
            state.pts_diff = state.dts_temp - state.dts_prev;
        } else {
            if state.pts != state.pts_last {
                if state.pts_last > 0 {
                    state.pts_transfer = state.pts - state.pts_last;
                }
                state.pts_last = state.pts;
            }
            state.pts_diff = state.pts - state.dts_prev;
        }

        // The bitrate update is driven by whichever timestamp the PES carried,
        // but the file length is always measured in DTS. For a PTS-only PES the
        // original feeds the *stale* `DTSTemp` into the bounds, so such a PES
        // can never extend the range.
        let marker = if from_dts { state.dts_temp } else { state.pts };
        let bound = state.dts_temp;
        let diff = state.pts_diff;

        if state.pts_count > 0 && is_video {
            if self.update_stream_bitrates(pid, marker, diff) && !self.options.full_scan {
                self.stopped = true;
            }
            if bound < self.pts_first {
                self.pts_first = bound;
            }
            if bound > self.pts_last {
                self.pts_last = bound;
            }
            if self.pts_last > self.pts_first {
                self.length_seconds = (self.pts_last - self.pts_first) as f64 / 90_000.0;
            }
        }

        if let Some(state) = self.states.get_mut(&pid) {
            if from_dts {
                state.dts_prev = state.dts_temp;
            } else {
                state.dts_prev = state.pts;
            }
            state.pts_count += 1;
            if state.pes_header_length == 0 {
                state.transfer_state = true;
            }
        }
    }

    /// Run the codec probe for one finished PES and report whether all streams
    /// are now initialised, mirroring the original's `isFinished` contract.
    fn scan_stream(&mut self, pid: u16) -> bool {
        // `ScanStream` computes the audio bitrate estimate from the bytes this
        // PES contributed and the PTS delta it spanned, before the counters are
        // reset for the next packet.
        let (payload, buffered_bytes, pts_transfer) = match self.states.get_mut(&pid) {
            Some(state) => (
                std::mem::take(&mut state.buffer),
                state.buffered_bytes,
                state.pts_transfer,
            ),
            None => return false,
        };
        if let Some(state) = self.states.get_mut(&pid) {
            state.buffered_bytes = 0;
            state.transfer_length = 0;
        }

        // `StreamBuffer.TransferLength` is the sum of *every* chunk of this
        // PES, not just the last one. Stored chunks live in `payload`; chunks
        // skipped after the stream was initialised were counted separately.
        let pes_bytes = payload.len() + buffered_bytes;
        let bitrate = match self.streams.get(&pid) {
            Some(stream) if stream.stream_type.is_audio() && pts_transfer > 0 => {
                (pes_bytes as f64 * 8.0 / (pts_transfer as f64 / 90_000.0)).round() as i64
            }
            _ => 0,
        };

        let mut tag = self.states.get_mut(&pid).and_then(|s| s.tag.take());
        if let Some(stream) = self.streams.get_mut(&pid) {
            self.probe.scan(stream, &payload, &mut tag, bitrate);
        }
        if let Some(state) = self.states.get_mut(&pid) {
            state.tag = tag;
            state.buffer = payload;
            state.buffer.clear();
        }

        // The original also refuses to finish when a 3D playlist has an MVC
        // stream without its AVC counterpart, because the base view is the one
        // that carries the timing.
        let mut avc_present = false;
        let mut mvc_present = false;
        for stream in self.streams.values() {
            if !stream.is_initialized {
                return false;
            }
            match stream.stream_type {
                StreamType::AvcVideo => avc_present = true,
                StreamType::MvcVideo => mvc_present = true,
                _ => {}
            }
        }
        !mvc_present || avc_present
    }

    /// PAT byte handling.
    fn pat_byte(&mut self, byte: u8) {
        self.parser.packet_length -= 1;

        if self.parser.pat_transfer_state {
            if self.parser.pat_section_length == 0 {
                return;
            }
            let offset = self.parser.pat_offset;
            if offset >= SECTION_BUFFER {
                return;
            }
            self.parser.pat[offset] = byte;
            self.parser.pat_offset += 1;
            self.parser.pat_section_length -= 1;
            if self.parser.pat_section_length == 0 {
                self.parser.pat_transfer_state = false;
                if self.parser.pat_section_number == self.parser.pat_last_section_number {
                    self.resolve_pat_entries();
                }
            }
            return;
        }

        if self.parser.pat_section_start {
            self.parser.pat_pointer_field = byte;
            if self.parser.pat_pointer_field == 0 {
                self.parser.pat_section_length_parse = 3;
            }
            self.parser.pat_section_start = false;
            return;
        }

        if self.parser.pat_pointer_field > 0 {
            self.parser.pat_pointer_field -= 1;
            if self.parser.pat_pointer_field == 0 {
                self.parser.pat_section_length_parse = 3;
            }
            return;
        }

        if self.parser.pat_section_length_parse > 0 {
            self.parser.pat_section_length_parse -= 1;
            match self.parser.pat_section_length_parse {
                // The table_id byte is consumed without inspection.
                2 => {}
                1 => self.parser.pat_section_length = usize::from(byte & 0x0f) << 8,
                _ => {
                    self.parser.pat_section_length |= usize::from(byte);
                    if self.parser.pat_section_length > MAX_SECTION_LENGTH {
                        self.parser.pat_section_length = 0;
                    } else {
                        self.parser.pat_section_parse = 5;
                    }
                }
            }
            return;
        }

        if self.parser.pat_section_parse > 0 {
            self.parser.pat_section_length = self.parser.pat_section_length.saturating_sub(1);
            self.parser.pat_section_parse -= 1;
            match self.parser.pat_section_parse {
                1 => {
                    self.parser.pat_section_number = byte;
                    if self.parser.pat_section_number == 0 {
                        self.parser.pat_offset = 0;
                    }
                }
                0 => {
                    self.parser.pat_last_section_number = byte;
                    self.parser.pat_transfer_state = true;
                }
                _ => {}
            }
        }
    }

    /// Walk the buffered PAT section, recording the PMT PID of program 1.
    fn resolve_pat_entries(&mut self) {
        let offset = self.parser.pat_offset;
        if offset < 4 {
            return;
        }
        let mut k = 0;
        while k + 4 <= offset - 4 {
            let program_number =
                (u16::from(self.parser.pat[k]) << 8) + u16::from(self.parser.pat[k + 1]);
            let program_pid =
                (u16::from(self.parser.pat[k + 2] & 0x1f) << 8) + u16::from(self.parser.pat[k + 3]);
            if program_number == 1 {
                self.parser.pmt_pid = program_pid;
            }
            k += 4;
        }
    }

    /// PMT byte handling.
    fn pmt_byte(&mut self, byte: u8) {
        self.parser.packet_length -= 1;

        if self.parser.pmt_transfer_state {
            if self.parser.pmt_section_length == 0 {
                return;
            }
            let offset = self.parser.pmt_offset;
            if offset >= SECTION_BUFFER {
                return;
            }
            self.parser.pmt[offset] = byte;
            self.parser.pmt_offset += 1;
            self.parser.pmt_section_length -= 1;
            if self.parser.pmt_section_length == 0 {
                self.parser.pmt_transfer_state = false;
                if self.parser.pmt_section_number == self.parser.pmt_last_section_number {
                    self.resolve_pmt_entries();
                }
            }
            return;
        }

        if self.parser.pmt_section_start {
            self.parser.pmt_pointer_field = byte;
            if self.parser.pmt_pointer_field == 0 {
                self.parser.pmt_section_length_parse = 3;
            }
            self.parser.pmt_section_start = false;
            return;
        }

        if self.parser.pmt_pointer_field > 0 {
            self.parser.pmt_pointer_field -= 1;
            if self.parser.pmt_pointer_field == 0 {
                self.parser.pmt_section_length_parse = 3;
            }
            return;
        }

        if self.parser.pmt_section_length_parse > 0 {
            self.parser.pmt_section_length_parse -= 1;
            match self.parser.pmt_section_length_parse {
                2 => {
                    if byte != 0x2 {
                        self.parser.pmt_section_length_parse = 0;
                    }
                }
                1 => self.parser.pmt_section_length = usize::from(byte & 0x0f) << 8,
                _ => {
                    self.parser.pmt_section_length |= usize::from(byte);
                    if self.parser.pmt_section_length > MAX_SECTION_LENGTH {
                        self.parser.pmt_section_length = 0;
                    } else {
                        self.parser.pmt_section_parse = 9;
                    }
                }
            }
            return;
        }

        if self.parser.pmt_section_parse > 0 {
            self.parser.pmt_section_length = self.parser.pmt_section_length.saturating_sub(1);
            self.parser.pmt_section_parse -= 1;
            match self.parser.pmt_section_parse {
                5 => {
                    self.parser.pmt_section_number = byte;
                    if self.parser.pmt_section_number == 0 {
                        self.parser.pmt_offset = 0;
                    }
                }
                4 => self.parser.pmt_last_section_number = byte,
                1 => self.parser.pmt_program_info_length = usize::from(byte & 0x0f) << 8,
                0 => {
                    self.parser.pmt_program_info_length |= usize::from(byte);
                    if self.parser.pmt_program_info_length == 0 {
                        self.parser.pmt_transfer_state = true;
                    } else {
                        self.parser.pmt_program_descriptor_length_parse = 2;
                    }
                }
                // program_number, version, PCR_PID and the top of
                // program_info_length are consumed without being recorded.
                _ => {}
            }
            return;
        }

        if self.parser.pmt_program_info_length > 0 {
            self.parser.pmt_section_length = self.parser.pmt_section_length.saturating_sub(1);
            self.parser.pmt_program_info_length -= 1;

            if self.parser.pmt_program_descriptor_length_parse > 0 {
                self.parser.pmt_program_descriptor_length_parse -= 1;
                if self.parser.pmt_program_descriptor_length_parse == 0 {
                    self.parser.pmt_program_descriptor_length = usize::from(byte);
                }
            } else {
                self.parser.pmt_program_descriptor_length =
                    self.parser.pmt_program_descriptor_length.saturating_sub(1);
                if self.parser.pmt_program_descriptor_length == 0
                    && self.parser.pmt_program_info_length > 0
                {
                    self.parser.pmt_program_descriptor_length_parse = 2;
                }
            }
            if self.parser.pmt_program_info_length == 0 {
                self.parser.pmt_transfer_state = true;
            }
        }
    }

    /// Walk the buffered PMT section, registering each elementary stream.
    fn resolve_pmt_entries(&mut self) {
        let offset = self.parser.pmt_offset;
        if offset < 5 {
            return;
        }

        let mut k = 0;
        while k + 5 <= offset - 4 {
            let stream_type = self.parser.pmt[k];
            let stream_pid =
                (u16::from(self.parser.pmt[k + 1] & 0x1f) << 8) + u16::from(self.parser.pmt[k + 2]);
            let info_length = (usize::from(self.parser.pmt[k + 3] & 0x0f) << 8)
                + usize::from(self.parser.pmt[k + 4]);

            let ty = StreamType::from_u8(stream_type);
            if ty == StreamType::Unknown {
                // The original indexes `Streams[streamPID]` unconditionally,
                // which throws on an unregistered PID and aborts the rest of the
                // section. Mirror that by stopping the walk.
                break;
            }

            self.streams.entry(stream_pid).or_insert_with(|| {
                let mut stream = Stream::new(stream_pid, ty);
                if ty.is_graphics() {
                    stream.is_initialized = !self.options.full_scan;
                }
                stream
            });
            self.diagnostics.entry(stream_pid).or_default();

            k += 5 + info_length;
        }
    }

    /// Move accumulated windows onto the stream objects.
    ///
    /// Returns true when the probe signalled completion, matching the original's
    /// early-return path.
    fn update_stream_bitrates(&mut self, pts_pid: u16, pts: i64, pts_diff: i64) -> bool {
        let candidates: Vec<u16> = self
            .states
            .iter()
            .filter(|(pid, state)| {
                let eligible = match self.streams.get(pid) {
                    None => true,
                    Some(stream) => !stream.stream_type.is_video() || **pid == pts_pid,
                };
                eligible && state.window_packets != 0
            })
            .map(|(pid, _)| *pid)
            .collect();

        for pid in candidates {
            self.apply_stream_bitrate(pid, pts, pts_diff);
        }

        self.playlists.recompute_vbr_bitrates();
        false
    }

    fn apply_stream_bitrate(&mut self, pid: u16, pts: i64, pts_diff: i64) {
        let Some(state) = self.states.get_mut(&pid) else {
            return;
        };
        let window_bytes = std::mem::take(&mut state.window_bytes);
        let window_packets = std::mem::take(&mut state.window_packets);
        let tag = state.tag.clone();

        // Clip and playlist windows are measured with the same numbers the
        // original hands to `UpdateStreamBitrate`, and they are measured for
        // every PID that has a window — including PIDs with no stream object.
        // The original's clip loop runs before its `Streams.ContainsKey` check,
        // so packets from undeclared PIDs still land in the clip totals.
        self.playlists
            .apply_window(pid, pts, pts_diff, window_bytes, window_packets);

        let Some(stream) = self.streams.get_mut(&pid) else {
            return;
        };

        stream.payload_bytes += window_bytes;
        stream.packet_count += window_packets;

        if stream.stream_type.is_video() {
            let interval = pts_diff as f64 / 90_000.0;
            stream.packet_seconds += interval;
            if stream.packet_seconds > 0.0 {
                stream.active_bit_rate =
                    (stream.payload_bytes as f64 * 8.0 / stream.packet_seconds).round() as i64;
            }
            self.diagnostics
                .entry(pid)
                .or_default()
                .push(StreamDiagnostic {
                    marker: pts as f64 / 90_000.0,
                    interval,
                    bytes: window_bytes,
                    packets: window_packets,
                    tag,
                });
        }
    }

    /// End-of-file flush; the original calls this once per video stream.
    ///
    /// Each call goes through the full [`Self::update_stream_bitrates`] path, so
    /// it drains *every* eligible window, not just the iterating stream's.
    fn flush_trailing_windows(&mut self) {
        let video_pids: Vec<u16> = self
            .streams
            .values()
            .filter(|s| s.stream_type.is_video())
            .map(|s| s.pid)
            .collect();

        let mut pts_last = self.pts_last;
        let mut pts_diff = 0;
        for pid in video_pids {
            if let Some(state) = self.states.get(&pid) {
                if state.pts_last > pts_last {
                    pts_last = state.pts_last;
                    pts_diff = pts_last - state.dts_prev;
                }
            }
            self.update_stream_bitrates(pid, pts_last, pts_diff);
        }
    }
}

/// Whether the sliding PES start-code window matches this stream's type.
fn pes_header_found(parse: u32, is_video: bool, is_audio: bool) -> bool {
    if is_video && (parse == 0x0000_01FD || (0x0000_01E0..=0x0000_01EF).contains(&parse)) {
        return true;
    }
    if is_audio
        && (parse == 0x0000_01BD
            || (0x0000_01C0..=0x0000_01DF).contains(&parse)
            || matches!(parse, 0x0000_01FA | 0x0000_01FD))
    {
        return true;
    }
    if !is_video
        && !is_audio
        && (matches!(parse, 0x0000_01FA | 0x0000_01FD | 0x0000_01BD)
            || (0x0000_01E0..=0x0000_01EF).contains(&parse))
    {
        return true;
    }
    false
}

/// Demux a transport stream file from disk.
pub fn demux_path(
    path: impl AsRef<Path>,
    options: DemuxOptions,
) -> Result<DemuxResult, DemuxError> {
    let mut file = std::fs::File::open(path)?;
    demux_reader(&mut file, options)
}

/// Demux a transport stream from any reader.
pub fn demux_reader<R: Read>(
    reader: &mut R,
    options: DemuxOptions,
) -> Result<DemuxResult, DemuxError> {
    let mut demuxer = Demuxer::new(NoProbe, options);
    demuxer.run(reader)?;
    Ok(demuxer.finish())
}

/// Demux a transport stream while accounting against the playlists that use it.
///
/// `playlists.file_name` is matched against each clip's name, so it must be the
/// stream file name (e.g. `"00001.M2TS"`), not a path.
pub fn demux_with_playlists<R: Read>(
    reader: &mut R,
    playlists: PlaylistSet,
    options: DemuxOptions,
) -> Result<DemuxResult, DemuxError> {
    demux_with_probe(reader, playlists, NoProbe, options)
}

/// Demux with an explicit codec probe and playlist set.
///
/// This is the entry point the disc scanner uses: [`crate::codec::StdProbe`]
/// recovers the codec-level attributes that the CLPI cannot express.
pub fn demux_with_probe<R: Read, P: CodecProbe>(
    reader: &mut R,
    playlists: PlaylistSet,
    probe: P,
    options: DemuxOptions,
) -> Result<DemuxResult, DemuxError> {
    let mut demuxer = Demuxer::with_playlists(playlists, probe, options);
    demuxer.run(reader)?;
    Ok(demuxer.finish())
}
