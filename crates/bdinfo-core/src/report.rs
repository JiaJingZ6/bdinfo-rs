//! Port of the report generator in `BDInfoGUI/FormReport.cs`.
//!
//! The output is the plain-text report people paste into forum threads, so every
//! column width, separator and oddity is reproduced: `{value,-16}` becomes
//! `format!("{:<16}")`, `{value:N0}` becomes a thousands-separated integer, and
//! `TimeSpan`'s `hh\:mm\:ss\.fff` becomes [`format_hms_ms`].
//!
//! # Rounding
//!
//! .NET's `Math.Round` rounds half to even, and so does this port
//! (`f64::round_ties_even`). The `:F2` format specifiers are left to Rust's
//! formatter, which only differs from .NET on exact decimal midpoints.

use std::collections::VecDeque;
use std::fmt::Write as _;

use crate::demux::StreamDiagnostic;
use crate::disc::Disc;
use crate::settings::Settings;
use crate::stream::{Stream, StreamType};

/// Version string printed on the `BDInfo:` line.
///
/// The C# build appends `b` for `#if DEBUG || BETA`; this source tree is the
/// `0.8.0.1b` beta, so the suffix is always present here.
pub const BDINFO_VERSION: &str = "0.8.0.1b";

/// Which optional sections the report includes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportOptions {
    /// Include the `STREAM DIAGNOSTICS` table (`BDInfoGuiSettings`).
    pub stream_diagnostics: bool,
    /// Include the `QUICK SUMMARY` block (`BDInfoGuiSettings`).
    pub text_summary: bool,
}

impl Default for ReportOptions {
    fn default() -> Self {
        Self {
            stream_diagnostics: true,
            text_summary: true,
        }
    }
}

/// Render the whole report for every reportable playlist on `disc`.
#[must_use]
pub fn generate(disc: &Disc, options: ReportOptions) -> String {
    let mut report = String::new();

    if let Some(title) = &disc.disc_title {
        let _ = write!(report, "{}\r\n", field("Disc Title:", 16) + title);
    }
    let _ = write!(
        report,
        "{}\r\n",
        field("Disc Label:", 16) + &disc.volume_label
    );
    let _ = write!(
        report,
        "{}\r\n",
        field("Disc Size:", 16) + &format!("{} bytes", thousands(disc.size))
    );
    let _ = write!(
        report,
        "{}\r\n",
        field("Protection:", 16) + protection(disc)
    );

    let disc_extras = extras(disc);
    if !disc_extras.is_empty() {
        let _ = write!(
            report,
            "{}\r\n",
            field("Extras:", 16) + &disc_extras.join(", ")
        );
    }
    let _ = write!(report, "{}\r\n", field("BDInfo:", 16) + BDINFO_VERSION);

    report.push_str("\r\n");
    let _ = write!(report, "{}\r\n", field("Notes:", 16));
    report.push_str("\r\n");
    report.push_str("BDINFO HOME:\r\n");
    report.push_str("  Cinema Squid (old)\r\n");
    report.push_str("    http://www.cinemasquid.com/blu-ray/tools/bdinfo\r\n");
    report.push_str("  UniqProject GitHub (new)\r\n");
    report.push_str("    https://github.com/UniqProject/BDInfo\r\n");
    report.push_str("\r\n");
    report.push_str("INCLUDES FORUMS REPORT FOR:\r\n");
    report.push_str("  AVS Forum Blu-ray Audio and Video Specifications Thread\r\n");
    report.push_str("    http://www.avsforum.com/avs-vb/showthread.php?t=1155731\r\n");
    report.push_str("\r\n");

    if !disc.warnings.is_empty() {
        report.push_str("WARNING: File errors were encountered during scan:\r\n");
        for warning in &disc.warnings {
            let _ = write!(report, "\r\n{warning}\r\n");
        }
    }

    for playlist in disc.ordered_playlists() {
        generate_playlist(&mut report, disc, playlist, &disc.settings, options);
    }

    report
}

