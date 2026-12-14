//! Port of `BDInfo/BDROM/BDROM.cs`: disc discovery and the two-pass scan.
//!
//! A [`Disc`] walks a `BDMV` directory, parses every `.clpi` and `.mpls`, then
//! scans the `.m2ts` files twice — exactly the sequence the GUI performs:
//!
//! 1. **Quick pass** ([`Disc::scan`] step 1): each stream file is demuxed with
//!    `full_scan = false`, which stops as soon as every declared stream has been
//!    identified. The result supplies the codec attributes (profile, bit depth,
//!    VBR flag, extension flags) that the CLPI cannot express.
//! 2. **Initialise** (`Playlist::initialize`): merge the reference clip's
//!    streams and clear every measured value — this is why the quick pass
//!    contributes no bitrate numbers to the report.
//! 3. **Full pass**: clear the playlists and demux each stream file again with
//!    `full_scan = true`, accumulating per-clip windows. Only these numbers
//!    reach the report.
//!
//! [`Disc::scan_selected`] runs the same three steps over a subset of the stream
//! files — the ones the named playlists reference — so one feature can be
//! measured without reading the rest of the disc.
//!
//! # ISO images
//!
//! [`Disc::open`] accepts a directory, a path inside one, or a `.iso` image.
//! Images are read through [`crate::volume::Volume`], which parses the UDF
//! volume with [`crate::udf`] and maps virtual paths such as
//! `BDMV/STREAM/00000.M2TS` to byte extents in the image. The rest of the scan
//! is unchanged: structure files are read into memory, stream files are read
//! sequentially through a bounded reader.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::clpi::{ClipInfo, ClpiError};
use crate::codec::StdProbe;
use crate::demux::{demux_with_probe, DemuxOptions, DemuxResult, PlaylistSet};
use crate::mpls::{MplsError, Playlist};
use crate::settings::Settings;
use crate::stream::{FrameRate, GraphicsInfo, StreamKind};
use crate::volume::{Volume, VolumeError};

/// One `.m2ts` file in `BDMV/STREAM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFileEntry {
    /// Name, uppercased to match playlist clip names.
    pub name: String,
    /// Full path on disk.
    pub path: PathBuf,
    /// File size in bytes.
    pub size: u64,
    /// Size of the matching `.ssif`, when the disc is 3D.
    pub interleaved_size: u64,
}

/// One `.ssif` file in `BDMV/STREAM/SSIF`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterleavedFileEntry {
    /// Name, uppercased.
    pub name: String,
    /// File size in bytes.
    pub size: u64,
}

/// Everything a disc scan needs, plus the results of both passes.
///
/// The flags are independent disc features, one per `Is*` property in C#.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default)]
pub struct Disc {
    /// Source of every file: a directory tree or a UDF image.
    pub volume: Volume,
    /// Directory containing `BDMV` (the image path for an ISO).
    pub root: PathBuf,
    /// The `BDMV` directory itself.
    pub bdmv: PathBuf,
    /// Volume label, i.e. the disc root directory name.
    pub volume_label: String,
    /// Disc title from `META/*/bdmt_*.xml`, if present and not a placeholder.
    pub disc_title: Option<String>,
    /// Total size of every file except `.ssif`.
    pub size: u64,
    /// `BDSVM`, `SLYVM` or `ANYVM` present.
    pub is_bd_plus: bool,
    /// A non-empty `BDJO` directory.
    pub is_bd_java: bool,
    /// `FilmIndex.xml` present at the root.
    pub is_dbox: bool,
    /// A `.mnv` file in `SNP`.
    pub is_psp: bool,
    /// Any `.ssif` file present.
    pub is_3d: bool,
    /// Set once a 25 or 50 fps video stream is seen.
    pub is_50hz: bool,
    /// `index.bdmv` starts with `INDX0300`.
    pub is_uhd: bool,

    /// Playlists keyed by uppercased file name.
    pub playlists: BTreeMap<String, Playlist>,
    /// Clip info files keyed by uppercased file name.
    pub clip_infos: BTreeMap<String, ClipInfo>,
    /// Stream files, in the order the scan visits them (size ascending).
    pub stream_files: Vec<StreamFileEntry>,
    /// Interleaved `.ssif` files keyed by uppercased name.
    pub interleaved_files: BTreeMap<String, InterleavedFileEntry>,
    /// Demux results keyed by uppercased stream file name.
    pub demuxed: BTreeMap<String, DemuxResult>,
    /// When set, the report and playlist listings cover only these playlists
    /// (upper-cased names). Scanning is a separate decision — see
    /// [`Disc::scan_selected`].
    ///
    /// Unlike the original, which always lists everything, this exists so a
    /// single feature can be inspected without waiting for the whole disc.
    pub selected_playlists: Option<BTreeSet<String>>,
    /// Non-fatal problems encountered while opening or scanning.
    pub warnings: Vec<String>,
    /// Scan options.
    pub settings: Settings,
}

