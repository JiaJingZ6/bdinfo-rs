//! `bdinfo` — the command-line front end the C# project never had.
//!
//! The GUI performs the scan in two passes and writes the report into a text
//! box; this binary drives the same [`Disc`] pipeline and prints to stdout, so
//! the output can be diffed against a saved `.txt` report or piped into `jq`.
//!
//! ```text
//! bdinfo "D:\Discs\Some Movie"            # print the report
//! bdinfo "D:\Discs\Some Movie" --json     # machine-readable summary
//! bdinfo "D:\Discs\Some Movie" --list     # playlist overview only
//! bdinfo "D:\Discs\Some Movie" --playlist 00000
//! ```
//!
//! `--no-scan` skips the stream passes entirely, which is enough to inspect the
//! structure, playlist geometry and chapter marks of a disc without reading a
//! single `.m2ts` byte.
//!
//! `--playlist` is resolved *before* the scan, so only the stream files that
//! playlist references are read. On a UHD disc whose main feature is most of the
//! payload the saving is modest; on a disc with hours of extras it turns a
//! full-disc read into a few seconds.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use bdinfo_core::disc::Disc;
use bdinfo_core::report::{self, ReportOptions};
use bdinfo_core::settings::Settings;
use bdinfo_core::stream::Stream;

/// Parsed command line.
#[derive(Debug)]
struct Options {
    path: PathBuf,
    json: bool,
    list: bool,
    no_scan: bool,
    playlist: Option<String>,
    no_diagnostics: bool,
    no_summary: bool,
    min_length: Option<f64>,
    all_playlists: bool,
}

impl Options {
    fn settings(&self) -> Settings {
        let mut settings = Settings::default();
        if self.all_playlists {
            settings.filter_short_playlists = false;
            settings.filter_looping_playlists = false;
        }
        if let Some(min_length) = self.min_length {
            settings.filter_short_playlists = true;
            settings.filter_short_playlists_value = min_length;
        }
        settings
    }
}

fn main() -> ExitCode {
    let options = match parse_args() {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("bdinfo: {message}\n");
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };

    let mut disc = match Disc::open(&options.path) {
        Ok(disc) => disc,
        Err(err) => {
            eprintln!("bdinfo: {err}");
            return ExitCode::FAILURE;
        }
    };

    disc.settings = options.settings();

    // Resolve `--playlist` before scanning: the name decides which stream files
    // the passes touch, and an unknown name should fail before any I/O.
    let selected = match &options.playlist {
        Some(wanted) => {
            let name = normalise_playlist_name(wanted);
            if !disc.playlists.contains_key(&name) {
                eprintln!("bdinfo: playlist {name} not found");
                return ExitCode::FAILURE;
            }
            vec![name]
        }
        None => Vec::new(),
    };

    if !options.no_scan {
        if selected.is_empty() {
            disc.scan();
        } else {
            disc.scan_selected(&selected);
        }
    } else {
        // The original's structural pass still merges each reference clip, so
        // playlists are reportable even when no `.m2ts` bytes are read.
        disc.initialise_playlists();
    }

    if !selected.is_empty() {
        // Restrict the listings and the report to the playlist that was asked
        // for. The disc keeps the rest so disc-wide flags stay accurate.
        disc.selected_playlists = Some(selected.into_iter().collect());
    }

    if options.list {
        print_list(&disc);
        return ExitCode::SUCCESS;
    }

    if options.json {
        print!("{}", to_json(&disc));
    } else {
        let report_options = ReportOptions {
            stream_diagnostics: !options.no_diagnostics,
            text_summary: !options.no_summary,
        };
        print!("{}", report::generate(&disc, report_options));
    }

    for warning in &disc.warnings {
        eprintln!("warning: {warning}");
    }

    ExitCode::SUCCESS
}

/// `--help` text.
const USAGE: &str = "\
USAGE:
    bdinfo <disc-path> [OPTIONS]

ARGS:
    <disc-path>    A directory containing BDMV, a path inside one, or a
                   UDF/Blu-ray .iso image.