/// Render one playlist's section, appending to `report`.
fn generate_playlist(
    report: &mut String,
    disc: &Disc,
    playlist: &crate::mpls::Playlist,
    settings: &Settings,
    options: ReportOptions,
) {
    let mut summary = String::new();

    let title = &playlist.name;
    let disc_size = thousands(disc.size);

    let total_length = playlist.total_length();
    let total_length_span = format_hms_ms(total_length);
    let total_length_short = format_hms(total_length);

    let total_size = thousands(playlist.total_size());
    let total_bitrate = format!("{:.2}", mbps(playlist.total_bit_rate() as f64));

    let total_angle_length = format_hms_ms(playlist.total_angle_length());
    let total_angle_size = thousands(playlist.total_angle_size());
    let total_angle_bitrate = format!("{:.2}", mbps(playlist.total_angle_bit_rate() as f64));

    // Per-angle sizes, lengths and bitrates. The original's `AngleClips` group
    // for angle N holds the base-view clips plus angle N's own clips: the first
    // supplies the "all angles" size, the second the angle-only numbers.
    let mut angle_lengths = Vec::new();
    let mut angle_sizes = Vec::new();
    let mut angle_bitrates = Vec::new();
    let mut angle_total_sizes = Vec::new();
    let mut angle_total_bitrates = Vec::new();
    for angle_index in 0..playlist.angle_count {
        let mut angle_length = 0.0f64;
        let mut angle_size: u64 = 0;
        let mut angle_total_size: u64 = 0;

        for clip in &playlist.clips {
            if clip.angle_index == 0 || clip.angle_index == angle_index + 1 {
                angle_total_size += clip.packet_size();
            }
            if clip.angle_index == angle_index + 1 {
                angle_size += clip.packet_size();
                angle_length += clip.length;
            }
        }

        angle_sizes.push(thousands(angle_size));
        angle_lengths.push(format_hms_ms(angle_length));
        angle_total_sizes.push(thousands(angle_total_size));

        let angle_bitrate = if angle_length > 0.0 {
            round_ties(angle_size as f64 * 8.0 / angle_length / 10000.0) / 100.0
        } else {
            0.0
        };
        angle_bitrates.push(format!("{angle_bitrate:.2} kbps"));

        // Faithful: the per-angle total is divided by the *base-view* length and
        // still labelled " kbps", which the report row then follows with "Mbps".
        let angle_total_bitrate = if total_length > 0.0 {
            round_ties(angle_total_size as f64 * 8.0 / total_length / 10000.0) / 100.0
        } else {
            0.0
        };
        angle_total_bitrates.push(format!("{angle_total_bitrate:.2} kbps"));
    }

    let mut video_codec = String::new();
    let mut video_bitrate = String::new();
    if let Some(video) = playlist
        .streams
        .values()
        .find(|stream| stream.stream_type.is_video())
    {
        video_codec = video.codec_alt_name().to_string();
        video_bitrate = format!("{:.2}", mbps(video.bit_rate as f64));
    }

    let (audio1, _language_code1, audio2) = summary_audio(playlist);

    report.push_str("\r\n");
    report.push_str("\"********************\\\r\n");
    let _ = write!(report, "PLAYLIST: {title}\r\n");
    report.push_str("\"********************\\\r\n");
    report.push_str("\r\n");
    report.push_str("<--- BEGIN FORUMS PASTE --->\r\n");
    report.push_str("[code]\r\n");
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}{}{}\r\n",
        field(" ", 64),
        field(" ", 8),
        field(" ", 8),
        field(" ", 16),
        field(" ", 18),
        field("Total", 13),
        field("Video", 13),
        field(" ", 42),
        field(" ", 25)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}{}{}\r\n",
        field("Title", 64),
        field("Codec", 8),
        field("Length", 8),
        field("Movie Size", 16),
        field("Disc Size", 18),
        field("Bitrate", 13),
        field("Bitrate", 13),
        field("Main Audio Track", 42),
        field("Secondary Audio Track", 25)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}{}{}\r\n",
        field("-----", 64),
        field("------", 8),
        field("-------", 8),
        field("--------------", 16),
        field("----------------", 18),
        field("-----------", 13),
        field("-----------", 13),
        field("------------------", 42),
        field("---------------------", 25)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}{}{}\r\n",
        field(title, 64),
        field(&video_codec, 8),
        field(&total_length_short, 8),
        field(&total_size, 16),
        field(&disc_size, 18),
        field(&format!("{total_bitrate} Mbps"), 13),
        field(&format!("{video_bitrate} Mbps"), 13),
        field(&audio1, 42),
        field(&audio2, 25)
    );
    report.push_str("[/code]\r\n");
    report.push_str("\r\n");
    report.push_str("[code]\r\n");
    report.push_str("DISC INFO:\r\n");

    if let Some(disc_title) = &disc.disc_title {
        let _ = write!(report, "{}\r\n", field("Disc Title:", 16) + disc_title);
    }
    let _ = write!(
        report,
        "{}\r\n",
        field("Disc Label:", 16) + &disc.volume_label
    );
    let _ = write!(
        report,
        "{}\r\n",
        field("Disc Size:", 16) + &format!("{} bytes", thousands(disc.size))
    );
    let _ = write!(
        report,
        "{}\r\n",
        field("Protection:", 16) + protection(disc)
    );

    let disc_extras = extras(disc);
    if !disc_extras.is_empty() {
        let _ = write!(
            report,
            "{}\r\n",
            field("Extras:", 16) + &disc_extras.join(", ")
        );
    }
    let _ = write!(report, "{}\r\n", field("BDInfo:", 16) + BDINFO_VERSION);

    report.push_str("\r\nPLAYLIST REPORT:\r\n\r\n");
    let _ = write!(report, "{}\r\n", field("Name:", 16) + title);
    let _ = write!(
        report,
        "{}\r\n",
        field("Length:", 16) + &format!("{total_length_span} (h:m:s.ms)")
    );
    let _ = write!(
        report,
        "{}\r\n",
        field("Size:", 16) + &format!("{total_size} bytes")
    );
    let _ = write!(
        report,
        "{}\r\n",
        field("Total Bitrate:", 16) + &format!("{total_bitrate} Mbps")
    );

    if playlist.angle_count > 0 {
        for angle_index in 0..playlist.angle_count {
            let number = angle_index + 1;
            let _ = write!(
                report,
                "{}{} (h:mm:ss.ms) / {} (h:mm:ss.ms)\r\n",
                field(&format!("Angle {number} Length:"), 24),
                angle_lengths[angle_index],
                total_length_span
            );
            let _ = write!(
                report,
                "{}{} bytes / {} bytes\r\n",
                field(&format!("Angle {number} Size:"), 24),
                angle_sizes[angle_index],
                angle_total_sizes[angle_index]
            );
            let _ = write!(
                report,
                "{}{} Mbps / {} Mbps",
                field(&format!("Angle {number} Total Bitrate:"), 24),
                angle_bitrates[angle_index],
                angle_total_bitrates[angle_index]
            );
        }

        let _ = write!(
            report,
            "\r\n{}{} (h:m:s.ms)\r\n",
            field("All Angles Length:", 24),
            total_angle_length
        );
        let _ = write!(
            report,
            "{}{} bytes\r\n",
            field("All Angles Size:", 24),
            total_angle_size
        );
        let _ = write!(
            report,
            "{}{} Mbps\r\n",
            field("All Angles Bitrate:", 24),
            total_angle_bitrate
        );
    }

    if let Some(disc_title) = &disc.disc_title {
        let _ = write!(summary, "{}\r\n", field("Disc Title:", 16) + disc_title);
    }
    let _ = write!(
        summary,
        "{}\r\n",
        field("Disc Label:", 16) + &disc.volume_label
    );
    let _ = write!(
        summary,
        "{}\r\n",
        field("Disc Size:", 16) + &format!("{} bytes", thousands(disc.size))
    );
    let _ = write!(
        summary,
        "{}\r\n",
        field("Protection:", 16) + protection(disc)
    );
    let _ = write!(summary, "{}\r\n", field("Playlist:", 16) + title);
    let _ = write!(
        summary,
        "{}\r\n",
        field("Size:", 16) + &format!("{total_size} bytes")
    );
    let _ = write!(summary, "{}\r\n", field("Length:", 16) + &total_length_span);
    let _ = write!(
        summary,
        "{}\r\n",
        field("Total Bitrate:", 16) + &format!("{total_bitrate} Mbps")
    );

    if playlist.has_hidden_tracks {
        report.push_str("\r\n(*) Indicates included stream hidden by this playlist.\r\n");
    }

    let has_video = playlist
        .sorted_streams
        .iter()
        .any(|stream| stream.stream_type.is_video());
    if has_video {
        report.push_str("\r\nVIDEO:\r\n\r\n");
        let _ = write!(
            report,
            "{}{}{}\r\n",
            field("Codec", 24),
            field("Bitrate", 20),
            field("Description", 16)
        );
        let _ = write!(
            report,
            "{}{}{}\r\n",
            field("---------------", 24),
            field("-------------", 20),
            field("-----------", 16)
        );

        for stream in &playlist.sorted_streams {
            if !stream.stream_type.is_video() {
                continue;
            }

            let mut stream_name = stream.codec_name();
            if stream.angle_index > 0 {
                let _ = write!(stream_name, " ({})", stream.angle_index);
            }

            let mut stream_bitrate =
                thousands_int(round_ties(stream.bit_rate as f64 / 1000.0) as i64);
            if stream.angle_index > 0 {
                let _ = write!(
                    stream_bitrate,
                    " ({})",
                    round_ties(stream.active_bit_rate as f64 / 1000.0) as i64
                );
            }
            stream_bitrate.push_str(" kbps");

            let prefix = if stream.is_hidden { "* " } else { "" };
            let _ = write!(
                report,
                "{}{}{}\r\n",
                field(&(prefix.to_string() + &stream_name), 24),
                field(&stream_bitrate, 20),
                field(&stream.description(), 16)
            );

            let _ = write!(
                summary,
                "{}{} / {} / {}\r\n",
                field(&(prefix.to_string() + "Video:"), 16),
                stream_name,
                stream_bitrate,
                stream.description()
            );
        }
    }

    let has_audio = playlist
        .sorted_streams
        .iter()
        .any(|stream| stream.stream_type.is_audio());
    if has_audio {
        report.push_str("\r\nAUDIO:\r\n\r\n");
        let _ = write!(
            report,
            "{}{}{}{}\r\n",
            field("Codec", 32),
            field("Language", 16),
            field("Bitrate", 16),
            field("Description", 16)
        );
        let _ = write!(
            report,
            "{}{}{}{}\r\n",
            field("---------------", 32),
            field("-------------", 16),
            field("-------------", 16),
            field("-----------", 16)
        );

        for stream in &playlist.sorted_streams {
            if !stream.stream_type.is_audio() {
                continue;
            }

            let kbps = round_ties(stream.bit_rate as f64 / 1000.0) as i64;
            let stream_bitrate = format!("{kbps:>5} kbps");
            let prefix = if stream.is_hidden { "* " } else { "" };

            let _ = write!(
                report,
                "{}{}{}{}\r\n",
                field(&(prefix.to_string() + &stream.codec_name()), 32),
                field(stream.language_name(), 16),
                field(&stream_bitrate, 16),
                field(&stream.description(), 16)
            );

            let _ = write!(
                summary,
                "{}{} / {} / {}\r\n",
                field(&(prefix.to_string() + "Audio:"), 16),
                stream.language_name(),
                stream.codec_name(),
                stream.description()
            );
        }
    }

    let has_graphics = playlist
        .sorted_streams
        .iter()
        .any(|stream| stream.stream_type.is_graphics());
    if has_graphics {
        report.push_str("\r\nSUBTITLES:\r\n\r\n");
        let _ = write!(
            report,
            "{}{}{}{}\r\n",
            field("Codec", 32),
            field("Language", 16),
            field("Bitrate", 16),
            field("Description", 16)
        );
        let _ = write!(
            report,
            "{}{}{}{}\r\n",
            field("---------------", 32),
            field("-------------", 16),
            field("-------------", 16),
            field("-----------", 16)
        );

        for stream in &playlist.sorted_streams {
            if !stream.stream_type.is_graphics() {
                continue;
            }

            let stream_bitrate = format!("{:5.2} kbps", stream.bit_rate as f64 / 1000.0);
            let prefix = if stream.is_hidden { "* " } else { "" };

            let _ = write!(
                report,
                "{}{}{}{}\r\n",
                field(&(prefix.to_string() + &stream.codec_name()), 32),
                field(stream.language_name(), 16),
                field(&stream_bitrate, 16),
                field(&stream.description(), 16)
            );

            let _ = write!(
                summary,
                "{}{} / {}\r\n",
                field(&(prefix.to_string() + "Subtitle:"), 16),
                stream.language_name(),
                stream_bitrate.trim()
            );
        }
    }

    let has_text = playlist
        .sorted_streams
        .iter()
        .any(|stream| stream.stream_type.is_text());
    if has_text {
        report.push_str("\r\nTEXT:\r\n\r\n");
        let _ = write!(
            report,
            "{}{}{}{}\r\n",
            field("Codec", 32),
            field("Language", 16),
            field("Bitrate", 16),
            field("Description", 16)
        );
        let _ = write!(
            report,
            "{}{}{}{}\r\n",
            field("---------------", 32),
            field("-------------", 16),
            field("-------------", 16),
            field("-----------", 16)
        );

        for stream in &playlist.sorted_streams {
            if !stream.stream_type.is_text() {
                continue;
            }

            let stream_bitrate = format!("{:5.2} kbps", stream.bit_rate as f64 / 1000.0);
            let prefix = if stream.is_hidden { "* " } else { "" };

            // TEXT rows have no QUICK SUMMARY counterpart in the original.
            let _ = write!(
                report,
                "{}{}{}{}\r\n",
                field(&(prefix.to_string() + &stream.codec_name()), 32),
                field(stream.language_name(), 16),
                field(&stream_bitrate, 16),
                field(&stream.description(), 16)
            );
        }
    }

    report.push_str("\r\nFILES:\r\n\r\n");
    let _ = write!(
        report,
        "{}{}{}{}{}\r\n",
        field("Name", 16),
        field("Time In", 16),
        field("Length", 16),
        field("Size", 16),
        field("Total Bitrate", 16)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}\r\n",
        field("---------------", 16),
        field("-------------", 16),
        field("-------------", 16),
        field("-------------", 16),
        field("-------------", 16)
    );

    for clip in &playlist.clips {
        let mut clip_name = clip.display_name(settings.enable_ssif);
        if clip.angle_index > 0 {
            let _ = write!(clip_name, " ({})", clip.angle_index);
        }

        let clip_size = thousands(clip.packet_size());
        let clip_time_in = format_hms_ms_short_hour(clip.relative_time_in);
        let clip_length = format_hms_ms_short_hour(clip.length);
        let clip_bitrate = format!(
            "{:>6} kbps",
            thousands_int(round_ties(clip.packet_bit_rate() as f64 / 1000.0) as i64)
        );

        let _ = write!(
            report,
            "{}{}{}{}{}\r\n",
            field(&clip_name, 16),
            field(&clip_time_in, 16),
            field(&clip_length, 16),
            field(&clip_size, 16),
            field(&clip_bitrate, 16)
        );
    }

    report.push_str("\r\nCHAPTERS:\r\n\r\n");
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}",
        field("Number", 16),
        field("Time In", 16),
        field("Length", 16),
        field("Avg Video Rate", 16),
        field("Max 1-Sec Rate", 16),
        field("Max 1-Sec Time", 16),
        field("Max 5-Sec Rate", 16)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}\r\n",
        field("Max 5-Sec Time", 16),
        field("Max 10Sec Rate", 16),
        field("Max 10Sec Time", 16),
        field("Avg Frame Size", 16),
        field("Max Frame Size", 16),
        field("Max Frame Time", 16)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}",
        field("------", 16),
        field("-------------", 16),
        field("-------------", 16),
        field("--------------", 16),
        field("--------------", 16),
        field("--------------", 16),
        field("--------------", 16)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}\r\n",
        field("--------------", 16),
        field("--------------", 16),
        field("--------------", 16),
        field("--------------", 16),
        field("--------------", 16),
        field("--------------", 16)
    );

    chapters(report, disc, playlist);

    if options.stream_diagnostics {
        stream_diagnostics(report, disc, playlist);
    }

    report.push_str("\r\n[/code]\r\n<---- END FORUMS PASTE ---->\r\n\r\n");

    if options.text_summary {
        report.push_str("QUICK SUMMARY:\r\n\r\n");
        let _ = write!(report, "{summary}\r\n");
    }
}