/// Which of the two passes a [`ScanProgress`] snapshot belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanPass {
    /// Reads just enough of each file to identify its streams.
    Quick,
    /// Reads every file to the end to measure the clip windows.
    Full,
}

/// A progress snapshot from [`Disc::scan_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanProgress {
    /// The pass currently running.
    pub pass: ScanPass,
    /// Stream file being read, uppercased.
    pub file: String,
    /// 1-based position of `file` in this pass.
    pub file_index: usize,
    /// Number of stream files this pass visits.
    pub file_count: usize,
    /// Bytes read so far in this pass.
    pub bytes_done: u64,
    /// Sum of the sizes of the files this pass visits.
    pub bytes_total: u64,
}

/// Reads through to the file and lets the progress callback stop the scan.
///
/// Returning `false` from the callback becomes `ErrorKind::Interrupted`, which
/// the demuxer propagates as an I/O error; [`Disc::scan_file`] checks
/// `cancelled` to tell a cancellation from a real failure.
struct ProgressReader<'a, R> {
    inner: R,
    on_bytes: &'a mut dyn FnMut(u64) -> bool,
    cancelled: bool,
}

impl<R: io::Read> io::Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > 0 && !(self.on_bytes)(read as u64) {
            self.cancelled = true;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "scan cancelled"));
        }
        Ok(read)
    }
}

/// Everything that can stop a disc from opening.
#[derive(Debug)]
pub enum DiscError {
    /// The path could not be read.
    Io(std::io::Error),
    /// No `BDMV` directory was found.
    MissingBdmv(PathBuf),
    /// `BDMV` exists but `CLIPINF` or `PLAYLIST` is missing.
    MissingStructure(PathBuf),
    /// A file was passed but it is not a readable UDF image.
    Image(PathBuf, String),
}

