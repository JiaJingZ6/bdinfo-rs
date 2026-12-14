//! Core library for reading Blu-ray (BDMV) structure and stream metadata.
//!
//! This is a Rust port of [BDInfo](https://github.com/UniqProject/BDInfo), split
//! into stages so each one can be validated against the C# original before the
//! next is started:
//!
//! | Stage | Module | C# counterpart |
//! |-------|--------|----------------|
//! | ① data model | [`stream`] | `TSStream.cs` |
//! | ① clip model | [`clip`] | `TSStreamClip.cs` |
//! | ② bit reader | [`bits`] | `TSStreamBuffer.cs` |
//! | ② clip info | [`clpi`] | `TSStreamClipFile.cs` |
//! | ③ demux | [`demux`] | `TSStreamFile.cs` |
//! | ④ playlists | [`mpls`] | `TSPlaylistFile.cs` |
//! | ④ settings | [`settings`] | `BDInfoLibSettings.cs` |
//! | ⑤ byte/bit cursor | [`buffer`] | `TSStreamBuffer.cs` |
//! | ⑤ codecs | [`codec`] | `TSCodec*.cs` |
//! | ⑥ disc scan | [`disc`] | `BDROM.cs` |
//! | ⑥ report | [`report`] | `FormReport.cs` |
//! | ISO images | [`udf`] / [`volume`] | `DiscUtils.Udf` (external library) |
//!
//! # Scope
//!
//! Every stage is implemented: the stream type model with its exact display
//! strings, the `.clpi` parser, the transport stream demuxer with per-PID
//! payload and packet accounting, the `.mpls` playlist parser with play items,
//! angles, chapters and clip windows, all thirteen codec parsers, the two-pass
//! disc scan, and the forum-paste report.
//!
//! Not implemented, deliberately:
//!
//! * **3D angle clip tables.** `Playlist::angle_streams` carries the per-angle
//!   *streams*, not the per-angle clip groups the original's `AngleClips`
//!   dictionary holds, so the angle rows in the report are derived from
//!   `StreamClip::angle_index`. Same numbers, different plumbing.
//!
//! # Fidelity
//!
//! Measured against the C# build on a 95 GB UHD disc (18 playlists, 1,485 lines
//! of report, 501 s per scan) and on a 23 GB Blu-ray `.iso`: the Rust report is
//! **byte-for-byte identical** once the capture tool's UTF-8 BOM is set aside.
//!
//! Two differences from the original are deliberate:
//!
//! * PTS values keep the full 33 bits. The original truncates bit 32 with
//!   `(uint)(x & 0xE) << 29`, which only matters past 13.3 hours.
//! * HEVC state lives per PID on the probe instead of in static fields, so
//!   several discs can be scanned concurrently.
//!
//! # Driving the pipeline
//!
//! ```no_run
//! use bdinfo_core::{Disc, ReportOptions};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Opens the structure: `CLIPINF/*.clpi` and `PLAYLIST/*.mpls`.
//! let mut disc = Disc::open("D:/Discs/Some Movie")?;
//!
//! // Both passes: quick demux for codec attributes, then the full scan that
//! // fills in the clip windows and playlist totals.
//! disc.scan();
//!
//! print!("{}", bdinfo_core::report::generate(&disc, ReportOptions::default()));
//! # Ok(())
//! # }
//! ```
//!
//! For a lower-level look, [`demux::demux_with_probe`] takes a
//! [`codec::StdProbe`] and returns the per-PID diagnostics the chapter table is
//! built from.
//!
//! # GUI
//!
//! `crates/bdinfo-gui` serves a local browser window over the same crate: it
//! calls [`Disc::scan_with_progress`] so the page can show per-file progress and
//! cancel a scan. The library itself stays UI-free.
//!
//! # GUI
//!
//! `crates/bdinfo-gui` serves a local browser window over the same crate: it
//! calls [`Disc::scan_with_progress`] so the page can show per-file progress and
//! cancel a scan. The library itself stays UI-free.
//!
//! # License
//!
//! Ported from BDInfo, which is licensed under the GNU Lesser General Public
//! License 2.1. This crate is a derivative work and carries the same licence.

#![forbid(unsafe_code)]

pub mod bits;
pub mod buffer;
pub mod clip;
pub mod clpi;
pub mod codec;
pub mod demux;
pub mod disc;
pub mod lang;
pub mod mpls;
pub mod report;
pub mod settings;
pub mod stream;
pub mod udf;
pub mod volume;

pub use bits::{BitError, BitReader};
pub use buffer::StreamBuffer;
pub use clip::StreamClip;
pub use clpi::{ClipInfo, ClpiError};
pub use codec::{AudioCtx, GraphicsCtx, StdProbe, VideoCtx};
pub use demux::{
    demux_path, demux_reader, demux_with_playlists, demux_with_probe, CodecProbe, DemuxError,
    DemuxOptions, DemuxResult, Demuxer, NoProbe, PlaylistSet, StreamDiagnostic,
};
pub use disc::{Disc, DiscError, ScanPass, ScanProgress};
pub use mpls::{MplsError, Playlist};
pub use report::{ReportOptions, BDINFO_VERSION};
pub use settings::Settings;
pub use stream::{
    AspectRatio, AudioCore, AudioInfo, AudioMode, ChannelLayout, Descriptor, FrameRate,
    GraphicsInfo, HevcExtended, SampleRate, Stream, StreamKind, StreamType, TextInfo, VideoFormat,
    VideoInfo,
};
