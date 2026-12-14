//! Port of `BDInfo/BDROM/TSPlaylistFile.cs` — `.mpls` playlist parsing.
//!
//! # What a playlist contains
//!
//! The `MoviePlaylist` block holds a list of `<PlayItem>` entries. Each item is a
//! time window into one `.m2ts`: a clip name, in/out PTS, an optional set of
//! additional angles, and a list of the elementary streams declared for that
//! window. The `PlayListMark` block holds chapter marks that point back at those
//! items by index.
//!
//! # Order of operations
//!
//! This mirrors how `BDROM.Scan()` and the report path use the type:
//!
//! 1. [`Playlist::parse`] — clips, chapters, per-item stream declarations.
//! 2. [`Playlist::initialize`] — merge one reference clip's streams into the
//!    playlist, build the angle streams and the sorted stream list.
//! 3. [`Playlist::clear_bitrates`] — drop measurements before a full scan.
//! 4. Demux the stream files, which fills in clip and playlist bitrates.
//!
//! Step 3 matters: the disc-open pass demuxes quickly with `isFullScan = false`
//! and `Initialize()` then discards those numbers, so the figures that reach the
//! report come from the later per-playlist full scan.
//!
//! # Fidelity notes
//!
//! * Item and stream blocks are walked with the same fixed offsets and the same
//!   `itemLength - (pos - itemStart) + 2` skip rule as the original, so a
//!   playlist parses to identical values.
//! * `relative_length` divides by the running playlist total *before* the clip is
//!   appended, so the first clip divides by zero. That yields a positive
//!   infinity which the original compares against `0.01`; kept verbatim.
//! * Two pieces of `LoadStreamClips` are deliberately not ported yet: the
//!   `AngleClips` lookup table (only consumed by 3D angle reporting) and the
//!   hard-coded PID 4114 extraction for interleaved `.ssif` files, which belongs
//!   with the 3D work.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;

use crate::clip::StreamClip;
use crate::clpi::ClipInfo;
use crate::demux::DemuxResult;
use crate::settings::Settings;
use crate::stream::{
    AspectRatio, AudioInfo, ChannelLayout, FrameRate, GraphicsInfo, SampleRate, Stream, StreamKind,
    StreamType, TextInfo, VideoFormat, VideoInfo,
};

/// Playlist types BDInfo accepts.
const KNOWN_FILE_TYPES: [&str; 3] = ["MPLS0100", "MPLS0200", "MPLS0300"];

/// Offset of the miscellaneous flags byte that carries `MVC_Base_view_R_flag`.
const MISC_FLAGS_OFFSET: usize = 0x38;

/// PTS ticks per second used by every playlist timing field.
const TICKS_PER_SECOND: f64 = 45_000.0;

/// Errors produced while parsing a playlist.
#[derive(Debug)]
pub enum MplsError {
    /// The file is shorter than the fixed header.
    TooShort {
        /// Actual file length.
        actual: usize,
    },
    /// The 8-byte magic is not a playlist file type.
    UnknownFileType(String),
    /// An offset or length points outside the file.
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
    /// A declared block length is not usable.
    Malformed {
        /// What was being read.
        context: &'static str,
    },
    /// Reading the file from disk failed.
    Io(std::io::Error),
}

impl fmt::Display for MplsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { actual } => write!(
                f,
                "playlist is {actual} bytes, shorter than the 0x{MISC_FLAGS_OFFSET:X} header"
            ),
            Self::UnknownFileType(kind) => write!(f, "unknown playlist file type {kind:?}"),
            Self::OutOfBounds {
                context,
                offset,
                needed,
                len,
            } => write!(
                f,
                "playlist {context} at offset {offset} needs {needed} bytes, buffer holds {len}"
            ),
            Self::Malformed { context } => write!(f, "playlist {context} is malformed"),
            Self::Io(e) => write!(f, "reading playlist failed: {e}"),
        }
    }
}