/// Port of the chapter table, including the four sliding bitrate windows.
fn chapters(report: &mut String, disc: &Disc, playlist: &crate::mpls::Playlist) {
    if playlist.chapters.is_empty() {
        return;
    }

    let Some(video) = playlist
        .streams
        .values()
        .find(|stream| stream.stream_type.is_video())
    else {
        return;
    };
    let diag_pid = video.pid;

    let mut window1 = Window::new(1.0);
    let mut window5 = Window::new(5.0);
    let mut window10 = Window::new(10.0);

    let mut chapter_position = 0.0f64;
    let mut chapter_bits = 0.0f64;
    let mut chapter_frame_count: i64 = 0;
    let mut chapter_max_frame_size = 0.0f64;
    let mut chapter_max_frame_location = 0.0f64;

    let mut chapter_index = 0usize;
    let mut clip_index = 0usize;
    let mut diag_index = 0usize;

    // The original has no iteration bound; a malformed file whose diagnostics
    // never advance the position would hang it. This guard only fires in that
    // pathological case.
    let diagnostics_total: usize = playlist
        .clips
        .iter()
        .filter_map(|clip| disc.demux_for_clip(&clip.name))
        .filter_map(|result| result.diagnostics.get(&diag_pid))
        .map(Vec::len)
        .sum();
    let max_iterations = playlist.chapters.len() + playlist.clips.len() + diagnostics_total + 16;
    let mut iterations = 0usize;

    while chapter_index < playlist.chapters.len() {
        iterations += 1;
        if iterations > max_iterations {
            break;
        }

        let clip = playlist.clips.get(clip_index);
        let file = clip.and_then(|clip| disc.demux_for_clip(&clip.name));

        let chapter_start = playlist.chapters[chapter_index];
        let chapter_end = if chapter_index < playlist.chapters.len() - 1 {
            playlist.chapters[chapter_index + 1]
        } else {
            playlist.total_length()
        };
        let chapter_length = chapter_end - chapter_start;

        let diag_list: Option<&Vec<StreamDiagnostic>> = match (clip, file) {
            (Some(clip), Some(_)) if clip.angle_index == 0 => {
                file.and_then(|result| result.diagnostics.get(&diag_pid))
            }
            _ => None,
        };

        if let (Some(clip), Some(diag_list)) = (clip, diag_list) {
            while diag_index < diag_list.len() && chapter_position < chapter_end {
                let diag = &diag_list[diag_index];
                diag_index += 1;

                if diag.marker < clip.time_in {
                    continue;
                }

                chapter_position = diag.marker - clip.time_in + clip.relative_time_in;

                let seconds = diag.interval;
                let bits = diag.bytes as f64 * 8.0;

                chapter_bits += bits;

                if diag.tag.is_some() {
                    chapter_frame_count += 1;
                }

                window1.push(seconds, bits);
                // The 5-second window is fed `diag.Interval` directly rather
                // than the local `seconds`; identical in practice.
                window5.push(diag.interval, bits);
                window10.push(seconds, bits);

                if bits > chapter_max_frame_size * 8.0 {
                    chapter_max_frame_size = bits / 8.0;
                    chapter_max_frame_location = chapter_position;
                }

                window1.update(chapter_position);
                window5.update(chapter_position);
                window10.update(chapter_position);
            }
        }

        let exhausted =
            diag_list.is_none() || diag_list.is_some_and(|list| diag_index == list.len());
        if exhausted {
            if clip_index < playlist.clips.len() {
                clip_index += 1;
                diag_index = 0;
            } else {
                chapter_position = chapter_end;
            }
        }

        if chapter_position >= chapter_end {
            chapter_index += 1;

            let chapter_bitrate = if chapter_length > 0.0 {
                chapter_bits / chapter_length
            } else {
                0.0
            };
            let chapter_avg_frame_size = if chapter_frame_count > 0 {
                chapter_bits / chapter_frame_count as f64 / 8.0
            } else {
                0.0
            };

            let _ = write!(
                report,
                "{}{}{}{}{}{}{}{}{}{}{}{}{}\r\n",
                field(&chapter_index.to_string(), 16),
                field(&format_hms_ms_short_hour(chapter_start), 16),
                field(&format_hms_ms_short_hour(chapter_length), 16),
                field(
                    &format!(
                        "{:>6} kbps",
                        thousands_int(round_ties(chapter_bitrate / 1000.0) as i64)
                    ),
                    16
                ),
                field(
                    &format!(
                        "{:>6} kbps",
                        thousands_int(round_ties(window1.peak_bitrate / 1000.0) as i64)
                    ),
                    16
                ),
                field(&format_hms_ms(window1.peak_location), 16),
                field(
                    &format!(
                        "{:>6} kbps",
                        thousands_int(round_ties(window5.peak_bitrate / 1000.0) as i64)
                    ),
                    16
                ),
                field(&format_hms_ms(window5.peak_location), 16),
                field(
                    &format!(
                        "{:>6} kbps",
                        thousands_int(round_ties(window10.peak_bitrate / 1000.0) as i64)
                    ),
                    16
                ),
                field(&format_hms_ms(window10.peak_location), 16),
                field(
                    &format!(
                        "{:>7} bytes",
                        thousands_int(round_ties(chapter_avg_frame_size) as i64)
                    ),
                    16
                ),
                field(
                    &format!(
                        "{:>7} bytes",
                        thousands_int(round_ties(chapter_max_frame_size) as i64)
                    ),
                    16
                ),
                field(&format_hms_ms(chapter_max_frame_location), 16)
            );

            window1.reset();
            window5.reset();
            window10.reset();

            chapter_bits = 0.0;
            chapter_frame_count = 0;
            chapter_max_frame_size = 0.0;
            chapter_max_frame_location = 0.0;
        }
    }
}