impl fmt::Display for DiscError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::MissingBdmv(path) => {
                write!(
                    f,
                    "unable to locate a BD structure under {}",
                    path.display()
                )
            }
            Self::MissingStructure(path) => write!(
                f,
                "{} has a BDMV directory but no CLIPINF or PLAYLIST",
                path.display()
            ),
            Self::Image(path, reason) => {
                write!(
                    f,
                    "{} is not a readable UDF image: {reason}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for DiscError {}

impl From<std::io::Error> for DiscError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl Disc {
    /// Open a disc directory and parse its clip info and playlist files.
    ///
    /// This does not scan any stream data; call [`Disc::scan`] for that.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DiscError> {
        let path = path.as_ref();
        let volume = match Volume::open(path) {
            Ok(volume) => volume,
            Err(VolumeError::Io(err)) => return Err(DiscError::Io(err)),
            Err(VolumeError::Image(err)) => {
                return Err(DiscError::Image(path.to_path_buf(), err.to_string()))
            }
        };

        let bdmv = volume
            .locate_bdmv(path)
            .ok_or_else(|| DiscError::MissingBdmv(path.to_path_buf()))?;
        let root = bdmv
            .parent()
            .map_or_else(|| bdmv.clone(), Path::to_path_buf);

        let clipinf = volume.child_dir(&bdmv, "CLIPINF");
        let playlist_dir = volume.child_dir(&bdmv, "PLAYLIST");
        let Some(clipinf) = clipinf else {
            return Err(DiscError::MissingStructure(bdmv));
        };
        let Some(playlist_dir) = playlist_dir else {
            return Err(DiscError::MissingStructure(bdmv));
        };

        let mut disc = Self {
            volume_label: volume.volume_label(&root),
            size: volume.directory_size(&root),
            bdmv: bdmv.clone(),
            root,
            volume,
            ..Self::default()
        };
        let volume = &disc.volume;

        disc.is_uhd = read_index_version(volume, &bdmv).unwrap_or(false);
        disc.is_bd_plus = ["BDSVM", "SLYVM", "ANYVM"]
            .iter()
            .any(|name| volume.child_dir(&disc.root, name).is_some());
        disc.is_bd_java = volume
            .child_dir(&bdmv, "BDJO")
            .is_some_and(|dir| volume.has_any_file(&dir));
        disc.is_psp = volume
            .child_dir(&disc.root, "SNP")
            .is_some_and(|dir| !volume.files_with_ext(&dir, "mnv").is_empty());
        disc.is_dbox = volume.is_file(&disc.root.join("FilmIndex.xml"));
        disc.disc_title = read_disc_title(volume, &bdmv);

        let mut warnings = Vec::new();

        for file in volume.files_with_ext(&clipinf, "clpi") {
            let name = file_name_upper(&file);
            match volume
                .read(&file)
                .map_err(ClpiError::from)
                .and_then(|data| ClipInfo::parse(&data))
            {
                Ok(info) => {
                    disc.clip_infos.insert(name, info);
                }
                Err(err) => warnings.push(format!("{}: {err}", file.display())),
            }
        }

        for file in volume.files_with_ext(&playlist_dir, "mpls") {
            let name = file_name_upper(&file);
            match volume
                .read(&file)
                .map_err(MplsError::from)
                .and_then(|data| Playlist::parse_bytes(&data, name))
            {
                Ok(playlist) => {
                    disc.playlists.insert(playlist.name.clone(), playlist);
                }
                Err(err) => warnings.push(format!("{}: {err}", file.display())),
            }
        }

        if let Some(stream_dir) = volume.child_dir(&bdmv, "STREAM") {
            for file in volume.files_with_ext(&stream_dir, "m2ts") {
                let size = volume.file_size(&file).unwrap_or(0);
                disc.stream_files.push(StreamFileEntry {
                    name: file_name_upper(&file),
                    path: file,
                    size,
                    interleaved_size: 0,
                });
            }

            if let Some(ssif_dir) = volume.child_dir(&stream_dir, "SSIF") {
                for file in volume.files_with_ext(&ssif_dir, "ssif") {
                    let size = volume.file_size(&file).unwrap_or(0);
                    disc.interleaved_files.insert(
                        file_name_upper(&file),
                        InterleavedFileEntry {
                            name: file_name_upper(&file),
                            size,
                        },
                    );
                }
            }
        }

        // Attach the interleaved file to its stream file, the way `Scan` does.
        for entry in &mut disc.stream_files {
            let ssif_name = swap_extension(&entry.name, "SSIF");
            if let Some(ssif) = disc.interleaved_files.get(&ssif_name) {
                entry.interleaved_size = ssif.size;
            }
        }

        disc.is_3d = !disc.interleaved_files.is_empty();

        // Mirror `TSStreamClip`'s constructor: a clip carries the sizes of the
        // files it points at, which is what the GUI shows as estimated size.
        let sizes: BTreeMap<String, (u64, u64)> = disc
            .stream_files
            .iter()
            .map(|entry| (entry.name.clone(), (entry.size, entry.interleaved_size)))
            .collect();
        for playlist in disc.playlists.values_mut() {
            for clip in &mut playlist.clips {
                if let Some((size, interleaved)) = sizes.get(&clip.name) {
                    clip.file_size = *size;
                    clip.interleaved_file_size = *interleaved;
                }
            }
        }

        // `CompareStreamFiles` sorts ascending by size, with unreadable files
        // last; every file here has a size, so it is a plain ascending sort.
        disc.stream_files
            .sort_by(|a, b| a.size.cmp(&b.size).then_with(|| a.name.cmp(&b.name)));

        disc.warnings = warnings;
        Ok(disc)
    }

    /// Run both scan passes and fill in every playlist's measurements.
    pub fn scan(&mut self) {
        self.scan_filtered(None, &mut |_| true);
    }

    /// Run both passes, but only over the stream files the named playlists use.
    ///
    /// This is the fast path for looking at one feature on a large disc: the
    /// demuxer never opens the other stream files, so a 70 GB main feature costs
    /// one read of its own `.m2ts` instead of one read of the whole disc.
    ///
    /// The passes stay identical for the files that *are* scanned, so the
    /// selected playlists measure exactly what a full scan would report. Two
    /// consequences follow, and both are why [`Disc::selected_playlists`] should
    /// be set to the same names:
    ///
    /// * Playlists left out keep only what `.mpls` and `.clpi` declare — no
    ///   bitrates, no sizes.
    /// * Disc-wide flags that a stream pass can set stay false if the only clip
    ///   that would set them belongs to a playlist that was skipped.
    pub fn scan_selected(&mut self, names: &[String]) {
        let clips = self.clips_referenced_by(names);
        self.scan_filtered(Some(&clips), &mut |_| true);
    }

    /// The quick pass C# `BDROM.Scan()` performs when a disc is opened.
    ///
    /// Reads only the head of each stream file (the codec probes stop as soon
    /// as every stream is initialised), then initialises the playlists so the
    /// `Description` columns carry the codec information the parser recovered.
    /// No bitrate measurement is kept; [`Disc::scan`] clears it anyway.
    pub fn quick_scan(&mut self) {
        let order: Vec<usize> = (0..self.stream_files.len()).collect();
        let bytes_total: u64 = order
            .iter()
            .map(|index| self.stream_files[*index].size)
            .sum();
        self.run_pass(&order, ScanPass::Quick, bytes_total, &mut |_| true);
        self.initialise_playlists();
        self.detect_50hz_and_base_views();
    }

    /// Run both passes and report progress as bytes are read.
    ///
    /// `names` restricts the scan to the stream files those playlists
    /// reference; `None` scans the whole disc. The callback is invoked roughly
    /// once per read buffer (5 MB). Returning `false` stops the scan, which
    /// then returns `false` as well and leaves the disc partially measured.
    pub fn scan_with_progress(
        &mut self,
        names: Option<&[String]>,
        progress: &mut dyn FnMut(&ScanProgress) -> bool,
    ) -> bool {
        let clips = names.map(|names| self.clips_referenced_by(names));
        self.scan_filtered(clips.as_ref(), progress)
    }

    /// Names of every clip the given playlists reference.
    fn clips_referenced_by(&self, names: &[String]) -> BTreeSet<String> {
        let mut clips = BTreeSet::new();
        for name in names {
            if let Some(playlist) = self.playlists.get(name) {
                clips.extend(playlist.clips.iter().map(|clip| clip.name.clone()));
            }
        }
        clips
    }

    /// The shared body of [`Disc::scan`] and [`Disc::scan_selected`], where
    /// `clips` limits which stream files take part.
    ///
    /// Returns `false` when `progress` cancelled the scan.
    fn scan_filtered(
        &mut self,
        clips: Option<&BTreeSet<String>>,
        progress: &mut dyn FnMut(&ScanProgress) -> bool,
    ) -> bool {
        let order: Vec<usize> = (0..self.stream_files.len())
            .filter(|index| match clips {
                Some(names) => names.contains(&self.stream_files[*index].name),
                None => true,
            })
            .collect();
        let bytes_total: u64 = order
            .iter()
            .map(|index| self.stream_files[*index].size)
            .sum();

        if !self.run_pass(&order, ScanPass::Quick, bytes_total, progress) {
            return false;
        }

        self.initialise_playlists();
        self.detect_50hz_and_base_views();

        // The GUI clears every playlist once before the full pass;
        // `Scan`'s quick-pass numbers never reach the report.
        for playlist in self.playlists.values_mut() {
            playlist.clear_bitrates();
        }

        self.run_pass(&order, ScanPass::Full, bytes_total, progress)
    }

    /// One pass over `order`, feeding [`ScanProgress`] as each chunk is read.
    fn run_pass(
        &mut self,
        order: &[usize],
        pass: ScanPass,
        bytes_total: u64,
        progress: &mut dyn FnMut(&ScanProgress) -> bool,
    ) -> bool {
        let mut bytes_done = 0u64;

        for (position, index) in order.iter().enumerate() {
            let Some(name) = self
                .stream_files
                .get(*index)
                .map(|entry| entry.name.clone())
            else {
                continue;
            };

            let mut on_bytes = |read: u64| -> bool {
                bytes_done += read;
                progress(&ScanProgress {
                    pass,
                    file: name.clone(),
                    file_index: position + 1,
                    file_count: order.len(),
                    bytes_done,
                    bytes_total,
                })
            };

            if !self.scan_file(*index, pass == ScanPass::Full, &mut on_bytes) {
                return false;
            }
        }

        true
    }

    /// Demux one stream file, reporting bytes read through `on_bytes`.
    ///
    /// Returns `false` when the callback cancelled the scan.
    fn scan_file(
        &mut self,
        index: usize,
        full_scan: bool,
        on_bytes: &mut dyn FnMut(u64) -> bool,
    ) -> bool {
        let Some(entry) = self.stream_files.get(index).cloned() else {
            return true;
        };

        let referencing: Vec<String> = self
            .playlists
            .iter()
            .filter(|(_, playlist)| playlist.clips.iter().any(|clip| clip.name == entry.name))
            .map(|(name, _)| name.clone())
            .collect();

        let set = PlaylistSet::new(
            entry.name.clone(),
            referencing
                .iter()
                .filter_map(|name| self.playlists.get(name).cloned())
                .collect(),
        );

        let mut probe = StdProbe::new(full_scan);
        probe.extended_diagnostics = self.settings.extended_stream_diagnostics;

        let source = match self.volume.open_reader(&entry.path) {
            Ok(source) => source,
            Err(err) => {
                self.warnings
                    .push(format!("{}: {err}", entry.path.display()));
                return true;
            }
        };

        let mut reader = ProgressReader {
            inner: source,
            on_bytes,
            cancelled: false,
        };

        let result = match demux_with_probe(&mut reader, set, probe, DemuxOptions { full_scan }) {
            Ok(result) => result,
            Err(_) if reader.cancelled => return false,
            Err(err) => {
                self.warnings
                    .push(format!("{}: {err}", entry.path.display()));
                return true;
            }
        };

        for playlist in &result.playlists {
            self.playlists
                .insert(playlist.name.clone(), playlist.clone());
        }
        self.demuxed.insert(entry.name.clone(), result);
        true
    }

    /// Merge each playlist's reference clip and clear its measurements.
    ///
    /// Safe to call before any scan: with an empty `demuxed` it builds the
    /// stream list from `.clpi` and `.mpls` alone — the structural view the GUI
    /// shows before "Scan Bitrates" is pressed.
    pub fn initialise_playlists(&mut self) {
        let mut playlists = std::mem::take(&mut self.playlists);
        for playlist in playlists.values_mut() {
            playlist.initialize(&self.clip_infos, &self.demuxed, &self.settings);
        }
        self.playlists = playlists;
    }

    /// Port of `FormMain.UpdateSubtitleChapterCount`.
    ///
    /// `TSCodecPGS.Scan` counts captions only during the full pass and writes
    /// them to `TSStreamFile.Streams`, not to the playlist streams cloned from
    /// `.clpi`. The WinForms shell sums them back onto every playlist's
    /// graphics streams after each progress tick and once more on completion;
    /// `SortedStreams` shares those objects, so the Description column (and a
    /// report generated from the GUI) reads `1920x1080 / N Captions`.
    ///
    /// The standalone report generator never calls this, which is why a
    /// baseline report keeps its subtitle Description empty. Rust additionally
    /// keeps [`Playlist::streams`] and [`Playlist::sorted_streams`] as separate
    /// copies, so both are updated here; angle clones are left alone.
    ///
    /// Callers that want byte-identical CLI/baseline reports should not call it.
    pub fn update_subtitle_chapter_count(&mut self) {
        let demuxed = &self.demuxed;
        for playlist in self.playlists.values_mut() {
            // Reset the counters but keep the width/height, as the original does.
            let mut totals: BTreeMap<u16, GraphicsInfo> = BTreeMap::new();
            for (pid, stream) in &playlist.streams {
                if let StreamKind::Graphics(info) = &stream.kind {
                    let mut zeroed = info.clone();
                    zeroed.captions = 0;
                    zeroed.forced_captions = 0;
                    totals.insert(*pid, zeroed);
                }
            }

            for clip in &playlist.clips {
                let Some(result) = demuxed.get(&clip.name) else {
                    continue;
                };
                for clip_stream in result.streams.values() {
                    let Some(total) = totals.get_mut(&clip_stream.pid) else {
                        continue;
                    };
                    let StreamKind::Graphics(clip_info) = &clip_stream.kind else {
                        continue;
                    };
                    total.forced_captions += clip_info.forced_captions;
                    total.captions += clip_info.captions;
                    if total.width == 0 && clip_info.width > 0 {
                        total.width = clip_info.width;
                    }
                    if total.height == 0 && clip_info.height > 0 {
                        total.height = clip_info.height;
                    }
                }
            }

            for (pid, info) in &totals {
                if let Some(stream) = playlist.streams.get_mut(pid) {
                    if let StreamKind::Graphics(target) = &mut stream.kind {
                        *target = info.clone();
                    }
                }
            }
            for stream in &mut playlist.sorted_streams {
                if stream.angle_index > 0 {
                    continue;
                }
                if let (StreamKind::Graphics(target), Some(info)) =
                    (&mut stream.kind, totals.get(&stream.pid))
                {
                    *target = info.clone();
                }
            }
        }
    }

    /// True when `name` is part of an explicit selection.
    #[must_use]
    pub fn is_selected(&self, name: &str) -> bool {
        match &self.selected_playlists {
            Some(names) => names.contains(name),
            None => true,
        }
    }

    /// Whether the report and the playlist listings should include `playlist`.
    ///
    /// An explicit selection always wins over the length and looping filters: a
    /// caller that names a playlist has already decided it wants to see it.
    #[must_use]
    fn includes(&self, playlist: &Playlist) -> bool {
        match &self.selected_playlists {
            Some(names) => names.contains(&playlist.name),
            None => playlist.is_valid(&self.settings),
        }
    }

    /// Port of the `Is50Hz` and base-view block at the end of `BDROM.Scan`.
    fn detect_50hz_and_base_views(&mut self) {
        for playlist in self.playlists.values_mut() {
            if self.is_50hz {
                // Faithful: the original `continue`s before the base-view pass
                // for every playlist once 50 Hz content has been seen.
                continue;
            }

            let video_count = playlist
                .streams
                .values()
                .filter(|stream| stream.stream_type.is_video())
                .count();

            let mut seen_50hz = false;
            for stream in playlist.streams.values_mut() {
                let stream_type = stream.stream_type;
                let Some(video) = stream.video_mut() else {
                    continue;
                };

                if matches!(video.frame_rate, FrameRate::Fps25 | FrameRate::Fps50) {
                    seen_50hz = true;
                }

                if video_count <= 1 || !self.is_3d {
                    continue;
                }

                video.base_view = Some(match stream_type {
                    crate::stream::StreamType::AvcVideo => playlist.mvc_base_view_r,
                    crate::stream::StreamType::MvcVideo => !playlist.mvc_base_view_r,
                    _ => false,
                });
            }

            if seen_50hz {
                self.is_50hz = true;
            }
        }
    }

    /// Playlists in the order the GUI lists them, which is also the order the
    /// report prints them.
    ///
    /// Mirrors `FormMain`: sort by length descending then name, then greedily
    /// group playlists that share a clip, then sort inside each group. A disc
    /// therefore reads as "main feature, then its other cuts, then the extras",
    /// rather than alphabetically by `.mpls` name.
    #[must_use]
    pub fn ordered_playlists(&self) -> Vec<&Playlist> {
        self.grouped_playlists()
            .into_iter()
            .map(|(_, playlist)| playlist)
            .collect()
    }

    /// [`Disc::ordered_playlists`], keeping the 1-based group each playlist was
    /// assigned to — the number the GUI shows in its Group column.
    #[must_use]
    pub fn grouped_playlists(&self) -> Vec<(usize, &Playlist)> {
        let mut sorted: Vec<&Playlist> = self
            .playlists
            .values()
            .filter(|playlist| self.includes(playlist))
            .collect();
        sorted.sort_by(|a, b| compare_playlists(a, b));

        // A playlist joins the first group that already holds a clip with the
        // same name; otherwise it starts a new group.
        let mut groups: Vec<Vec<&Playlist>> = Vec::new();
        for playlist in sorted {
            let mut matched: Option<usize> = None;

            'outer: for (index, group) in groups.iter().enumerate() {
                for other in group {
                    if playlist
                        .clips
                        .iter()
                        .any(|clip| other.clips.iter().any(|peer| peer.name == clip.name))
                    {
                        matched = Some(index);
                        break 'outer;
                    }
                }
            }

            match matched {
                Some(index) => groups[index].push(playlist),
                None => groups.push(vec![playlist]),
            }
        }

        let capacity: usize = groups.iter().map(Vec::len).sum();
        let mut ordered = Vec::with_capacity(capacity);
        for (index, group) in groups.iter_mut().enumerate() {
            group.sort_by(|a, b| compare_playlists(a, b));
            ordered.extend(group.iter().map(|playlist| (index + 1, *playlist)));
        }
        ordered
    }

    /// Playlists the report should include, in file-name order.
    #[must_use]
    pub fn reportable_playlists(&self) -> Vec<&Playlist> {
        self.playlists
            .values()
            .filter(|playlist| self.includes(playlist))
            .collect()
    }

    /// The stream file a clip's measurements came from.
    #[must_use]
    pub fn demux_for_clip(&self, clip_name: &str) -> Option<&DemuxResult> {
        self.demuxed.get(clip_name)
    }
}