impl std::error::Error for MplsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for MplsError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// A parsed `.mpls` playlist.
///
/// Several independent flags mirror one-to-one with fields of the original type;
/// grouping them into a state enum would obscure that correspondence.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default)]
pub struct Playlist {
    /// File name, e.g. `"00001.MPLS"`.
    pub name: String,
    /// One of `MPLS0100`, `MPLS0200`, `MPLS0300`.
    pub file_type: String,
    /// `MVC_Base_view_R_flag`, telling which eye the AVC stream carries.
    pub mvc_base_view_r: bool,
    /// True when the playlist was assembled from explicit clips, not a file.
    pub is_custom: bool,
    /// True once [`Playlist::initialize`] has run.
    pub is_initialized: bool,
    /// At least one stream is present in the clip info but hidden by the playlist.
    pub has_hidden_tracks: bool,
    /// The playlist revisits the same clip at the same time offset.
    pub has_loops: bool,

    /// Highest additional-angle index, 0 when the playlist is single-angle.
    pub angle_count: usize,

    /// Chapter marks, in playlist-relative seconds.
    pub chapters: Vec<f64>,
    /// Play items in playlist order, base angles followed by their alternates.
    pub clips: Vec<StreamClip>,

    /// Merged stream list used by the demuxer and the report.
    pub streams: BTreeMap<u16, Stream>,
    /// Streams declared by the play items themselves, before merging.
    pub playlist_streams: BTreeMap<u16, Stream>,
    /// Per-angle stream clones, one map per additional angle.
    pub angle_streams: Vec<BTreeMap<u16, Stream>>,
    /// Report order: video (with an entry per angle), then audio, graphics, text.
    pub sorted_streams: Vec<Stream>,
}

impl Playlist {
    /// Parse a playlist from a byte slice.
    pub fn parse(data: &[u8]) -> Result<Self, MplsError> {
        if data.len() < MISC_FLAGS_OFFSET + 1 {
            return Err(MplsError::TooShort { actual: data.len() });
        }

        let file_type = ascii(&data[0..8]);
        if !KNOWN_FILE_TYPES.contains(&file_type.as_str()) {
            return Err(MplsError::UnknownFileType(file_type));
        }

        let mut playlist = Self {
            file_type,
            mvc_base_view_r: (data[MISC_FLAGS_OFFSET] & 0x10) != 0,
            ..Self::default()
        };

        let playlist_offset = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;

        playlist.parse_playlist_block(data, playlist_offset)?;

        Ok(playlist)
    }

    /// Parse a playlist from bytes, using `name` as its report name.
    pub fn parse_bytes(data: &[u8], name: impl Into<String>) -> Result<Self, MplsError> {
        let mut playlist = Self::parse(data)?;
        playlist.name = name.into();
        Ok(playlist)
    }