/// One of the sliding bitrate windows used by the chapter table.
struct Window {
    limit: f64,
    entries: VecDeque<(f64, f64)>,
    bits_sum: f64,
    seconds_sum: f64,
    peak_bitrate: f64,
    peak_location: f64,
}

impl Window {
    fn new(limit: f64) -> Self {
        Self {
            limit,
            entries: VecDeque::new(),
            bits_sum: 0.0,
            seconds_sum: 0.0,
            peak_bitrate: 0.0,
            peak_location: 0.0,
        }
    }

    fn push(&mut self, seconds: f64, bits: f64) {
        self.seconds_sum += seconds;
        self.bits_sum += bits;
        self.entries.push_back((bits, seconds));
    }

    /// Drop the oldest sample once the window exceeds its length, and record any
    /// new peak. Mirrors the per-window block in `FormReport`.
    fn update(&mut self, chapter_position: f64) {
        if self.seconds_sum <= self.limit {
            return;
        }

        let bitrate = self.bits_sum / self.seconds_sum;
        if bitrate > self.peak_bitrate && chapter_position - self.seconds_sum > 0.0 {
            self.peak_bitrate = bitrate;
            self.peak_location = chapter_position - self.seconds_sum;
            if self.peak_location < 0.0 {
                self.peak_location = 0.0;
            }
        }

        if let Some((bits, seconds)) = self.entries.pop_front() {
            self.bits_sum -= bits;
            self.seconds_sum -= seconds;
        }
    }