/// `ReadIndexVersion`: `INDX0300` marks an Ultra HD disc.
fn read_index_version(volume: &Volume, bdmv: &Path) -> Option<bool> {
    let files = volume.files_with_ext(bdmv, "bdmv");
    let index = files.iter().find(|path| {
        path.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("index.bdmv"))
    })?;

    let data = volume.read(index).ok()?;
    if data.len() < 8 {
        return None;
    }
    let version = String::from_utf8_lossy(&data[..8]);
    Some(version == "INDX0300")
}

/// Read the disc title out of `META/*/bdmt_*.xml` with a minimal tag scan.
///
/// The original parses the file with `XmlDocument` and an XPath over the
/// `urn:BDA:bdmv;discinfo` namespace. Pulling in an XML parser for one element
/// is not worth it, so this looks for `<name>` (namespaced or not) and falls
/// back to nothing when the element is absent or the text is the placeholder
/// `"blu-ray"`.
fn read_disc_title(volume: &Volume, bdmv: &Path) -> Option<String> {
    let meta = volume.child_dir(bdmv, "META")?;

    let mut candidates = Vec::new();
    volume.collect_xml(&meta, &mut candidates);
    candidates.sort();

    let preferred = candidates
        .iter()
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("bdmt_eng.xml"))
        })
        .or_else(|| candidates.first())?;

    let xml = volume.read_to_string(preferred).ok()?;
    let title = extract_name_element(&xml)?;

    if title.eq_ignore_ascii_case("blu-ray") {
        return None;
    }
    Some(title)
}

