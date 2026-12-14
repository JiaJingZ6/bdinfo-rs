//! End-to-end test of stage ⑥: build a synthetic disc on disk, scan it, and
//! render the report.
//!
//! This is the smallest test that exercises every layer at once: CLPI parsing,
//! playlist parsing, both demux passes, the codec probe, the per-clip window
//! accounting and the text report. The numbers are meaningless (the stream is
//! padding), but the shape of the output is the real thing.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use bdinfo_core::disc::Disc;
use bdinfo_core::report::{self, ReportOptions};
use bdinfo_core::settings::Settings;

use common::{
    audio_descriptor, video_descriptor, ClipFixture, Fixture, ItemSpec, PlaylistFixture, AUDIO_PID,
    VIDEO_PID,
};

/// 90 kHz ticks per second, the playlist time base.
const TICKS: u32 = 45_000;

/// An AVC SPS NAL that declares High Profile 4.1.
///
/// `00 00 00 01 67` is the start code and NAL header, then profile_idc 100,
/// constraint flags 0 and level_idc 41. The parser only needs those three bytes.
fn avc_payload(len: usize) -> Vec<u8> {
    let mut payload = vec![0x00, 0x00, 0x00, 0x01, 0x67, 100, 0x00, 41];
    payload.resize(len, 0xAA);
    payload
}

/// A byte-aligned AC-3 frame header: 48 kHz, 32 kbps, 2/0, dialnorm 27.
const AC3_HEADER: [u8; 8] = [0x0B, 0x77, 0x00, 0x00, 0x00, 0x40, 0x43, 0x60];

/// Build a `.m2ts` with four one-second video PES packets and four audio PES.
fn stream_file() -> Vec<u8> {
    let mut fixture = Fixture::new();
    fixture.push_pat();
    fixture.push_pmt(&[(0x1B, VIDEO_PID), (0x81, AUDIO_PID)]);

    for index in 0..4u64 {
        let payload = avc_payload(300);
        let mut pes = vec![0x00, 0x00, 0x01, 0xE0];
        let packet_length = 3 + 5 + payload.len();
        pes.push((packet_length >> 8) as u8);
        pes.push((packet_length & 0xff) as u8);
        pes.extend_from_slice(&[0x80, 0x80, 0x05]);
        pes.extend_from_slice(&Fixture::pts_bytes(index * 90_000));
        pes.extend_from_slice(&payload);
        fixture.push_pes(VIDEO_PID, &pes);

        let mut payload = AC3_HEADER.to_vec();
        payload.resize(288, 0x00);
        let mut pes = vec![0x00, 0x00, 0x01, 0xBD];
        let packet_length = 3 + payload.len();
        pes.push((packet_length >> 8) as u8);
        pes.push((packet_length & 0xff) as u8);
        pes.extend_from_slice(&[0x80, 0x00, 0x00]);
        pes.extend_from_slice(&payload);
        fixture.push_pes(AUDIO_PID, &pes);
    }

    fixture.finish()
}