    fn reset(&mut self) {
        self.entries.clear();
        self.bits_sum = 0.0;
        self.seconds_sum = 0.0;
        self.peak_bitrate = 0.0;
        self.peak_location = 0.0;
    }
}

/// Port of the `STREAM DIAGNOSTICS` table.
fn stream_diagnostics(report: &mut String, disc: &Disc, playlist: &crate::mpls::Playlist) {
    report.push_str("\r\nSTREAM DIAGNOSTICS:\r\n\r\n");
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}{}{}\r\n",
        field("File", 16),
        field("PID", 16),
        field("Type", 16),
        field("Codec", 16),
        field("Language", 24),
        field("Seconds", 24),
        field(&field_right("Bitrate", 11), 24),
        field(&field_right("Bytes", 10), 16),
        field(&field_right("Packets", 9), 16)
    );
    let _ = write!(
        report,
        "{}{}{}{}{}{}{}{}{}\r\n",
        field("----------", 16),
        field("-------------", 16),
        field("-----", 16),
        field("----------", 16),
        field("-------------", 24),
        field("--------------", 24),
        field("---------------", 24),
        field("--------------", 16),
        field("-----------", 16)
    );

    let mut reported: Vec<&str> = Vec::new();

    for clip in playlist
        .clips
        .iter()
        .filter(|clip| disc.demux_for_clip(&clip.name).is_some())
    {
        if reported.contains(&clip.name.as_str()) {
            continue;
        }
        reported.push(&clip.name);

        let Some(result) = disc.demux_for_clip(&clip.name) else {
            continue;
        };

        let mut clip_name = clip.display_name(disc.settings.enable_ssif);
        if clip.angle_index > 0 {
            let _ = write!(clip_name, " ({})", clip.angle_index);
        }

        for clip_stream in result.streams.values() {
            let Some(playlist_stream) = playlist.streams.get(&clip_stream.pid) else {
                continue;
            };

            let mut clip_bit_rate = format!("{:>7} kbps", 0);
            let mut clip_seconds = "0".to_string();

            if result.length_seconds > 0.0 {
                clip_seconds = format!("{:.3}", result.length_seconds);
                let value = round_ties(
                    clip_stream.payload_bytes as f64 * 8.0 / result.length_seconds / 1000.0,
                ) as i64;
                clip_bit_rate = format!("{:>7} kbps", thousands_int(value));
            }

            let language = if playlist_stream.language_code.is_empty() {
                String::new()
            } else {
                format!(
                    "{} ({})",
                    playlist_stream.language_code,
                    playlist_stream.language_name()
                )
            };

            let _ = write!(
                report,
                "{}{}{}{}{}{}{}{}{}\r\n",
                field(&clip_name, 16),
                field(
                    &format!("{} (0x{:X})", clip_stream.pid, clip_stream.pid),
                    16
                ),
                field(&format!("0x{:02X}", clip_stream.stream_type as u8), 16),
                field(clip_stream.codec_short_name(), 16),
                field(&language, 24),
                field(&clip_seconds, 24),
                field(&clip_bit_rate, 24),
                field(&format!("{:>14}", thousands(clip_stream.payload_bytes)), 16),
                field(&format!("{:>11}", thousands(clip_stream.packet_count)), 16)
            );
        }
    }
}