    /// Read and parse a playlist file from disk.
    pub fn parse_path(path: impl AsRef<Path>) -> Result<Self, MplsError> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_uppercase())
            .unwrap_or_default();
        Self::parse_bytes(&data, name)
    }

    /// Walk the `MoviePlaylist` block and every `<PlayItem>` inside it.
    fn parse_playlist_block(&mut self, data: &[u8], offset: usize) -> Result<(), MplsError> {
        let mut cur = Cursor::at(data, offset);

        let _playlist_length = cur.u32("playlist length")?;
        let _reserved = cur.u16("playlist reserved")?;
        let item_count = cur.u16("play item count")?;
        let _subitem_count = cur.u16("sub play item count")?;

        let mut chapter_clips: Vec<usize> = Vec::with_capacity(item_count as usize);
        // Running total of base-view clip lengths, the original's `TotalLength`
        // property evaluated before each clip is appended.
        let mut total_length = 0.0f64;

        for _ in 0..item_count {
            let item_start = cur.pos;

            let item_length = cur.u16("play item length")?;
            let item_name = ascii(cur.bytes(5, "play item clip name")?);
            let _item_type = ascii(cur.bytes(4, "play item clip codec")?);

            let stream_file_name = format!("{item_name}.M2TS");

            // `pos += 1; multiangle = (data[pos] >> 4) & 0x01; pos += 2`
            cur.skip(1, "play item flags")?;
            let flags = cur.u8("play item multi-angle flag")?;
            let multi_angle = (flags >> 4) & 0x01;
            cur.skip(1, "play item condition")?;

            let time_in = read_pts(cur.u32("play item IN time")?);
            let time_out = read_pts(cur.u32("play item OUT time")?);

            let base_index = self.clips.len();
            let length = time_out - time_in;
            // Evaluated before the clip is appended, so the first clip divides
            // by zero exactly like the original.
            let base_relative_length = length / total_length;

            self.clips.push(StreamClip {
                name: stream_file_name,
                angle_index: 0,
                time_in,
                time_out,
                relative_time_in: total_length,
                relative_time_out: total_length + length,
                length,
                relative_length: base_relative_length,
                chapters: Vec::new(),
                ..StreamClip::default()
            });
            chapter_clips.push(base_index);
            total_length += length;

            // Two bytes of connection conditions plus ten reserved.
            cur.skip(12, "play item reserved")?;

            if multi_angle > 0 {
                let angles = u32::from(cur.u8("angle count")?);
                cur.skip(1, "angle reserved")?;

                for angle in 0..angles.saturating_sub(1) {
                    let angle_name = ascii(cur.bytes(5, "angle clip name")?);
                    let _angle_type = ascii(cur.bytes(4, "angle clip codec")?);
                    cur.skip(1, "angle reserved")?;

                    self.clips.push(StreamClip {
                        name: format!("{angle_name}.M2TS"),
                        angle_index: angle as usize + 1,
                        time_in,
                        time_out,
                        relative_time_in: total_length - length,
                        relative_time_out: total_length,
                        length,
                        relative_length: 0.0,
                        chapters: Vec::new(),
                        ..StreamClip::default()
                    });
                }

                if angles > 0 && angles - 1 > self.angle_count as u32 {
                    self.angle_count = (angles - 1) as usize;
                }
            }

            self.parse_item_streams(&mut cur, base_relative_length)?;

            // Skip whatever the item declares that was not read above.
            let consumed = (cur.pos - item_start) as i64;
            let skip = i64::from(item_length) - consumed + 2;
            if skip < 0 {
                return Err(MplsError::Malformed {
                    context: "play item length",
                });
            }
            cur.skip(skip as usize, "play item payload")?;
        }

        self.parse_chapter_marks(data, chapter_clips, total_length)
    }

    /// Read the seven stream-count groups that follow an item's angle list.
    fn parse_item_streams(
        &mut self,
        cur: &mut Cursor<'_>,
        base_relative_length: f64,
    ) -> Result<(), MplsError> {
        let _stream_info_length = cur.u16("stream info length")?;
        cur.skip(2, "stream info reserved")?;

        let count_video = cur.u8("stream count video")?;
        let count_audio = cur.u8("stream count audio")?;
        let pg_count = cur.u8("stream count pg")?;
        let interactive_count = cur.u8("stream count ig")?;
        let count_secondary_audio = cur.u8("stream count secondary audio")?;
        let count_secondary_video = cur.u8("stream count secondary video")?;
        let _count_pip = cur.u8("stream count pip")?;
        cur.skip(5, "stream counts reserved")?;

        for _ in 0..count_video {
            self.take_item_stream(cur, base_relative_length)?;
        }
        for _ in 0..count_audio {
            self.take_item_stream(cur, base_relative_length)?;
        }
        for _ in 0..pg_count {
            self.take_item_stream(cur, base_relative_length)?;
        }
        for _ in 0..interactive_count {
            self.take_item_stream(cur, base_relative_length)?;
        }
        for _ in 0..count_secondary_audio {
            self.take_item_stream(cur, base_relative_length)?;
            cur.skip(2, "secondary audio reserved")?;
        }
        for _ in 0..count_secondary_video {
            self.take_item_stream(cur, base_relative_length)?;
            cur.skip(6, "secondary video reserved")?;
        }

        Ok(())
    }

    /// Parse one stream descriptor and record it when the item contributes to
    /// the playlist.
    fn take_item_stream(
        &mut self,
        cur: &mut Cursor<'_>,
        base_relative_length: f64,
    ) -> Result<(), MplsError> {
        let Some(stream) = create_playlist_stream(cur)? else {
            return Ok(());
        };

        // The original only lets a later item override an existing entry when it
        // actually covers playlist time.
        if !self.playlist_streams.contains_key(&stream.pid) || base_relative_length > 0.01 {
            self.playlist_streams.insert(stream.pid, stream);
        }
        Ok(())
    }

    /// Resolve marks once the item table is known.
    #[allow(clippy::needless_pass_by_value)]
    fn parse_chapter_marks(
        &mut self,
        data: &[u8],
        chapter_clips: Vec<usize>,
        total_length: f64,
    ) -> Result<(), MplsError> {
        let chapters_offset = u32::from_be_bytes([data[12], data[13], data[14], data[15]]) as usize;
        let mut cur = Cursor::at(data, chapters_offset + 4);
        let count = cur.u16("chapter count")?;

        for _ in 0..count {
            let mark = cur.bytes(14, "chapter mark")?;
            let chapter_type = mark[1];

            if chapter_type == 1 {
                let index = (usize::from(mark[2]) << 8) + usize::from(mark[3]);
                let raw = u32::from_be_bytes([mark[4], mark[5], mark[6], mark[7]]);
                let chapter_seconds = f64::from(raw) / TICKS_PER_SECOND;

                if let Some(&clip_index) = chapter_clips.get(index) {
                    let clip = &mut self.clips[clip_index];
                    let relative = chapter_seconds - clip.time_in + clip.relative_time_in;

                    // The original drops a chapter that lands within a second of
                    // the end, which is usually a trailing auto-mark.
                    if total_length - relative > 1.0 {
                        clip.chapters.push(chapter_seconds);
                        self.chapters.push(relative);
                    }
                }
            }
        }

        Ok(())
    }

    /// Playlist length in seconds, counting base-view clips only.
    #[must_use]
    pub fn total_length(&self) -> f64 {
        self.clips
            .iter()
            .filter(|c| c.angle_index == 0)
            .map(|c| c.length)
            .sum()
    }

    /// Length in seconds counting every angle.
    #[must_use]
    pub fn total_angle_length(&self) -> f64 {
        self.clips.iter().map(|c| c.length).sum()
    }

    /// Bytes attributed to base-view clips so far.
    #[must_use]
    pub fn total_size(&self) -> u64 {
        self.clips
            .iter()
            .filter(|c| c.angle_index == 0)
            .map(StreamClip::packet_size)
            .sum()
    }

    /// Bytes attributed to every angle.
    #[must_use]
    pub fn total_angle_size(&self) -> u64 {
        self.clips.iter().map(StreamClip::packet_size).sum()
    }

    /// Size of every referenced stream file.
    #[must_use]
    pub fn file_size(&self) -> u64 {
        self.clips.iter().map(|c| c.file_size).sum()
    }

    /// Size of every referenced interleaved `.ssif` file.
    #[must_use]
    pub fn interleaved_file_size(&self) -> u64 {
        self.clips.iter().map(|c| c.interleaved_file_size).sum()
    }

    /// Overall base-view bitrate in bits per second.
    #[must_use]
    pub fn total_bit_rate(&self) -> u64 {
        let length = self.total_length();
        if length > 0.0 {
            (self.total_size() as f64 * 8.0 / length).round() as u64
        } else {
            0
        }
    }

    /// Overall bitrate across all angles, in bits per second.
    #[must_use]
    pub fn total_angle_bit_rate(&self) -> u64 {
        let length = self.total_angle_length();
        if length > 0.0 {
            (self.total_angle_size() as f64 * 8.0 / length).round() as u64
        } else {
            0
        }
    }

    /// Whether the report should consider this playlist, mirroring `IsValid`.
    #[must_use]
    pub fn is_valid(&self, settings: &Settings) -> bool {
        if !self.is_initialized {
            return false;
        }
        if settings.filter_short_playlists
            && self.total_length() < settings.filter_short_playlists_value
        {
            return false;
        }
        !self.has_loops || !settings.filter_looping_playlists
    }

    /// Merge one reference clip's streams into the playlist.
    ///
    /// `clip_infos` supplies the `.clpi` contents, `demuxed` the stream
    /// attributes recovered by a demux pass. Either may be missing an entry; a
    /// playlist whose clips are all unknown simply stays empty.
    pub fn initialize(
        &mut self,
        clip_infos: &BTreeMap<String, ClipInfo>,
        demuxed: &BTreeMap<String, DemuxResult>,
        settings: &Settings,
    ) {
        self.detect_loops();
        self.load_stream_clips(clip_infos, demuxed, settings);
        self.clear_bitrates();
        self.is_initialized = true;
    }

    /// Flag playlists that revisit the same clip at the same offset.
    fn detect_loops(&mut self) {
        let mut seen: HashMap<&str, Vec<f64>> = HashMap::new();
        self.has_loops = false;

        for clip in self.clips.iter().filter(|c| c.angle_index == 0) {
            match seen.get_mut(clip.name.as_str()) {
                Some(times) => {
                    if times.contains(&clip.time_in) {
                        self.has_loops = true;
                        return;
                    }
                    times.push(clip.time_in);
                }
                None => {
                    seen.insert(clip.name.as_str(), vec![clip.time_in]);
                }
            }
        }
    }

    /// Rebuild the merged stream list, angle streams and report order.
    fn load_stream_clips(
        &mut self,
        clip_infos: &BTreeMap<String, ClipInfo>,
        demuxed: &BTreeMap<String, DemuxResult>,
        settings: &Settings,
    ) {
        self.streams.clear();
        self.angle_streams.clear();
        self.sorted_streams.clear();
        self.has_hidden_tracks = false;

        let Some(reference) = self.pick_reference_clip(clip_infos, demuxed) else {
            return;
        };
        let reference = &self.clips[reference];
        let clip_name = clip_info_name(&reference.name);

        if let Some(info) = clip_infos.get(&clip_name) {
            for clip_stream in info.streams.values() {
                if self.streams.contains_key(&clip_stream.pid) {
                    continue;
                }

                let mut stream = clip_stream.clone();
                if !self.is_custom && !self.playlist_streams.contains_key(&stream.pid) {
                    stream.is_hidden = true;
                    self.has_hidden_tracks = true;
                }
                self.streams.insert(stream.pid, stream);
            }
        }

        // Fold the measured attributes of the reference clip's own stream file
        // into the merged entries: bitrate, VBR flag, and the codec-level fields
        // the bitstream parser recovered.
        if let Some(result) = demuxed.get(&reference.name) {
            for clip_stream in result.streams.values() {
                let Some(stream) = self.streams.get_mut(&clip_stream.pid) else {
                    continue;
                };
                if stream.stream_type != clip_stream.stream_type {
                    continue;
                }
                merge_stream_attributes(stream, clip_stream);
            }
        }

        for _ in 0..self.angle_count {
            self.angle_streams.push(BTreeMap::new());
        }

        self.build_sorted_streams(settings);
    }

    /// Choose the clip whose streams best represent the playlist.
    ///
    /// Mirrors the original's running comparison: prefer a clip that has a
    /// stream file at all, then the one whose clip info declares the most
    /// streams, then the longest clip.
    fn pick_reference_clip(
        &self,
        clip_infos: &BTreeMap<String, ClipInfo>,
        demuxed: &BTreeMap<String, DemuxResult>,
    ) -> Option<usize> {
        let mut reference: Option<usize> = if self.clips.is_empty() { None } else { Some(0) };

        for (index, clip) in self.clips.iter().enumerate() {
            let has_demuxed = demuxed.contains_key(&clip.name);
            if reference.is_some_and(|r| !demuxed.contains_key(&self.clips[r].name)) && has_demuxed
            {
                reference = Some(index);
            }

            let current = reference.map_or(0, |r| stream_count_of(&self.clips[r], clip_infos));
            let more_streams =
                stream_count_of(clip, clip_infos) > current && clip.relative_length > 0.01;
            let longer =
                reference.is_some_and(|r| clip.length > self.clips[r].length) && has_demuxed;

            if more_streams || longer {
                reference = Some(index);
            }
        }

        reference
    }

    /// Assemble the report order: video (one entry per angle), audio, graphics,
    /// then text.
    fn build_sorted_streams(&mut self, settings: &Settings) {
        self.angle_streams = vec![BTreeMap::new(); self.angle_count];

        let mut video: Vec<Stream> = self
            .streams
            .values()
            .filter(|s| s.stream_type.is_video())
            .cloned()
            .collect();
        if !settings.keep_stream_order {
            video.sort_by(compare_video_streams);
        }

        for stream in video {
            self.sorted_streams.push(stream.clone());
            for angle_index in 0..self.angle_count {
                let mut angle_stream = stream.clone();
                angle_stream.angle_index = angle_index + 1;
                self.angle_streams[angle_index].insert(angle_stream.pid, angle_stream.clone());
                self.sorted_streams.push(angle_stream);
            }
        }

        let mut audio: Vec<Stream> = self
            .streams
            .values()
            .filter(|s| s.stream_type.is_audio())
            .cloned()
            .collect();
        if !settings.keep_stream_order {
            audio.sort_by(compare_audio_streams);
        }
        self.sorted_streams.extend(audio);

        let mut graphics: Vec<Stream> = self
            .streams
            .values()
            .filter(|s| s.stream_type.is_graphics())
            .cloned()
            .collect();
        if !settings.keep_stream_order {
            graphics.sort_by(compare_graphics_streams);
        }
        self.sorted_streams.extend(graphics);

        let mut text: Vec<Stream> = self
            .streams
            .values()
            .filter(|s| s.stream_type.is_text())
            .cloned()
            .collect();
        if !settings.keep_stream_order {
            text.sort_by(compare_text_streams);
        }
        self.sorted_streams.extend(text);
    }

    /// Drop accumulated measurements, keeping the structure intact.
    ///
    /// The original also clears `StreamDiagnostics` on each stream file, which
    /// the demuxer here owns; callers re-demuxing should discard that result.
    pub fn clear_bitrates(&mut self) {
        for clip in &mut self.clips {
            clip.clear_bitrates();
        }
        for stream in self.streams.values_mut() {
            stream.payload_bytes = 0;
            stream.packet_count = 0;
            stream.packet_seconds = 0.0;
        }
        for stream in &mut self.sorted_streams {
            stream.payload_bytes = 0;
            stream.packet_count = 0;
            stream.packet_seconds = 0.0;
        }
    }

    /// Recompute the bitrate of every VBR playlist stream from the per-clip
    /// seconds the demuxer accumulated.
    ///
    /// This is the tail of the original's `UpdateStreamBitrates`; it runs after
    /// each flush, and only when at least one base-view clip has a window.
    pub fn recompute_vbr_bitrates(&mut self) {
        let packet_seconds: f64 = self
            .clips
            .iter()
            .filter(|c| c.angle_index == 0)
            .map(|c| c.packet_seconds)
            .sum();

        if packet_seconds <= 0.0 {
            return;
        }

        for stream in &mut self.sorted_streams {
            if stream.is_vbr {
                stream.bit_rate =
                    (stream.payload_bytes as f64 * 8.0 / packet_seconds).round() as i64;
            }
        }
        // The map and the sorted list hold the same stream twice; the original
        // shares one object, so both are recomputed from the same denominator.
        for stream in self.streams.values_mut() {
            if stream.is_vbr {
                stream.bit_rate =
                    (stream.payload_bytes as f64 * 8.0 / packet_seconds).round() as i64;
            }
        }
    }
}

