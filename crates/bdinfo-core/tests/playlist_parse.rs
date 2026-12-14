//! Tests for `.mpls` playlist parsing and playlist-level accounting.
//!
//! The fixtures mirror the field order the parser walks, so these tests pin the
//! arithmetic that matters: 45 kHz timestamp conversion, running playlist
//! offsets, chapter rebasing, multi-angle expansion, stream descriptor decoding,
//! and the clip windows the demuxer fills in.

mod common;

use std::collections::BTreeMap;

use bdinfo_core::clip::StreamClip;
use bdinfo_core::clpi::ClipInfo;
use bdinfo_core::demux::{demux_with_playlists, DemuxOptions, DemuxResult, PlaylistSet};
use bdinfo_core::mpls::{clip_info_name, Playlist};
use bdinfo_core::settings::Settings;
use bdinfo_core::stream::{ChannelLayout, StreamKind, StreamType};

use common::{
    audio_descriptor, graphics_descriptor, subtitle_descriptor, video_descriptor, ClipFixture,
    ItemSpec, PlaylistFixture, AUDIO_PID, VIDEO_PID,
};

const TICKS: u32 = 45_000;

fn parse(fixture: PlaylistFixture) -> Playlist {
    Playlist::parse(&fixture.finish()).expect("playlist parses")
}

fn basic_item(name: &'static str, in_seconds: u32, out_seconds: u32) -> ItemSpec {
    let mut item = ItemSpec::new(name, in_seconds * TICKS, out_seconds * TICKS);
    // 1080p at 24 fps, 16:9.
    item.videos.push(video_descriptor(VIDEO_PID, 6, 2, 3));
    // 5.1 at 48 kHz, English.
    item.audios.push(audio_descriptor(AUDIO_PID, 6, 1, *b"eng"));
    item
}

#[test]
fn parses_a_single_item() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 2));

    let playlist = parse(fixture);

    assert_eq!(playlist.file_type, "MPLS0200");
    assert_eq!(playlist.clips.len(), 1);

    let clip = &playlist.clips[0];
    assert_eq!(clip.name, "00001.M2TS");
    assert_eq!(clip.angle_index, 0);
    assert!((clip.time_in - 0.0).abs() < 1e-9);
    assert!((clip.time_out - 2.0).abs() < 1e-9);
    assert!((clip.length - 2.0).abs() < 1e-9);
    assert!((clip.relative_time_in - 0.0).abs() < 1e-9);
    assert!((playlist.total_length() - 2.0).abs() < 1e-9);
    assert_eq!(playlist.angle_count, 0);
    assert!(!playlist.mvc_base_view_r);
}

#[test]
fn relative_offsets_accumulate_across_items() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 3));
    fixture.push_item(basic_item("00002", 10, 12));

    let playlist = parse(fixture);
    assert_eq!(playlist.clips.len(), 2);

    // The second item starts at the running total of the first.
    assert!((playlist.clips[1].relative_time_in - 3.0).abs() < 1e-9);
    assert!((playlist.clips[1].relative_time_out - 5.0).abs() < 1e-9);
    // Its absolute window comes from its own IN time, not the playlist clock.
    assert!((playlist.clips[1].time_in - 10.0).abs() < 1e-9);
    assert!((playlist.total_length() - 5.0).abs() < 1e-9);
}

#[test]
fn parses_stream_descriptors() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 2));

    let playlist = parse(fixture);
    assert_eq!(playlist.playlist_streams.len(), 2);

    let video = &playlist.playlist_streams[&VIDEO_PID];
    assert_eq!(video.stream_type, StreamType::AvcVideo);
    let info = video.video().expect("video payload");
    assert_eq!(info.height, 1080);
    assert!(!info.is_interlaced);
    assert_eq!(info.frame_rate_num, 24_000);
    assert_eq!(info.frame_rate_den, 1_000);
    assert_eq!(video.description(), "1080p / 24 fps / 16:9");

    let audio = &playlist.playlist_streams[&AUDIO_PID];
    assert_eq!(audio.stream_type, StreamType::Ac3Audio);
    assert_eq!(audio.language_name(), "English");
    let audio_info = audio.audio().expect("audio payload");
    assert_eq!(audio_info.channel_layout, ChannelLayout::Multi);
    assert_eq!(audio_info.sample_rate, 48_000);
    // No channel count yet, so the declared layout supplies the 5.1 label.
    assert_eq!(audio.description(), "5.1 / 48 kHz");
}

#[test]
fn parses_graphics_and_subtitle_descriptors() {
    let mut item = ItemSpec::new("00003", 0, TICKS);
    item.graphics.push(graphics_descriptor(0x1200, *b"fra"));
    item.graphics.push(subtitle_descriptor(0x1a00, *b"deu"));

    let mut fixture = PlaylistFixture::new();
    fixture.push_item(item);

    let playlist = parse(fixture);
    assert_eq!(
        playlist.playlist_streams[&0x1200].codec_name(),
        "Presentation Graphics"
    );
    assert_eq!(playlist.playlist_streams[&0x1200].language_name(), "French");
    assert_eq!(playlist.playlist_streams[&0x1a00].codec_name(), "Subtitle");
    assert_eq!(playlist.playlist_streams[&0x1a00].language_name(), "German");
}