/// Build the "Main Audio Track" and "Secondary Audio Track" forum columns.
fn summary_audio(playlist: &crate::mpls::Playlist) -> (String, String, String) {
    let audio: Vec<&Stream> = playlist
        .sorted_streams
        .iter()
        .filter(|stream| stream.stream_type.is_audio())
        .collect();

    let Some(first) = audio.first() else {
        return (String::new(), String::new(), String::new());
    };

    let language_code1 = first.language_code.clone();
    let mut audio1 = format!("{} {}", first.codec_alt_name(), first.channel_description());
    if first.bit_rate > 0 {
        let _ = write!(
            audio1,
            " {} kbps",
            round_ties(first.bit_rate as f64 / 1000.0) as i64
        );
    }
    let Some(info) = first.audio() else {
        return (audio1, language_code1, String::new());
    };
    if info.sample_rate > 0 && info.bit_depth > 0 {
        let _ = write!(
            audio1,
            " ({}kHz/{}-bit)",
            round_ties(f64::from(info.sample_rate) / 1000.0) as i64,
            info.bit_depth
        );
    }

    let mut audio2 = String::new();
    for stream in audio.iter().skip(1) {
        let skip = stream.language_code == language_code1
            && stream.stream_type != StreamType::Ac3PlusSecondaryAudio
            && stream.stream_type != StreamType::DtsHdSecondaryAudio
            && !(stream.stream_type == StreamType::Ac3Audio
                && stream.audio().is_some_and(|info| info.channel_count == 2));
        if !skip {
            continue;
        }

        audio2 = format!(
            "{} {}",
            stream.codec_alt_name(),
            stream.channel_description()
        );
        if stream.bit_rate > 0 {
            let _ = write!(
                audio2,
                " {} kbps",
                round_ties(stream.bit_rate as f64 / 1000.0) as i64
            );
        }
        if let Some(info) = stream.audio() {
            if info.sample_rate > 0 && info.bit_depth > 0 {
                let _ = write!(
                    audio2,
                    " ({}kHz/{}-bit)",
                    round_ties(f64::from(info.sample_rate) / 1000.0) as i64,
                    info.bit_depth
                );
            }
        }
        break;
    }

    (audio1, language_code1, audio2)
}