/// Fold a measured stream's fields into the merged playlist stream.
///
/// One-for-one with the reference-clip merge in `LoadStreamClips`.
fn merge_stream_attributes(stream: &mut Stream, measured: &Stream) {
    if measured.bit_rate > stream.bit_rate {
        stream.bit_rate = measured.bit_rate;
    }
    stream.is_vbr = measured.is_vbr;

    match (&mut stream.kind, &measured.kind) {
        (StreamKind::Video(target), StreamKind::Video(source)) => {
            target.encoding_profile.clone_from(&source.encoding_profile);
            target.extended.clone_from(&source.extended);
        }
        (StreamKind::Audio(target), StreamKind::Audio(source)) => {
            if source.channel_count > target.channel_count {
                target.channel_count = source.channel_count;
            }
            if source.lfe > target.lfe {
                target.lfe = source.lfe;
            }
            if source.sample_rate > target.sample_rate {
                target.sample_rate = source.sample_rate;
            }
            if source.bit_depth > target.bit_depth {
                target.bit_depth = source.bit_depth;
            }
            if source.dial_norm < target.dial_norm {
                target.dial_norm = source.dial_norm;
            }
            if source.audio_mode != crate::stream::AudioMode::Unknown {
                target.audio_mode = source.audio_mode;
            }
            if source.has_extensions != target.has_extensions {
                target.has_extensions = source.has_extensions;
            }
            if source.extended_name != target.extended_name {
                target.extended_name.clone_from(&source.extended_name);
            }
            if source.core_stream.is_some() {
                target.core_stream.clone_from(&source.core_stream);
            }
        }
        (StreamKind::Graphics(target), StreamKind::Graphics(source)) => {
            target.captions = source.captions;
            target.forced_captions = source.forced_captions;
            target.width = source.width;
            target.height = source.height;
        }
        _ => {}
    }
}