#[test]
fn multi_angle_items_expand_into_extra_clips() {
    let mut item = basic_item("00001", 0, 2);
    item.angle_names = vec!["00002", "00003"];

    let mut fixture = PlaylistFixture::new();
    fixture.push_item(item);

    let playlist = parse(fixture);

    // Three angles means one base clip plus two alternates.
    assert_eq!(playlist.angle_count, 2);
    assert_eq!(playlist.clips.len(), 3);
    assert_eq!(playlist.clips[0].angle_index, 0);
    assert_eq!(playlist.clips[1].name, "00002.M2TS");
    assert_eq!(playlist.clips[1].angle_index, 1);
    assert_eq!(playlist.clips[2].angle_index, 2);

    // Alternates reuse the base window.
    for clip in &playlist.clips[1..] {
        assert!((clip.time_in - playlist.clips[0].time_in).abs() < 1e-9);
        assert!((clip.length - playlist.clips[0].length).abs() < 1e-9);
    }

    // Only the base view counts toward playlist length.
    assert!((playlist.total_length() - 2.0).abs() < 1e-9);
    assert!((playlist.total_angle_length() - 6.0).abs() < 1e-9);
}

#[test]
fn chapters_are_rebased_onto_the_playlist_clock() {
    let mut fixture = PlaylistFixture::new();
    // Second item starts at 5s absolute PTS, 3s long.
    fixture.push_item(basic_item("00001", 0, 3));
    fixture.push_item(basic_item("00002", 5, 8));
    // Mark at 6s absolute, i.e. 1s into the second item.
    fixture.push_chapter(1, 6 * TICKS);

    let playlist = parse(fixture);

    assert_eq!(playlist.chapters.len(), 1);
    // First clip is 3s long, so 1s into item two is 4s on the playlist clock.
    assert!((playlist.chapters[0] - 4.0).abs() < 1e-6);
    assert_eq!(playlist.clips[1].chapters.len(), 1);
    assert!((playlist.clips[1].chapters[0] - 6.0).abs() < 1e-6);
}

#[test]
fn chapter_within_a_second_of_the_end_is_dropped() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 2));
    // 1.5s into a 2s playlist leaves 0.5s of tail.
    fixture.push_chapter(0, 67_500);

    let playlist = parse(fixture);
    assert_eq!(playlist.chapters, Vec::<f64>::new());
}

#[test]
fn aggregates_use_packet_counts_not_file_sizes() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 2));

    let mut playlist = parse(fixture);
    playlist.clips[0].packet_count = 100;

    // 100 packets * 192 bytes * 8 bits / 2 s.
    assert_eq!(playlist.total_size(), 19_200);
    assert_eq!(playlist.total_bit_rate(), 76_800);
}

#[test]
fn initialize_merges_the_reference_clip_streams() {
    let mut fixture = PlaylistFixture::new();
    let mut item = ItemSpec::new("00001", 0, 2 * TICKS);
    item.videos.push(video_descriptor(VIDEO_PID, 6, 1, 3));
    item.audios.push(audio_descriptor(AUDIO_PID, 6, 1, *b"eng"));
    // A subtitle present in the clip info but not declared by the item.
    fixture.push_item(item);

    let mut playlist = parse(fixture);

    let clip_bytes = ClipFixture::new()
        .push(VIDEO_PID, &[0x1b, 0x61, 0x30, 0x00, 0x00])
        .push(AUDIO_PID, &[0x81, 0x61, b'e', b'n', b'g', 0x00])
        .push(0x1a00, &[0x92, 0x00, b'd', b'e', b'u', 0x00])
        .finish();
    let clip = ClipInfo::parse(&clip_bytes).expect("clip parses");

    let mut clip_infos = BTreeMap::new();
    clip_infos.insert("00001.CLPI".to_string(), clip);

    let mut demuxed = BTreeMap::new();
    demuxed.insert("00001.M2TS".to_string(), DemuxResult::default());

    playlist.initialize(&clip_infos, &demuxed, &Settings::default());

    assert!(playlist.is_initialized);
    // Everything the clip info declares is merged in, including the extra text
    // stream the play item never mentioned.
    assert_eq!(playlist.streams.len(), 3);
    assert!(playlist.has_hidden_tracks);
    assert!(playlist.streams[&0x1a00].is_hidden);

    // Report order: video, audio, graphics, text.
    let order: Vec<StreamType> = playlist
        .sorted_streams
        .iter()
        .map(|s| s.stream_type)
        .collect();
    assert_eq!(
        order,
        vec![
            StreamType::AvcVideo,
            StreamType::Ac3Audio,
            StreamType::Subtitle
        ]
    );
}

#[test]
fn clip_info_name_swaps_the_extension() {
    assert_eq!(clip_info_name("00001.M2TS"), "00001.CLPI");
    assert_eq!(clip_info_name("00001.m2ts"), "00001.CLPI");
    assert_eq!(clip_info_name("00001"), "00001");
}

