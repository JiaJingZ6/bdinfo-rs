//! Application state behind the GUI.
//!
//! `bdinfo-tauri` shares one [`App`] across every command. It owns the loaded
//! [`Disc`] and the scan job. While a scan runs
//! the disc moves to the worker thread, and a pre-scan snapshot (`view`) is
//! served instead, so the page keeps showing the disc's structure while the
//! progress bar advances.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bdinfo_core::disc::{Disc, DiscError, ScanPass, ScanProgress};
use bdinfo_core::report::{self, extras, ReportOptions};
use bdinfo_core::settings::Settings;

use crate::json::Json;

/// Version shown in the header; the same string the report prints on its
/// `BDInfo:` line.
pub const VERSION: &str = bdinfo_core::report::BDINFO_VERSION;

/// Shared state for the whole app.
pub struct App {
    inner: Mutex<Inner>,
    cancel: AtomicBool,
}

struct Inner {
    /// The loaded disc, `None` while a scan holds it.
    disc: Option<Disc>,
    /// Snapshot served while a scan runs, so tables do not empty out.
    view: Option<Disc>,
    /// Path of the loaded disc.
    path: Option<PathBuf>,
    /// Text shown in the source field (also set when an open fails).
    source_text: Option<String>,
    /// Why the last open attempt failed, when it failed during startup.
    open_error: Option<String>,
    settings: Settings,
    prefs: Prefs,
    job: Job,
}

/// Options that only affect presentation, mirroring `BDInfoGuiSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Prefs {
    generate_diagnostics: bool,
    generate_summary: bool,
    show_chapter_count: bool,
    human_sizes: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            generate_diagnostics: true,
            generate_summary: true,
            show_chapter_count: false,
            human_sizes: true,
        }
    }
}

/// Progress of the scan job.
#[derive(Debug, Default)]
enum Job {
    #[default]
    Idle,
    Running(Running),
    Done {
        elapsed_ms: u64,
    },
    Cancelled {
        elapsed_ms: u64,
    },
}

#[derive(Debug)]
struct Running {
    pass: ScanPass,
    file: String,
    file_index: usize,
    file_count: usize,
    bytes_done: u64,
    bytes_total: u64,
    started: Instant,
}