/// Number of streams a clip's `.clpi` declares, 0 when unavailable.
fn stream_count_of(clip: &StreamClip, clip_infos: &BTreeMap<String, ClipInfo>) -> usize {
    clip_infos
        .get(&clip_info_name(&clip.name))
        .map_or(0, |info| info.streams.len())
}

/// Turn `"00001.M2TS"` into `"00001.CLPI"`.
#[must_use]
pub fn clip_info_name(stream_name: &str) -> String {
    match stream_name.rsplit_once('.') {
        Some((stem, _)) => format!("{stem}.CLPI"),
        None => stream_name.to_string(),
    }
}

/// Port of `CreatePlaylistStream`: read one stream descriptor.
fn create_playlist_stream(cur: &mut Cursor<'_>) -> Result<Option<Stream>, MplsError> {
    let header_length = cur.u8("stream header length")?;
    let header_pos = cur.pos;
    let header_type = cur.u8("stream header type")?;

    let mut pid: u16 = 0;
    match header_type {
        1 => pid = cur.u16("stream pid")?,
        2 => {
            cur.skip(2, "stream sub path/clip")?;
            pid = cur.u16("stream pid")?;
        }
        3 => {
            cur.skip(1, "stream sub path")?;
            pid = cur.u16("stream pid")?;
        }
        4 => {
            cur.skip(2, "stream sub path/clip")?;
            pid = cur.u16("stream pid")?;
        }
        _ => {}
    }

    cur.seek(header_pos + usize::from(header_length), "stream header")?;

    let stream_length = cur.u8("stream length")?;
    let stream_pos = cur.pos;
    let stream_type = StreamType::from_u8(cur.u8("stream type")?);

    let mut stream = match stream_type {
        // Preserved C# behaviour: an empty `// TODO` arm, so no stream object.
        StreamType::MvcVideo => None,

        StreamType::HevcVideo
        | StreamType::AvcVideo
        | StreamType::Mpeg1Video
        | StreamType::Mpeg2Video
        | StreamType::Vc1Video => {
            let format_and_rate = cur.u8("video format/frame rate")?;
            let aspect = cur.u8("video aspect ratio")?;

            let mut info = VideoInfo::default();
            info.set_video_format(VideoFormat::from_u8(format_and_rate >> 4));
            info.set_frame_rate(FrameRate::from_u8(format_and_rate & 0x0f));
            info.aspect_ratio = AspectRatio::from_u8(aspect >> 4);

            Some(Stream {
                pid,
                stream_type,
                kind: StreamKind::Video(info),
                ..Stream::new(pid, stream_type)
            })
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
            let audio_format = cur.u8("audio format")?;
            let language = ascii(cur.bytes(3, "audio language")?);

            let info = AudioInfo {
                channel_layout: ChannelLayout::from_u8(audio_format >> 4),
                sample_rate: SampleRate::from_u8(audio_format & 0x0f).to_hz(),
                ..AudioInfo::default()
            };

            Some(Stream {
                pid,
                stream_type,
                language_code: language,
                kind: StreamKind::Audio(info),
                ..Stream::new(pid, stream_type)
            })
        }

        StreamType::InteractiveGraphics | StreamType::PresentationGraphics => {
            let language = ascii(cur.bytes(3, "graphics language")?);
            Some(Stream {
                pid,
                stream_type,
                language_code: language,
                kind: StreamKind::Graphics(GraphicsInfo::default()),
                ..Stream::new(pid, stream_type)
            })
        }

        StreamType::Subtitle => {
            let _code = cur.u8("subtitle code")?;
            let language = ascii(cur.bytes(3, "subtitle language")?);
            Some(Stream {
                pid,
                stream_type,
                language_code: language,
                kind: StreamKind::Text(TextInfo),
                ..Stream::new(pid, stream_type)
            })
        }

        StreamType::Unknown => None,
    };

    cur.seek(stream_pos + usize::from(stream_length), "stream payload")?;

    if let Some(stream) = &mut stream {
        stream.pid = pid;
        stream.stream_type = stream_type;
    }
    Ok(stream)
}