OPTIONS:
    --json                 Print a JSON summary instead of the text report
    --list                 List the playlists with their lengths and sizes
    --playlist <NAME>      Report only this playlist, e.g. 00001.MPLS.
                           Only the stream files it uses are scanned, so this
                           is the fast way to inspect one feature.
    --no-scan              Parse the structure only; skip the stream passes
    --no-diagnostics       Omit the STREAM DIAGNOSTICS table
    --no-summary           Omit the QUICK SUMMARY block
    --min-length <SECONDS> Shortest playlist to include (default 20)
    --all-playlists        Include every playlist, however short or looping
    -h, --help             Show this help

EXIT STATUS:
    0 on success, 1 when the disc cannot be opened or a playlist is missing.";

/// Parse `std::env::args()`; `Ok(None)` means help was requested.
fn parse_args() -> Result<Option<Options>, String> {
    let mut args = std::env::args().skip(1);
    let mut path: Option<PathBuf> = None;

    let mut json = false;
    let mut list = false;
    let mut no_scan = false;
    let mut playlist = None;
    let mut no_diagnostics = false;
    let mut no_summary = false;
    let mut min_length = None;
    let mut all_playlists = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--json" => json = true,
            "--list" => list = true,
            "--no-scan" => no_scan = true,
            "--no-diagnostics" => no_diagnostics = true,
            "--no-summary" => no_summary = true,
            "--all-playlists" => all_playlists = true,
            "--playlist" => {
                playlist = Some(
                    args.next()
                        .ok_or_else(|| "--playlist needs a name".to_string())?,
                );
            }
            "--min-length" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--min-length needs a number of seconds".to_string())?;
                min_length = Some(
                    value
                        .parse::<f64>()
                        .map_err(|_| format!("{value} is not a number"))?,
                );
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => {
                if path.is_some() {
                    return Err("only one disc path may be given".to_string());
                }
                path = Some(PathBuf::from(other));
            }
        }
    }

    let path = path.ok_or_else(|| "no disc path given".to_string())?;

    Ok(Some(Options {
        path,
        json,
        list,
        no_scan,
        playlist,
        no_diagnostics,
        no_summary,
        min_length,
        all_playlists,
    }))
}

/// `--list`: one line per playlist, in file-name order.
fn print_list(disc: &Disc) {
    println!(
        "{:<16} {:>12} {:>16} {:>12}",
        "PLAYLIST", "LENGTH", "SIZE", "BITRATE"
    );
    for playlist in disc
        .playlists
        .values()
        .filter(|p| disc.is_selected(&p.name))
    {
        println!(
            "{:<16} {:>12} {:>16} {:>12}",
            playlist.name,
            format!("{:.3}s", playlist.total_length()),
            playlist.total_size(),
            format!("{:.2} Mbps", playlist.total_bit_rate() as f64 / 1_000_000.0),
        );
    }
}

/// Accept `00004`, `00004.mpls`, `00004.MPLS` and full paths to any of those,
/// and return the upper-cased file name the playlist map is keyed by.
fn normalise_playlist_name(raw: &str) -> String {
    let name = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim()
        .to_uppercase();

    if name.contains('.') {
        name
    } else {
        format!("{name}.MPLS")
    }
}