/// The `Protection:` value.
fn protection(disc: &Disc) -> &'static str {
    if disc.is_bd_plus {
        "BD+"
    } else if disc.is_uhd {
        "AACS2"
    } else {
        "AACS"
    }
}

/// The `Extras:` list, in the original's order.
/// Feature badges shown in the report's `Extras:` line and reused by the GUI.
#[must_use]
pub fn extras(disc: &Disc) -> Vec<&'static str> {
    let mut extras = Vec::new();
    if disc.is_uhd {
        extras.push("Ultra HD");
    }
    if disc.is_bd_java {
        extras.push("BD-Java");
    }
    if disc.is_50hz {
        extras.push("50Hz Content");
    }
    if disc.is_3d {
        extras.push("Blu-ray 3D");
    }
    if disc.is_dbox {
        extras.push("D-BOX Motion Code");
    }
    if disc.is_psp {
        extras.push("PSP Digital Copy");
    }
    extras
}

/// `{value,-width}`: left pad to `width`, never truncating.
fn field(value: &str, width: usize) -> String {
    format!("{value:<width$}")
}

/// `{value,width}`: right aligned, i.e. the `,n` padding .NET applies to the
/// numeric sub-columns of the diagnostics header.
fn field_right(value: &str, width: usize) -> String {
    format!("{value:>width$}")
}