/// Decode a 32-bit playlist timestamp.
///
/// The original reads it as a signed 32-bit value and masks the sign bit off,
/// because values above 2^31 appear negative after its `int` arithmetic.
fn read_pts(raw: u32) -> f64 {
    let signed = raw as i32;
    let value = if signed < 0 {
        signed & 0x7fff_ffff
    } else {
        signed
    };
    f64::from(value) / TICKS_PER_SECOND
}

/// Total order for video streams: taller first, then lower PID.
#[must_use]
pub fn compare_video_streams(x: &Stream, y: &Stream) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let height = |s: &Stream| s.video().map_or(0, |v| v.height);
    match height(y).cmp(&height(x)) {
        Ordering::Equal => x.pid.cmp(&y.pid),
        other => other,
    }
}

/// Total order for audio streams: more channels first, then codec preference,
/// then English, then language name, then PID.
#[must_use]
pub fn compare_audio_streams(x: &Stream, y: &Stream) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let channels = |s: &Stream| s.audio().map_or(0, |a| a.channel_count);
    match channels(y).cmp(&channels(x)) {
        Ordering::Equal => {}
        other => return other,
    }

    match stream_type_sort_index(y.stream_type).cmp(&stream_type_sort_index(x.stream_type)) {
        Ordering::Equal => {}
        other => return other,
    }

    compare_language_then_pid(x, y)
}