/// Pull the first `<name>...</name>` (or `<di:name>`) inner text out of `xml`.
fn extract_name_element(xml: &str) -> Option<String> {
    for tag in ["di:name", "name"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        if let Some(start) = xml.find(&open) {
            let rest = &xml[start + open.len()..];
            if let Some(end) = rest.find(&close) {
                return Some(rest[..end].trim().to_string());
            }
        }
    }
    None
}

/// Uppercased file name, used as the dictionary key everywhere.
fn file_name_upper(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_uppercase())
        .unwrap_or_default()
}

/// Replace a file name's extension, keeping the stem.
fn swap_extension(name: &str, extension: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, _)) => format!("{stem}.{extension}"),
        None => name.to_string(),
    }
}

/// Total length descending, then name ascending — `FormMain.ComparePlaylistFiles`.
fn compare_playlists(a: &Playlist, b: &Playlist) -> std::cmp::Ordering {
    b.total_length()
        .partial_cmp(&a.total_length())
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| a.name.cmp(&b.name))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bdinfo-disc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_bdmv_from_a_nested_path() {
        let root = temp_dir("nested");
        let bdmv = root.join("BDMV");
        fs::create_dir_all(bdmv.join("STREAM")).unwrap();
        fs::create_dir_all(bdmv.join("CLIPINF")).unwrap();
        fs::create_dir_all(bdmv.join("PLAYLIST")).unwrap();

        let volume = Volume::default();
        assert_eq!(volume.locate_bdmv(&bdmv.join("STREAM")), Some(bdmv.clone()));

        // Going up from the disc root also works.
        assert_eq!(volume.locate_bdmv(&root), Some(bdmv.clone()));

        // And from a sibling path, the direct child lookup wins.
        let sibling = root.join("other");
        fs::create_dir_all(&sibling).unwrap();
        assert_eq!(volume.locate_bdmv(&sibling), None);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn opens_a_minimal_disc_and_records_its_label() {
        let root = temp_dir("minimal");
        let bdmv = root.join("BDMV");
        fs::create_dir_all(bdmv.join("STREAM")).unwrap();
        fs::create_dir_all(bdmv.join("CLIPINF")).unwrap();
        fs::create_dir_all(bdmv.join("PLAYLIST")).unwrap();
        fs::write(bdmv.join("index.bdmv"), b"INDX0300").unwrap();

        let disc = Disc::open(&root).unwrap();
        assert_eq!(
            disc.volume_label,
            root.file_name().unwrap().to_string_lossy()
        );
        assert!(disc.is_uhd);
        assert!(!disc.is_3d);
        assert!(disc.stream_files.is_empty(), "no stream files were written");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_a_file_that_is_not_a_udf_image() {
        let root = temp_dir("image");
        let image = root.join("disc.iso");
        fs::write(&image, b"not really an iso").unwrap();

        let err = Disc::open(&image).unwrap_err();
        assert!(matches!(err, DiscError::Image(_, _)));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_bdmv_is_reported() {
        let root = temp_dir("nobdmv");
        let err = Disc::open(&root).unwrap_err();
        assert!(matches!(err, DiscError::MissingBdmv(_)));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn disc_size_skips_interleaved_files() {
        let root = temp_dir("size");
        fs::create_dir_all(root.join("BDMV/STREAM/SSIF")).unwrap();
        fs::write(root.join("BDMV/STREAM/00001.m2ts"), vec![0u8; 100]).unwrap();
        fs::write(root.join("BDMV/STREAM/SSIF/00001.ssif"), vec![0u8; 999]).unwrap();
        assert_eq!(Volume::default().directory_size(&root), 100);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn extracts_the_disc_title_from_a_namespaced_element() {
        let xml = r#"<?xml version="1.0"?>
            <discinfo xmlns="urn:BDA:bdmv;discinfo">
              <di:discinfo xmlns:di="urn:BDA:bdmv;discinfo">
                <di:title><di:name>Example Feature</di:name></di:title>
              </di:discinfo>
            </discinfo>"#;
        assert_eq!(
            extract_name_element(xml).as_deref(),
            Some("Example Feature")
        );
    }

    #[test]
    fn the_blu_ray_placeholder_is_dropped() {
        let root = temp_dir("title");
        let meta = root.join("BDMV/META/DL");
        fs::create_dir_all(&meta).unwrap();
        fs::write(
            meta.join("bdmt_eng.xml"),
            "<discinfo><title><name>blu-ray</name></title></discinfo>",
        )
        .unwrap();
        assert_eq!(
            read_disc_title(&Volume::default(), &root.join("BDMV")),
            None
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn swap_extension_keeps_the_stem() {
        assert_eq!(swap_extension("00001.M2TS", "SSIF"), "00001.SSIF");
        assert_eq!(swap_extension("00001", "SSIF"), "00001");
    }

    fn graphics_stream(
        pid: u16,
        width: i32,
        height: i32,
        captions: i32,
        forced: i32,
    ) -> crate::stream::Stream {
        let mut stream =
            crate::stream::Stream::new(pid, crate::stream::StreamType::PresentationGraphics);
        if let StreamKind::Graphics(info) = &mut stream.kind {
            *info = GraphicsInfo {
                width,
                height,
                captions,
                forced_captions: forced,
            };
        }
        stream
    }

    #[test]
    fn subtitle_chapter_counts_are_summed_from_every_clip() {
        use crate::clip::StreamClip;
        use crate::demux::DemuxResult;

        let mut playlist = Playlist {
            name: "00001.MPLS".into(),
            ..Playlist::default()
        };
        // The merged entry starts with stale counts; the original zeroes them.
        playlist
            .streams
            .insert(0x1200, graphics_stream(0x1200, 1920, 1080, 99, 9));
        playlist
            .sorted_streams
            .push(graphics_stream(0x1200, 0, 0, 0, 0));
        let mut angle = graphics_stream(0x1200, 0, 0, 0, 0);
        angle.angle_index = 1;
        playlist.sorted_streams.push(angle);
        for name in ["00001.M2TS", "00002.M2TS"] {
            playlist.clips.push(StreamClip {
                name: name.into(),
                ..StreamClip::default()
            });
        }

        let mut disc = Disc {
            playlists: BTreeMap::from([(playlist.name.clone(), playlist)]),
            ..Disc::default()
        };
        for (name, captions, forced) in [("00001.M2TS", 12, 2), ("00002.M2TS", 8, 1)] {
            disc.demuxed.insert(
                name.into(),
                DemuxResult {
                    streams: BTreeMap::from([(
                        0x1200,
                        graphics_stream(0x1200, 1920, 1080, captions, forced),
                    )]),
                    ..DemuxResult::default()
                },
            );
        }

        disc.update_subtitle_chapter_count();
        let merged = &disc.playlists["00001.MPLS"];
        let expected = "1920x1080 / 20 Captions (3 Forced Captions)";
        assert_eq!(merged.streams[&0x1200].description(), expected);
        assert_eq!(
            merged
                .sorted_streams
                .iter()
                .find(|s| s.angle_index == 0)
                .unwrap()
                .description(),
            expected
        );
        assert_eq!(
            merged
                .sorted_streams
                .iter()
                .find(|s| s.angle_index == 1)
                .unwrap()
                .description(),
            ""
        );

        // Progress ticks call it repeatedly; the counters must not double.
        disc.update_subtitle_chapter_count();
        assert_eq!(
            disc.playlists["00001.MPLS"].streams[&0x1200].description(),
            expected
        );
    }
}