/// Write a complete disc tree and return its root directory.
fn build_disc(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("bdinfo-e2e-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);

    let bdmv = root.join("BDMV");
    fs::create_dir_all(bdmv.join("PLAYLIST")).unwrap();
    fs::create_dir_all(bdmv.join("CLIPINF")).unwrap();
    fs::create_dir_all(bdmv.join("STREAM")).unwrap();

    fs::write(bdmv.join("index.bdmv"), b"INDX0200").unwrap();
    fs::write(bdmv.join("STREAM/00001.m2ts"), stream_file()).unwrap();

    // CLPI: AVC 1080p23.976 16:9, AC-3 5.1 48 kHz.
    let clip = ClipFixture::new()
        .push(VIDEO_PID, &[0x1B, 0x62, 0x30, 0x00, 0x00])
        .push(AUDIO_PID, &[0x81, 0x61, b'e', b'n', b'g'])
        .finish();
    fs::write(bdmv.join("CLIPINF/00001.clpi"), clip).unwrap();

    // MPLS: one four-second item with a chapter at one second.
    let mut playlist = PlaylistFixture::new();
    let mut item = ItemSpec::new("00001", 0, 4 * TICKS);
    item.videos.push(video_descriptor(VIDEO_PID, 6, 2, 3));
    item.audios.push(audio_descriptor(AUDIO_PID, 6, 1, *b"eng"));
    playlist.push_item(item);
    playlist.push_chapter(0, TICKS);
    fs::write(bdmv.join("PLAYLIST/00001.mpls"), playlist.finish()).unwrap();

    root
}

fn scanned_disc(name: &str) -> Disc {
    let root = build_disc(name);
    let mut disc = Disc::open(&root).unwrap();
    disc.settings = Settings::unfiltered();
    disc.scan();
    disc
}

#[test]
fn opens_the_structure_without_scanning() {
    let disc = Disc::open(build_disc("structure")).unwrap();

    assert_eq!(disc.playlists.len(), 1);
    assert_eq!(disc.clip_infos.len(), 1);
    assert_eq!(disc.stream_files.len(), 1);
    assert!(disc.stream_files[0].name.ends_with("00001.M2TS"));
    assert!(!disc.is_uhd);
    assert!(!disc.is_3d);
    assert!(!disc.is_50hz);

    // No scan means no demux results and no measurements.
    assert!(disc.demuxed.is_empty());
    assert_eq!(disc.playlists["00001.MPLS"].total_size(), 0);
}

#[test]
fn the_full_scan_fills_in_clip_windows_and_playlist_totals() {
    let disc = scanned_disc("scan");
    let playlist = &disc.playlists["00001.MPLS"];

    assert_eq!(playlist.clips.len(), 1);
    let clip = &playlist.clips[0];
    assert!(clip.packet_count > 0, "full scan must count packets");
    assert!(clip.packet_seconds > 0.0, "full scan must measure seconds");
    assert!(clip.packet_bit_rate() > 0);
    assert!(playlist.total_size() > 0);
    assert!(playlist.total_bit_rate() > 0);

    // The codec probe contributed the AVC profile from the SPS.
    let video = playlist
        .streams
        .values()
        .find(|stream| stream.stream_type.is_video())
        .expect("video stream");
    assert_eq!(video.pid, VIDEO_PID);
    assert_eq!(
        video.video().unwrap().encoding_profile.as_deref(),
        Some("High Profile 4.1")
    );

    // The AC-3 header supplied the audio bitrate and dialnorm.
    let audio = playlist
        .streams
        .values()
        .find(|stream| stream.stream_type.is_audio())
        .expect("audio stream");
    let info = audio.audio().unwrap();
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.dial_norm, -27);
    assert_eq!(audio.bit_rate, 32_000);
}

#[test]
fn initialising_a_playlist_clears_the_quick_pass_measurements() {
    use std::collections::BTreeMap;

    use bdinfo_core::clpi::ClipInfo;
    use bdinfo_core::demux::{demux_with_probe, DemuxOptions, PlaylistSet};
    use bdinfo_core::mpls::Playlist;

    let root = build_disc("quick");
    let clip_info = ClipInfo::parse_path(root.join("BDMV/CLIPINF/00001.clpi")).unwrap();
    let playlist = Playlist::parse_path(root.join("BDMV/PLAYLIST/00001.mpls")).unwrap();

    let mut file = fs::File::open(root.join("BDMV/STREAM/00001.m2ts")).unwrap();
    let set = PlaylistSet::new("00001.M2TS".to_string(), vec![playlist]);
    let result = demux_with_probe(
        &mut file,
        set,
        bdinfo_core::codec::StdProbe::new(false),
        DemuxOptions { full_scan: false },
    )
    .unwrap();

    // The quick pass did accumulate windows, which is exactly why the original
    // has to throw them away.
    assert!(result.playlists[0].total_size() > 0);

    let mut clip_infos = BTreeMap::new();
    clip_infos.insert("00001.CLPI".to_string(), clip_info);
    let mut demuxed = BTreeMap::new();
    demuxed.insert("00001.M2TS".to_string(), result.clone());

    let mut playlist = result.playlists[0].clone();
    playlist.initialize(&clip_infos, &demuxed, &Settings::unfiltered());

    assert_eq!(playlist.total_size(), 0, "measured bytes must be cleared");
    assert!(playlist.total_length() > 0.0, "geometry must survive");
    // The codec attributes merged from the quick pass survive the clear.
    let video = playlist
        .streams
        .values()
        .find(|stream| stream.stream_type.is_video())
        .unwrap();
    assert_eq!(
        video.video().unwrap().encoding_profile.as_deref(),
        Some("High Profile 4.1")
    );
}