/// Total order for graphics streams.
#[must_use]
pub fn compare_graphics_streams(x: &Stream, y: &Stream) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    match stream_type_sort_index(y.stream_type).cmp(&stream_type_sort_index(x.stream_type)) {
        Ordering::Equal => {}
        other => return other,
    }
    compare_language_then_pid(x, y)
}

/// Total order for text streams.
#[must_use]
pub fn compare_text_streams(x: &Stream, y: &Stream) -> std::cmp::Ordering {
    compare_language_then_pid(x, y)
}

/// English first, then language name, then PID — shared tail of the comparators.
fn compare_language_then_pid(x: &Stream, y: &Stream) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    if x.language_code == "eng" {
        return Ordering::Less;
    }
    if y.language_code == "eng" {
        return Ordering::Greater;
    }
    if x.language_code != y.language_code {
        return x.language_name().cmp(y.language_name());
    }
    x.pid.cmp(&y.pid)
}

/// Codec preference within a stream group, from `GetStreamTypeSortIndex`.
#[must_use]
pub const fn stream_type_sort_index(ty: StreamType) -> u8 {
    match ty {
        StreamType::Mpeg1Video => 1,
        StreamType::Mpeg2Video => 2,
        StreamType::AvcVideo => 3,
        StreamType::Vc1Video => 4,
        StreamType::MvcVideo => 5,
        StreamType::HevcVideo => 6,

        StreamType::Mpeg1Audio => 1,
        StreamType::Mpeg2Audio => 2,
        StreamType::Ac3PlusSecondaryAudio => 3,
        StreamType::DtsHdSecondaryAudio => 4,
        StreamType::Ac3Audio => 5,
        StreamType::DtsAudio => 6,
        StreamType::Ac3PlusAudio => 7,
        StreamType::Mpeg2AacAudio => 8,
        StreamType::Mpeg4AacAudio => 9,
        StreamType::DtsHdAudio => 10,
        StreamType::Ac3TrueHdAudio => 11,
        StreamType::DtsHdMasterAudio => 12,
        StreamType::LpcmAudio => 13,

        StreamType::Subtitle => 1,
        StreamType::InteractiveGraphics => 2,
        StreamType::PresentationGraphics => 3,

        StreamType::Unknown => 0,
    }
}