#[test]
fn is_valid_applies_the_configured_filters() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 2));
    let playlist = parse(fixture);

    // Not initialised yet.
    assert!(!playlist.is_valid(&Settings::default()));
}

#[test]
fn repeated_clip_windows_are_flagged_as_loops() {
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(basic_item("00001", 0, 2));
    fixture.push_item(basic_item("00001", 0, 2));

    let mut playlist = parse(fixture);
    let clip_bytes = ClipFixture::new()
        .push(VIDEO_PID, &[0x1b, 0x61, 0x30, 0x00, 0x00])
        .finish();
    let mut clip_infos = BTreeMap::new();
    clip_infos.insert(
        "00001.CLPI".to_string(),
        ClipInfo::parse(&clip_bytes).unwrap(),
    );

    playlist.initialize(&clip_infos, &BTreeMap::new(), &Settings::default());

    assert!(playlist.has_loops);
    assert!(!playlist.is_valid(&Settings::default()));
    assert!(playlist.is_valid(&Settings::unfiltered()));
}

#[test]
fn demux_accounts_windows_onto_clips_and_playlist_streams() {
    // A transport stream with four video PES of 300 payload bytes each.
    let mut stream = common::Fixture::new();
    stream.push_pat();
    stream.push_default_pmt();
    for i in 0..4u64 {
        stream.push_video_pes((i + 1) * 3_003, common::VIDEO_PES_PAYLOAD);
    }
    let m2ts = stream.finish();

    // A playlist with one clip covering the whole stream, whose video stream is
    // declared VBR so the bitrate recompute has something to do.
    let mut item = ItemSpec::new("00001", 0, 10 * TICKS);
    item.videos.push(video_descriptor(VIDEO_PID, 6, 1, 3));
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(item);
    let mut playlist = parse(fixture);

    let clip_bytes = ClipFixture::new()
        .push(VIDEO_PID, &[0x1b, 0x61, 0x30, 0x00, 0x00])
        .finish();
    let mut clip_infos = BTreeMap::new();
    clip_infos.insert(
        "00001.CLPI".to_string(),
        ClipInfo::parse(&clip_bytes).unwrap(),
    );

    // Initialize without a prior demux, then mark the video stream VBR.
    playlist.initialize(&clip_infos, &BTreeMap::new(), &Settings::default());
    assert_eq!(playlist.streams.len(), 1);
    for stream in &mut playlist.sorted_streams {
        stream.is_vbr = true;
    }

    let mut reader: &[u8] = &m2ts;
    let result = demux_with_playlists(
        &mut reader,
        PlaylistSet::new("00001.M2TS".to_string(), vec![playlist]),
        DemuxOptions { full_scan: true },
    )
    .expect("demux");

    let playlist = &result.playlists[0];
    let clip = &playlist.clips[0];

    // Four PES of 300 payload bytes, all flushed.
    assert_eq!(clip.payload_bytes, 4 * 300);
    // Eight media packets, plus the PAT and the PMT: clip totals count every
    // packet whose PID has a window, declared stream or not.
    assert_eq!(clip.packet_count, 10);
    // The window runs from the clip's IN time to the last presentation offset.
    assert!(clip.packet_seconds > 0.0);
    assert!(clip.packet_seconds <= 10.0);

    // The per-clip bitrate is derived from the same numbers.
    assert!(clip.packet_bit_rate() > 0);

    // The playlist's VBR stream picked up the measurement and a bitrate.
    let video = playlist
        .sorted_streams
        .iter()
        .find(|s| matches!(s.kind, StreamKind::Video(_)))
        .expect("video stream");
    assert_eq!(video.payload_bytes, 4 * 300);
    assert!(video.bit_rate > 0);
    assert!(playlist.total_bit_rate() > 0);
}

#[test]
fn clips_outside_the_window_are_not_accounted() {
    let mut stream = common::Fixture::new();
    stream.push_pat();
    stream.push_default_pmt();
    for i in 0..4u64 {
        stream.push_video_pes((i + 1) * 3_003, common::VIDEO_PES_PAYLOAD);
    }
    let m2ts = stream.finish();

    // The clip window sits far beyond any timestamp in the stream.
    let mut item = ItemSpec::new("00001", 100 * TICKS, 110 * TICKS);
    item.videos.push(video_descriptor(VIDEO_PID, 6, 1, 3));
    let mut fixture = PlaylistFixture::new();
    fixture.push_item(item);
    let playlist = parse(fixture);

    let mut reader: &[u8] = &m2ts;
    let result = demux_with_playlists(
        &mut reader,
        PlaylistSet::new("00001.M2TS".to_string(), vec![playlist]),
        DemuxOptions { full_scan: true },
    )
    .expect("demux");

    let clip: &StreamClip = &result.playlists[0].clips[0];
    assert_eq!(clip.payload_bytes, 0);
    assert_eq!(clip.packet_count, 0);
}