#[test]
fn the_report_has_every_section_the_forum_paste_expects() {
    let disc = scanned_disc("report");
    let text = report::generate(&disc, ReportOptions::default());

    for expected in [
        "DISC INFO:",
        "PLAYLIST REPORT:",
        "PLAYLIST: 00001.MPLS",
        "Name:           00001.MPLS",
        "VIDEO:",
        "AUDIO:",
        "FILES:",
        "CHAPTERS:",
        "STREAM DIAGNOSTICS:",
        "QUICK SUMMARY:",
        "<--- BEGIN FORUMS PASTE --->",
        "<---- END FORUMS PASTE ---->",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    assert!(text.contains("MPEG-4 AVC Video"));
    assert!(text.contains("High Profile 4.1"));
    assert!(text.contains("Dolby Digital Audio"));
    assert!(text.contains("00001.M2TS"));
    assert!(text.contains("English"));

    // Windows line endings throughout, like the original.
    assert!(text.contains("\r\n"));
    assert!(!text.contains("\n\n"));
}

#[test]
fn optional_sections_can_be_switched_off() {
    let disc = scanned_disc("optional");
    let text = report::generate(
        &disc,
        ReportOptions {
            stream_diagnostics: false,
            text_summary: false,
        },
    );

    assert!(!text.contains("STREAM DIAGNOSTICS:"));
    assert!(!text.contains("QUICK SUMMARY:"));
    assert!(text.contains("CHAPTERS:"));
}

#[test]
fn short_playlists_are_filtered_out_by_default() {
    let mut disc = scanned_disc("filter");
    disc.settings = Settings::default();

    // Four seconds is below the 20 second default.
    assert!(disc.reportable_playlists().is_empty());

    disc.settings.filter_short_playlists = false;
    assert_eq!(disc.reportable_playlists().len(), 1);
}

#[test]
fn opening_a_missing_path_reports_an_error() {
    let err = Disc::open(Path::new("definitely-not-a-disc-path")).unwrap_err();
    assert!(format!("{err}").contains("unable to locate"));
}

/// A disc with two unrelated playlists, each owning its own stream file.
///
/// `scan_selected` only makes sense when a disc has more than one feature, so the
/// single-playlist fixture above cannot exercise it.
fn build_two_feature_disc(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("bdinfo-e2e-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);

    let bdmv = root.join("BDMV");
    fs::create_dir_all(bdmv.join("PLAYLIST")).unwrap();
    fs::create_dir_all(bdmv.join("CLIPINF")).unwrap();
    fs::create_dir_all(bdmv.join("STREAM")).unwrap();
    fs::write(bdmv.join("index.bdmv"), b"INDX0200").unwrap();

    for stem in ["00001", "00002"] {
        fs::write(bdmv.join(format!("STREAM/{stem}.m2ts")), stream_file()).unwrap();

        let clip = ClipFixture::new()
            .push(VIDEO_PID, &[0x1B, 0x62, 0x30, 0x00, 0x00])
            .push(AUDIO_PID, &[0x81, 0x61, b'e', b'n', b'g'])
            .finish();
        fs::write(bdmv.join(format!("CLIPINF/{stem}.clpi")), clip).unwrap();

        let mut playlist = PlaylistFixture::new();
        let mut item = ItemSpec::new(
            if stem == "00001" { "00001" } else { "00002" },
            0,
            4 * TICKS,
        );
        item.videos.push(video_descriptor(VIDEO_PID, 6, 2, 3));
        item.audios.push(audio_descriptor(AUDIO_PID, 6, 1, *b"eng"));
        playlist.push_item(item);
        fs::write(
            bdmv.join(format!("PLAYLIST/{stem}.mpls")),
            playlist.finish(),
        )
        .unwrap();
    }

    root
}

#[test]
fn scanning_one_playlist_reproduces_the_full_scan_for_it() {
    let root = build_two_feature_disc("select");

    let mut full = Disc::open(&root).unwrap();
    full.settings = Settings::unfiltered();
    full.scan();
    assert_eq!(full.demuxed.len(), 2, "the full scan reads both files");
    let reference = full.playlists["00001.MPLS"].clone();

    let mut one = Disc::open(&root).unwrap();
    one.settings = Settings::unfiltered();
    one.scan_selected(&["00001.MPLS".to_string()]);

    // Only the selected feature's stream file was opened.
    assert_eq!(one.demuxed.len(), 1);
    assert!(one.demuxed.contains_key("00001.M2TS"));

    // Every measured value matches the full scan.
    let selected = &one.playlists["00001.MPLS"];
    assert_eq!(selected.total_size(), reference.total_size());
    assert_eq!(selected.total_length(), reference.total_length());
    assert_eq!(selected.total_bit_rate(), reference.total_bit_rate());
    for (mine, theirs) in selected.clips.iter().zip(&reference.clips) {
        assert_eq!(mine.packet_count, theirs.packet_count);
        assert_eq!(mine.payload_bytes, theirs.payload_bytes);
        assert_eq!(mine.packet_seconds, theirs.packet_seconds);
    }

    // The quick pass still contributed the codec attributes.
    let profile = selected
        .streams
        .values()
        .find_map(|stream| stream.video())
        .and_then(|video| video.encoding_profile.clone());
    assert_eq!(profile.as_deref(), Some("High Profile 4.1"));

    // The skipped playlist keeps only what the .mpls/.clpi declare.
    assert_eq!(one.playlists["00002.MPLS"].total_size(), 0);
}

#[test]
fn selecting_a_playlist_restricts_the_report_to_it() {
    let root = build_two_feature_disc("select-report");
    let mut disc = Disc::open(&root).unwrap();
    disc.settings = Settings::unfiltered();
    disc.scan_selected(&["00002.MPLS".to_string()]);

    assert_eq!(disc.reportable_playlists().len(), 2);
    disc.selected_playlists = Some(["00002.MPLS".to_string()].into_iter().collect());

    let listed: Vec<&str> = disc
        .ordered_playlists()
        .iter()
        .map(|playlist| playlist.name.as_str())
        .collect();
    assert_eq!(listed, vec!["00002.MPLS"]);
    assert!(disc.is_selected("00002.MPLS"));
    assert!(!disc.is_selected("00001.MPLS"));
}

#[test]
fn an_explicit_selection_bypasses_the_length_filter() {
    let root = build_disc("select-bypass");
    let mut disc = Disc::open(&root).unwrap();
    disc.settings = Settings::default();

    // Four seconds is below the 20 second default, so nothing qualifies.
    assert!(disc.reportable_playlists().is_empty());

    // Naming it anyway means the caller has already decided.
    disc.selected_playlists = Some(["00001.MPLS".to_string()].into_iter().collect());
    assert_eq!(disc.reportable_playlists().len(), 1);
}

#[test]
fn scan_progress_reports_bytes_and_can_be_cancelled() {
    use bdinfo_core::disc::ScanPass;

    let root = build_disc("progress");
    let mut disc = Disc::open(&root).unwrap();
    disc.settings = Settings::unfiltered();

    let mut ticks = Vec::new();
    let completed = disc.scan_with_progress(None, &mut |progress| {
        ticks.push((progress.pass, progress.bytes_done, progress.bytes_total));
        true
    });

    assert!(completed, "a scan that is never cancelled completes");
    assert!(!ticks.is_empty(), "the callback must be invoked");
    assert!(ticks.iter().any(|tick| tick.0 == ScanPass::Quick));
    assert!(ticks.iter().any(|tick| tick.0 == ScanPass::Full));

    // Each pass ends at the total size of the files it visits.
    let last_full = ticks
        .iter()
        .rev()
        .find(|tick| tick.0 == ScanPass::Full)
        .expect("full pass tick");
    assert_eq!(last_full.1, last_full.2);
    assert!(last_full.2 > 0);

    // Cancelling on the very first chunk stops before any work is kept.
    let mut cancelled = Disc::open(&root).unwrap();
    cancelled.settings = Settings::unfiltered();
    let mut calls = 0;
    let completed = cancelled.scan_with_progress(None, &mut |_| {
        calls += 1;
        false
    });
    assert!(!completed);
    assert_eq!(calls, 1, "no further chunks after the callback says stop");
}

#[test]
fn grouped_playlists_numbers_each_shared_clip_group() {
    let root = build_two_feature_disc("groups");
    let mut disc = Disc::open(&root).unwrap();
    disc.settings = Settings::unfiltered();
    disc.initialise_playlists();

    let groups: Vec<(usize, &str)> = disc
        .grouped_playlists()
        .into_iter()
        .map(|(group, playlist)| (group, playlist.name.as_str()))
        .collect();

    // Neither playlist shares a clip with the other, so each starts a group.
    assert_eq!(groups, vec![(1, "00001.MPLS"), (2, "00002.MPLS")]);
    // The flat order is the grouped order.
    let flat: Vec<&str> = disc
        .ordered_playlists()
        .into_iter()
        .map(|playlist| playlist.name.as_str())
        .collect();
    assert_eq!(flat, vec!["00001.MPLS", "00002.MPLS"]);
}