/// Bounds-checked big-endian cursor over the playlist bytes.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn at(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    fn bytes(&mut self, count: usize, context: &'static str) -> Result<&'a [u8], MplsError> {
        let end = self.pos + count;
        let slice = self.data.get(self.pos..end).ok_or(MplsError::OutOfBounds {
            context,
            offset: self.pos,
            needed: count,
            len: self.data.len(),
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self, context: &'static str) -> Result<u8, MplsError> {
        Ok(self.bytes(1, context)?[0])
    }

    fn u16(&mut self, context: &'static str) -> Result<u16, MplsError> {
        let b = self.bytes(2, context)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self, context: &'static str) -> Result<u32, MplsError> {
        let b = self.bytes(4, context)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn skip(&mut self, count: usize, context: &'static str) -> Result<(), MplsError> {
        self.bytes(count, context).map(|_| ())
    }

    fn seek(&mut self, pos: usize, context: &'static str) -> Result<(), MplsError> {
        if pos > self.data.len() {
            return Err(MplsError::OutOfBounds {
                context,
                offset: pos,
                needed: 1,
                len: self.data.len(),
            });
        }
        self.pos = pos;
        Ok(())
    }
}

/// Decode bytes as 7-bit ASCII, mapping everything else to `?`.
fn ascii(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| if *b < 0x80 { char::from(*b) } else { '?' })
        .collect()
}