/// `--json`: a dependency-free summary of the disc and each playlist.
fn to_json(disc: &Disc) -> String {
    let mut out = String::new();
    out.push_str("{\n  \"disc\": {");

    let _ = write!(
        out,
        "\n    \"label\": {}, \n    \"title\": {}, \n    \"size\": {}, \n    \"protection\": {},",
        json_string(&disc.volume_label),
        disc.disc_title
            .as_deref()
            .map_or_else(|| "null".to_string(), json_string),
        disc.size,
        json_string(protection(disc))
    );
    let _ = write!(
        out,
        "\n    \"is_uhd\": {}, \n    \"is_3d\": {}, \n    \"is_50hz\": {}, \n    \"is_bd_java\": {},",
        disc.is_uhd, disc.is_3d, disc.is_50hz, disc.is_bd_java
    );
    let _ = write!(
        out,
        "\n    \"is_bd_plus\": {}, \n    \"is_dbox\": {}, \n    \"is_psp\": {}, \n    \"playlists\": {}, \n    \"stream_files\": {}",
        disc.is_bd_plus,
        disc.is_dbox,
        disc.is_psp,
        disc.playlists.len(),
        disc.stream_files.len()
    );
    out.push_str("\n  },\n  \"playlists\": [");

    let mut first_playlist = true;
    for playlist in disc.reportable_playlists() {
        if !first_playlist {
            out.push(',');
        }
        first_playlist = false;

        let _ = write!(
            out,
            "\n    {{\n      \"name\": {}, \n      \"length_seconds\": {:.3}, \n      \"size_bytes\": {}, \n      \"total_bitrate\": {},",
            json_string(&playlist.name),
            playlist.total_length(),
            playlist.total_size(),
            playlist.total_bit_rate()
        );

        let _ = write!(
            out,
            "\n      \"angles\": {}, \n      \"chapters\": {}, \n      \"hidden_streams\": {},",
            playlist.angle_count,
            playlist.chapters.len(),
            playlist.has_hidden_tracks
        );

        out.push_str("\n      \"clips\": [");
        let mut first = true;
        for clip in &playlist.clips {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(
                out,
                "\n        {{\"name\": {}, \"angle\": {}, \"time_in\": {:.3}, \"length\": {:.3}, \"size\": {}, \"bitrate\": {}}}",
                json_string(&clip.display_name(disc.settings.enable_ssif)),
                clip.angle_index,
                clip.time_in,
                clip.length,
                clip.packet_size(),
                clip.packet_bit_rate()
            );
        }
        // No trailing comma: the stream groups below are optional, and an empty
        // `by_kind` (which is what `--no-scan` leaves, since the groups are
        // filled by `Playlist::initialize`) would leave the object malformed.
        out.push_str("\n      ]");

        // Group streams by kind so consumers do not have to re-sort.
        let mut by_kind: BTreeMap<&str, Vec<&Stream>> = BTreeMap::new();
        for stream in &playlist.sorted_streams {
            let kind = if stream.stream_type.is_video() {
                "video"
            } else if stream.stream_type.is_audio() {
                "audio"
            } else if stream.stream_type.is_graphics() {
                "subtitles"
            } else if stream.stream_type.is_text() {
                "text"
            } else {
                "other"
            };
            by_kind.entry(kind).or_default().push(stream);
        }

        for (kind, streams) in &by_kind {
            out.push(',');
            let _ = write!(out, "\n      \"{kind}\": [");
            let mut first_stream = true;
            for stream in streams {
                if !first_stream {
                    out.push(',');
                }
                first_stream = false;
                let _ = write!(
                    out,
                    "\n        {{\"pid\": {}, \"type\": {}, \"codec\": {}, \"language\": {}, \"bitrate\": {}, \"description\": {}, \"hidden\": {}, \"angle\": {}}}",
                    stream.pid,
                    json_string(&format!("0x{:02X}", stream.stream_type as u8)),
                    json_string(&stream.codec_name()),
                    json_string(stream.language_name()),
                    stream.bit_rate,
                    json_string(&stream.description()),
                    stream.is_hidden,
                    stream.angle_index
                );
            }
            out.push(']');
        }

        out.push_str("\n    }");
    }

    out.push_str("\n  ],\n  \"warnings\": [");
    let mut first_warning = true;
    for warning in &disc.warnings {
        if !first_warning {
            out.push(',');
        }
        first_warning = false;
        let _ = write!(out, "\n    {}", json_string(warning));
    }
    out.push_str("\n  ]\n}\n");

    out
}

/// The `Protection:` value, shared with the text report.
fn protection(disc: &Disc) -> &'static str {
    if disc.is_bd_plus {
        "BD+"
    } else if disc.is_uhd {
        "AACS2"
    } else {
        "AACS"
    }
}

/// Quote and escape a string for JSON.
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}