/// `Math.Round(x)`: half to even.
fn round_ties(value: f64) -> f64 {
    value.round_ties_even()
}

/// `Math.Round(bps / 10000) / 100`: bits per second to Mbps.
fn mbps(bits_per_second: f64) -> f64 {
    round_ties(bits_per_second / 10000.0) / 100.0
}

/// `{value:N0}` for unsigned values.
fn thousands(value: u64) -> String {
    group_digits(&value.to_string())
}

/// `{value:N0}` for signed values.
fn thousands_int(value: i64) -> String {
    if value < 0 {
        format!("-{}", group_digits(&value.unsigned_abs().to_string()))
    } else {
        group_digits(&value.to_string())
    }
}

/// Insert `,` every three digits from the right.
fn group_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Seconds to `TimeSpan` ticks, truncating like the original's cast.
fn ticks(seconds: f64) -> i64 {
    (seconds * 10_000_000.0) as i64
}

/// Split ticks into the components a `TimeSpan` format string exposes.
fn span_parts(seconds: f64) -> (i64, i64, i64, i64) {
    let total = ticks(seconds).max(0);
    let hours = total / 36_000_000_000;
    let minutes = (total / 600_000_000) % 60;
    let secs = (total / 10_000_000) % 60;
    let millis = (total % 10_000_000) / 10_000;
    (hours, minutes, secs, millis)
}

/// `{span:hh\:mm\:ss\.fff}`.
fn format_hms_ms(seconds: f64) -> String {
    let (hours, minutes, secs, millis) = span_parts(seconds);
    format!("{hours:02}:{minutes:02}:{secs:02}.{millis:03}")
}

/// `{span:h\:mm\:ss\.fff}`: hours without a leading zero.
fn format_hms_ms_short_hour(seconds: f64) -> String {
    let (hours, minutes, secs, millis) = span_parts(seconds);
    format!("{hours}:{minutes:02}:{secs:02}.{millis:03}")
}

/// `{span:hh\:mm\:ss}`.
fn format_hms(seconds: f64) -> String {
    let (hours, minutes, secs, _) = span_parts(seconds);
    format!("{hours:02}:{minutes:02}:{secs:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_left_aligned_and_never_truncated() {
        assert_eq!(field("Name:", 16), "Name:           ");
        assert_eq!(field("---------------", 16), "--------------- ");
        // Longer values spill over instead of being cut.
        assert_eq!(
            field("Secondary Audio Track", 25),
            "Secondary Audio Track    "
        );
    }

    #[test]
    fn thousands_matches_the_net_n0_format() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(23_456_789_012), "23,456,789,012");
        assert_eq!(thousands_int(-1_234), "-1,234");
    }

    #[test]
    fn time_spans_match_the_custom_formats() {
        assert_eq!(format_hms_ms(0.0), "00:00:00.000");
        assert_eq!(format_hms_ms(3661.5), "01:01:01.500");
        assert_eq!(format_hms_ms_short_hour(3661.5), "1:01:01.500");
        assert_eq!(format_hms(3661.5), "01:01:01");
    }

    #[test]
    fn span_ticks_truncate_rather_than_round() {
        // 0.9999999 s is 9_999_999 ticks: still 999 ms.
        assert_eq!(format_hms_ms(0.999_999_9), "00:00:00.999");
    }

    #[test]
    fn mbps_rounds_like_math_round_then_divides() {
        // 32_000_000 bps -> 3200.0 -> 32.00 Mbps
        assert_eq!(format!("{:.2}", mbps(32_000_000.0)), "32.00");
        // 12_345_678 bps -> round(1234.5678) = 1235 -> 12.35 Mbps
        assert_eq!(format!("{:.2}", mbps(12_345_678.0)), "12.35");
    }

    #[test]
    fn round_ties_is_half_to_even() {
        assert_eq!(round_ties(0.5), 0.0);
        assert_eq!(round_ties(1.5), 2.0);
        assert_eq!(round_ties(2.5), 2.0);
    }
}