impl App {
    /// An app with no disc loaded.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                disc: None,
                view: None,
                path: None,
                source_text: None,
                open_error: None,
                settings: Settings::default(),
                prefs: Prefs::default(),
                job: Job::Idle,
            }),
            cancel: AtomicBool::new(false),
        }
    }

    /// Record a failure from the initial open so the page can show it.
    pub fn set_startup_problem(&self, path: &str, message: String) {
        let mut inner = self.lock();
        inner.source_text = Some(path.to_string());
        inner.open_error = Some(message);
    }

    /// Parse a disc's structure and prepare its playlists for display.
    pub fn open(&self, path: &str) -> Result<(), String> {
        let mut inner = self.lock();
        if matches!(inner.job, Job::Running(_)) {
            return Err("A scan is running. Cancel it before opening another disc.".to_string());
        }

        let text = path.trim().trim_matches('"');
        if text.is_empty() {
            return Err("Enter or choose a disc folder first.".to_string());
        }
        let path = PathBuf::from(text);
        if !path.exists() {
            return Err(format!(
                "There is nothing at {}. Check the path and try again.",
                path.display()
            ));
        }

        let mut disc = Disc::open(&path).map_err(friendly_error)?;
        disc.settings = inner.settings;
        // Match `BDROM.Scan()`: a quick pass over the head of every stream file
        // fills in the codec details shown in the Description column, then the
        // structural playlist view is built. No bitrate measurement yet.
        disc.quick_scan();

        inner.path = Some(path);
        inner.source_text = Some(text.to_string());
        inner.open_error = None;
        inner.disc = Some(disc);
        inner.view = None;
        inner.job = Job::Idle;
        Ok(())
    }

    /// Start a background scan of the named playlists (empty = whole disc).
    ///
    /// # Errors
    ///
    /// Returns a message when a scan is already running or no disc is loaded.
    pub fn start_scan(self: &Arc<Self>, names: Vec<String>) -> Result<(), String> {
        let mut inner = self.lock();
        if matches!(inner.job, Job::Running(_)) {
            return Err("A scan is already running.".to_string());
        }
        let Some(disc) = inner.disc.take() else {
            return Err("Open a disc before scanning.".to_string());
        };

        inner.view = Some(disc.clone());
        inner.job = Job::Running(Running {
            pass: ScanPass::Quick,
            file: String::new(),
            file_index: 0,
            file_count: 0,
            bytes_done: 0,
            bytes_total: 0,
            started: Instant::now(),
        });
        self.cancel.store(false, Ordering::SeqCst);
        drop(inner);

        let app = Arc::clone(self);
        std::thread::spawn(move || {
            let started = Instant::now();
            let selection = if names.is_empty() {
                None
            } else {
                Some(names.as_slice())
            };

            let mut disc = disc;
            let completed = disc.scan_with_progress(selection, &mut |progress| {
                let mut inner = app.lock();
                if let Job::Running(running) = &mut inner.job {
                    apply_progress(running, progress);
                }
                drop(inner);
                !app.cancel.load(Ordering::SeqCst)
            });
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

            let mut inner = app.lock();
            inner.view = None;
            if completed {
                // `FormMain.UpdateSubtitleChapterCount`: fold the full pass's
                // per-clip caption counts into the playlist graphics streams.
                // The page reads a snapshot during the scan, so doing it once
                // on completion is enough; the CLI never calls this, keeping
                // its reports byte-identical to the C# baseline.
                disc.update_subtitle_chapter_count();
                inner.disc = Some(disc);
                inner.job = Job::Done { elapsed_ms };
            } else {
                // A cancelled scan leaves partial measurements behind. Reopen
                // the structure so the page shows the disc as it was before.
                let reopened = inner.path.clone().and_then(|path| Disc::open(path).ok());
                inner.disc = reopened.map(|mut fresh| {
                    fresh.settings = inner.settings;
                    fresh.initialise_playlists();
                    fresh
                });
                inner.job = Job::Cancelled { elapsed_ms };
            }
        });

        Ok(())
    }

    /// Ask a running scan to stop.
    pub fn cancel_scan(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Update settings from request parameters; unknown keys are ignored.
    ///
    /// # Errors
    ///
    /// Returns a message when a scan is running or a value does not parse.
    pub fn apply_settings(&self, params: &[(String, String)]) -> Result<(), String> {
        let mut inner = self.lock();
        if matches!(inner.job, Job::Running(_)) {
            return Err("A scan is running. Cancel it before changing settings.".to_string());
        }

        let mut settings = inner.settings;
        let mut prefs = inner.prefs;
        for (key, value) in params {
            match key.as_str() {
                "filterShort" => settings.filter_short_playlists = flag(value),
                "filterLooping" => settings.filter_looping_playlists = flag(value),
                "enableSsif" => settings.enable_ssif = flag(value),
                "extended" => settings.extended_stream_diagnostics = flag(value),
                "keepOrder" => settings.keep_stream_order = flag(value),
                "minLength" => {
                    let seconds: f64 = value
                        .parse()
                        .map_err(|_| format!("{value} is not a number of seconds."))?;
                    if !seconds.is_finite() || seconds < 0.0 {
                        return Err("The minimum length must be zero or more seconds.".to_string());
                    }
                    settings.filter_short_playlists_value = seconds;
                }
                "diagnostics" => prefs.generate_diagnostics = flag(value),
                "summary" => prefs.generate_summary = flag(value),
                "chapters" => prefs.show_chapter_count = flag(value),
                "humanSizes" => prefs.human_sizes = flag(value),
                _ => {}
            }
        }

        inner.settings = settings;
        inner.prefs = prefs;
        if let Some(disc) = inner.disc.as_mut() {
            disc.settings = settings;
            // Rebuild the merged stream list so ordering and SSIF changes show
            // up now. Only before a scan: initialise clears measurements.
            if disc.demuxed.is_empty() {
                disc.initialise_playlists();
            }
        }
        Ok(())
    }

    /// Render the text report for the named playlists (empty = every playlist
    /// that passes the filters).
    ///
    /// # Errors
    ///
    /// Returns a message when no disc is loaded or a scan is in flight.
    pub fn report(&self, names: &[String]) -> Result<String, String> {
        let mut inner = self.lock();
        if matches!(inner.job, Job::Running(_)) {
            return Err("A scan is still running. Wait for it to finish first.".to_string());
        }
        let prefs = inner.prefs;
        let disc = inner
            .disc
            .as_mut()
            .ok_or_else(|| "Open a disc before viewing a report.".to_string())?;

        let saved = disc.selected_playlists.take();
        if !names.is_empty() {
            disc.selected_playlists = Some(names.iter().cloned().collect::<BTreeSet<_>>());
        }
        let text = report::generate(
            disc,
            ReportOptions {
                stream_diagnostics: prefs.generate_diagnostics,
                text_summary: prefs.generate_summary,
            },
        );
        disc.selected_playlists = saved;
        Ok(text)
    }

    /// The full state document the page polls.
    #[must_use]
    pub fn state_json(&self) -> String {
        let inner = self.lock();
        let disc = inner.view.as_ref().or(inner.disc.as_ref());

        let document = Json::obj(vec![
            ("version", Json::str(VERSION)),
            (
                "path",
                Json::opt_str(inner.path.as_deref().and_then(Path::to_str)),
            ),
            ("disc", disc.map_or(Json::Null, disc_json)),
            (
                "playlists",
                disc.map_or(Json::Arr(Vec::new()), playlists_json),
            ),
            ("settings", settings_json(&inner.settings)),
            ("prefs", prefs_json(&inner.prefs)),
            ("scan", job_json(&inner.job)),
            ("openError", Json::opt_str(inner.open_error.as_deref())),
            (
                "warnings",
                disc.map_or(Json::Arr(Vec::new()), |disc| {
                    Json::Arr(disc.warnings.iter().cloned().map(Json::Str).collect())
                }),
            ),
        ]);
        document.render()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned lock only means another request panicked mid-read; the
        // state is plain data, so carry on rather than refusing every request.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

fn apply_progress(running: &mut Running, progress: &ScanProgress) {
    running.pass = progress.pass;
    running.file.clone_from(&progress.file);
    running.file_index = progress.file_index;
    running.file_count = progress.file_count;
    running.bytes_done = progress.bytes_done;
    running.bytes_total = progress.bytes_total;
}

/// Turn a [`DiscError`] into a sentence that tells the person what to do.
fn friendly_error(error: DiscError) -> String {
    match error {
        DiscError::MissingBdmv(path) => format!(
            "No BDMV folder under {}. Choose the folder that contains BDMV.",
            path.display()
        ),
        DiscError::MissingStructure(path) => format!(
            "{} has a BDMV folder without CLIPINF or PLAYLIST.",
            path.display()
        ),
        DiscError::Image(path, reason) => format!(
            "{} could not be read as a UDF image: {reason}. Choose a Blu-ray folder or a .iso image.",
            path.display()
        ),
        DiscError::Io(error) => error.to_string(),
    }
}

fn flag(value: &str) -> bool {
    matches!(value, "1" | "true" | "on" | "yes")
}

fn disc_json(disc: &Disc) -> Json {
    let mut features: Vec<Json> = extras(disc).into_iter().map(Json::str).collect();
    if disc.is_bd_plus {
        features.push(Json::str("BD+"));
    }

    Json::obj(vec![
        ("title", Json::opt_str(disc.disc_title.as_deref())),
        ("label", Json::str(disc.volume_label.clone())),
        ("bdmv", Json::str(disc.bdmv.display().to_string())),
        ("root", Json::str(disc.root.display().to_string())),
        ("size", Json::Uint(disc.size)),
        ("isUhd", Json::Bool(disc.is_uhd)),
        ("is3d", Json::Bool(disc.is_3d)),
        ("isJava", Json::Bool(disc.is_bd_java)),
        ("isBdPlus", Json::Bool(disc.is_bd_plus)),
        ("features", Json::Arr(features)),
    ])
}

fn playlists_json(disc: &Disc) -> Json {
    let playlists = disc
        .grouped_playlists()
        .into_iter()
        .map(|(group, playlist)| {
            let estimated = if disc.settings.enable_ssif && playlist.interleaved_file_size() > 0 {
                playlist.interleaved_file_size()
            } else {
                playlist.file_size()
            };

            Json::obj(vec![
                ("name", Json::str(playlist.name.clone())),
                ("group", Json::Uint(group as u64)),
                ("length", Json::Float(playlist.total_length())),
                ("estimated", Json::Uint(estimated)),
                ("measured", Json::Uint(playlist.total_angle_size())),
                ("chapters", Json::Uint(playlist.chapters.len() as u64)),
                ("angles", Json::Uint(playlist.angle_count as u64)),
                ("hidden", Json::Bool(playlist.has_hidden_tracks)),
                ("looping", Json::Bool(playlist.has_loops)),
                ("clips", clips_json(disc, playlist)),
                ("streams", streams_json(playlist)),
            ])
        })
        .collect();

    Json::Arr(playlists)
}

fn clips_json(disc: &Disc, playlist: &bdinfo_core::mpls::Playlist) -> Json {
    let mut base_index = 0usize;
    let clips = playlist
        .clips
        .iter()
        .map(|clip| {
            // FormMain numbers only the base-view clips; an angle's clips share
            // the number of the base clip they belong to.
            if clip.angle_index == 0 {
                base_index += 1;
            }
            let estimated = if disc.settings.enable_ssif && clip.interleaved_file_size > 0 {
                clip.interleaved_file_size
            } else {
                clip.file_size
            };

            Json::obj(vec![
                (
                    "name",
                    Json::str(clip.display_name(disc.settings.enable_ssif)),
                ),
                ("angle", Json::Uint(clip.angle_index as u64)),
                ("index", Json::Uint(base_index as u64)),
                ("length", Json::Float(clip.length)),
                ("estimated", Json::Uint(estimated)),
                ("measured", Json::Uint(clip.packet_size())),
            ])
        })
        .collect();
    Json::Arr(clips)
}

fn streams_json(playlist: &bdinfo_core::mpls::Playlist) -> Json {
    let streams = playlist
        .sorted_streams
        .iter()
        .map(|stream| {
            let mut codec = stream.codec_name();
            if stream.angle_index > 0 {
                codec.push_str(&format!(" ({})", stream.angle_index));
            }
            if stream.is_hidden {
                codec = format!("* {codec}");
            }
            let bit_rate = if stream.angle_index > 0 {
                stream.active_bit_rate
            } else {
                stream.bit_rate
            };

            Json::obj(vec![
                ("codec", Json::str(codec)),
                ("language", Json::str(stream.language_name())),
                ("bitRate", Json::Int(bit_rate)),
                ("description", Json::str(stream.description())),
                ("hidden", Json::Bool(stream.is_hidden)),
                ("angle", Json::Uint(stream.angle_index as u64)),
            ])
        })
        .collect();
    Json::Arr(streams)
}

fn settings_json(settings: &Settings) -> Json {
    Json::obj(vec![
        ("filterShort", Json::Bool(settings.filter_short_playlists)),
        (
            "minLength",
            Json::Float(settings.filter_short_playlists_value),
        ),
        (
            "filterLooping",
            Json::Bool(settings.filter_looping_playlists),
        ),
        ("enableSsif", Json::Bool(settings.enable_ssif)),
        ("extended", Json::Bool(settings.extended_stream_diagnostics)),
        ("keepOrder", Json::Bool(settings.keep_stream_order)),
    ])
}

fn prefs_json(prefs: &Prefs) -> Json {
    Json::obj(vec![
        ("diagnostics", Json::Bool(prefs.generate_diagnostics)),
        ("summary", Json::Bool(prefs.generate_summary)),
        ("showChapterCount", Json::Bool(prefs.show_chapter_count)),
        ("humanSizes", Json::Bool(prefs.human_sizes)),
    ])
}

fn job_json(job: &Job) -> Json {
    match job {
        Job::Idle => Json::obj(vec![("state", Json::str("idle"))]),
        Job::Running(running) => Json::obj(vec![
            ("state", Json::str("running")),
            (
                "pass",
                Json::str(match running.pass {
                    ScanPass::Quick => "quick",
                    ScanPass::Full => "full",
                }),
            ),
            ("file", Json::str(running.file.clone())),
            ("fileIndex", Json::Uint(running.file_index as u64)),
            ("fileCount", Json::Uint(running.file_count as u64)),
            ("bytesDone", Json::Uint(running.bytes_done)),
            ("bytesTotal", Json::Uint(running.bytes_total)),
            (
                "elapsedMs",
                Json::Uint(
                    u64::try_from(running.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                ),
            ),
        ]),
        Job::Done { elapsed_ms } => Json::obj(vec![
            ("state", Json::str("done")),
            ("elapsedMs", Json::Uint(*elapsed_ms)),
        ]),
        Job::Cancelled { elapsed_ms } => Json::obj(vec![
            ("state", Json::str("cancelled")),
            ("elapsedMs", Json::Uint(*elapsed_ms)),
        ]),
    }
}

/// A directory listing for the folder chooser.
///
/// # Errors
///
/// Returns a message when the directory cannot be read.
pub fn browse(path: Option<&str>) -> Result<Json, String> {
    let roots = roots();
    let requested = path
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| roots.first().cloned())
        .unwrap_or_else(|| PathBuf::from("/"));

    // Tolerate being pointed at a file or at something that vanished.
    let mut current = requested;
    if current.is_file() {
        if let Some(parent) = current.parent() {
            current = parent.to_path_buf();
        }
    }
    if !current.is_dir() {
        current = roots.first().cloned().unwrap_or_else(|| PathBuf::from("/"));
    }

    let mut entries: Vec<(String, String, PathBuf, bool)> = Vec::new();
    if let Ok(reader) = fs::read_dir(&current) {
        for entry in reader.flatten() {
            let entry_path = entry.path();
            let is_image = entry_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"));
            if !entry_path.is_dir() && !is_image {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || is_system_dir(&name) {
                continue;
            }
            entries.push((name.to_lowercase(), name, entry_path, is_image));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let parent = current.parent().map(Path::to_path_buf);
    let is_disc = current.join("BDMV").is_dir();

    Ok(Json::obj(vec![
        ("path", Json::str(current.display().to_string())),
        (
            "parent",
            Json::opt_str(parent.as_ref().and_then(|p| p.to_str())),
        ),
        ("isDisc", Json::Bool(is_disc)),
        (
            "roots",
            Json::Arr(
                roots
                    .iter()
                    .filter_map(|root| root.to_str().map(Json::str))
                    .collect(),
            ),
        ),
        (
            "entries",
            Json::Arr(
                entries
                    .into_iter()
                    .map(|(_, name, entry_path, is_image)| {
                        Json::obj(vec![
                            ("name", Json::str(name)),
                            ("path", Json::str(entry_path.display().to_string())),
                            ("isDisc", Json::Bool(entry_path.join("BDMV").is_dir())),
                            ("isImage", Json::Bool(is_image)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ]))
}

/// Directories offered as starting points in the chooser.
fn roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        (b'A'..=b'Z')
            .map(|letter| PathBuf::from(format!("{}:\\", letter as char)))
            .filter(|path| path.exists())
            .collect()
    } else {
        let mut roots = vec![PathBuf::from("/")];
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            if home != Path::new("/") {
                roots.push(home);
            }
        }
        roots
    }
}

/// Names Windows keeps for its own use; walking into them is never useful.
fn is_system_dir(name: &str) -> bool {
    let lower = name.to_lowercase();
    matches!(
        lower.as_str(),
        "$recycle.bin"
            | "system volume information"
            | "recovery"
            | "perflogs"
            | "config.msi"
            | "documents and settings"
    )
}
