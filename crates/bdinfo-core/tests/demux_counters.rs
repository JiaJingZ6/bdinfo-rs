//! Differential tests for per-PID `payload_bytes` and `packet_count`.
//!
//! Two independent ways of arriving at the same numbers:
//!
//! 1. **Fixtures with analytically known totals** — the builder writes exactly
//!    `n` PES payload bytes per stream, so the expected values are hand-checked
//!    against the accounting rules in `TSStreamFile.cs`.
//! 2. **A header-derived oracle** — walks the same bytes but derives payload
//!    from `PES_packet_length - 3 - PES_header_data_length` instead of from the
//!    byte-transfer accounting the demuxer performs. Agreement between the two
//!    means the transfer bookkeeping is not fooling itself.
//!
//! Fixtures use 192-byte packets (4-byte timestamp + 188-byte TS packet), which
//! is what Blu-ray `.m2ts` actually is, and what the original parser assumes.
//!
//! Payload sizes are kept above one packet on purpose: a single-packet PES hits
//! a documented quirk in the original's window flushing (see
//! [`trailing_single_packet_pes_loses_its_payload`]).

use std::collections::BTreeMap;

use bdinfo_core::demux::{demux_reader, DemuxOptions, DemuxResult};
use bdinfo_core::stream::StreamType;

mod common;

use common::{Fixture, AUDIO_PES_PAYLOAD, AUDIO_PID, TS_HEADER, VIDEO_PES_PAYLOAD, VIDEO_PID};

fn demux(bytes: &[u8]) -> DemuxResult {
    let mut reader = bytes;
    demux_reader(&mut reader, DemuxOptions::default()).expect("demux")
}

/// Independent oracle: derive payload from the PES headers themselves.
///
/// Returns `(packets, payload_bytes)` per PID. Packets are counted from the TS
/// headers, payload from `PES_packet_length - 3 - PES_header_data_length`, which
/// is a different route to the same quantity than the demuxer's transfer
/// accounting.
fn oracle(bytes: &[u8]) -> BTreeMap<u16, (u64, u64)> {
    let mut out: BTreeMap<u16, (u64, u64)> = BTreeMap::new();

    for unit in bytes.chunks_exact(192) {
        let packet = &unit[4..];
        assert_eq!(packet[0], 0x47, "fixture lost sync");

        let pid = (u16::from(packet[1] & 0x1F) << 8) | u16::from(packet[2]);
        let pusi = (packet[1] & 0x40) != 0;
        let afc = (packet[3] >> 4) & 0x03;

        let entry = out.entry(pid).or_insert((0, 0));
        entry.0 += 1;

        let payload_start = if afc & 0x02 != 0 {
            TS_HEADER + 1 + usize::from(packet[TS_HEADER])
        } else {
            TS_HEADER
        };
        if payload_start >= packet.len() || !pusi {
            continue;
        }

        // Only media PIDs carry PES; skip the PSI sections.
        let stream_id = packet[payload_start + 3];
        if !matches!(stream_id, 0xBD | 0xE0..=0xEF) {
            continue;
        }

        let pes_len =
            (usize::from(packet[payload_start + 4]) << 8) | usize::from(packet[payload_start + 5]);
        let header_data_len = usize::from(packet[payload_start + 8]);

        assert!(pes_len > 0, "fixture must use bounded PES packets");
        entry.1 += (pes_len - 3 - header_data_len) as u64;
    }

    out
}

#[test]
fn counts_payload_and_packets_per_pid() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();

    for i in 0..4u64 {
        fx.push_video_pes((i + 1) * 3_003, VIDEO_PES_PAYLOAD);
        fx.push_audio_pes(AUDIO_PES_PAYLOAD);
        fx.push_audio_pes(AUDIO_PES_PAYLOAD);
    }

    let result = demux(&fx.finish());

    let video = &result.streams[&VIDEO_PID];
    assert_eq!(video.stream_type, StreamType::AvcVideo);
    assert_eq!(video.payload_bytes, 4 * VIDEO_PES_PAYLOAD as u64);
    // 300 payload bytes + 14 header bytes = 314, so two packets per PES.
    assert_eq!(video.packet_count, 8);

    let audio = &result.streams[&AUDIO_PID];
    assert_eq!(audio.stream_type, StreamType::Ac3Audio);
    assert_eq!(audio.payload_bytes, 8 * AUDIO_PES_PAYLOAD as u64);
    assert_eq!(audio.packet_count, 16);

    // PSI packets are counted by the parser but never surface as streams.
    assert_eq!(result.streams.len(), 2);
}

#[test]
fn payload_matches_header_derived_oracle() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();

    // Mixed sizes, including ones that need three packets.
    fx.push_video_pes(9_000, 300);
    fx.push_audio_pes(300);
    fx.push_video_pes(18_000, 220);
    fx.push_audio_pes(90);
    fx.push_video_pes(27_000, 400);

    let bytes = fx.finish();
    let result = demux(&bytes);
    let expected = oracle(&bytes);

    for (pid, (packets, payload)) in expected {
        let Some(stream) = result.streams.get(&pid) else {
            continue;
        };
        assert_eq!(
            stream.packet_count, packets,
            "packet count for PID {pid:#06X}"
        );
        assert_eq!(
            stream.payload_bytes, payload,
            "payload bytes for PID {pid:#06X}"
        );
    }

    assert_eq!(result.streams[&VIDEO_PID].payload_bytes, 300 + 220 + 400);
    assert_eq!(result.streams[&AUDIO_PID].payload_bytes, 300 + 90);
}

#[test]
fn padding_bytes_are_not_counted_as_payload() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    // 200 payload bytes: one full packet plus 30 bytes padded out with an
    // adaptation field, so the stuffing must be excluded.
    fx.push_video_pes(9_000, 200);
    fx.push_video_pes(18_000, 200);

    let result = demux(&fx.finish());
    let video = &result.streams[&VIDEO_PID];

    assert_eq!(video.payload_bytes, 400);
    assert_eq!(video.packet_count, 4);
}

#[test]
fn trailing_single_packet_pes_loses_its_payload() {
    // A 170-byte payload fits one packet exactly (184 - 14 header bytes).
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    fx.push_video_pes(9_000, 170);
    fx.push_video_pes(18_000, 170);

    let bytes = fx.finish();
    let result = demux(&bytes);
    let video = &result.streams[&VIDEO_PID];

    // Quirk preserved from the original: the second PES's packet is counted by
    // the flush that drains the first PES's bytes, leaving a trailing window
    // with payload but zero packets. The `WindowPackets != 0` guard then skips
    // it, so the final PES's 170 payload bytes are never accounted for while
    // both packets still are.
    assert_eq!(video.payload_bytes, 170);
    assert_eq!(video.packet_count, 2);
    // The true payload is 340, which is what the header-derived oracle reports.
    assert_eq!(oracle(&bytes)[&VIDEO_PID].1, 340);
}

#[test]
fn file_without_a_video_stream_never_flushes() {
    let mut fx = Fixture::new();
    fx.push_pat();
    // Audio-only program: no video stream is ever declared.
    fx.push_pmt(&[(0x81, AUDIO_PID)]);
    for _ in 0..4 {
        fx.push_audio_pes(AUDIO_PES_PAYLOAD);
    }

    let result = demux(&fx.finish());
    let audio = &result.streams[&AUDIO_PID];

    // Flushes only ever originate from video PTS parsing and from an
    // end-of-file loop over declared video streams, so nothing moves: both
    // counters stay zero even though eight packets were parsed.
    assert_eq!(audio.payload_bytes, 0);
    assert_eq!(audio.packet_count, 0);
    assert_eq!(audio.packet_size(), 0);
}

#[test]
fn declared_video_stream_is_enough_to_flush_audio() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    // No video packets at all, but the PMT declares a video PID.
    for _ in 0..4 {
        fx.push_audio_pes(AUDIO_PES_PAYLOAD);
    }

    let result = demux(&fx.finish());
    let audio = &result.streams[&AUDIO_PID];

    // The end-of-file pass iterates declared video streams, and each iteration
    // drains every eligible window, audio included.
    assert_eq!(audio.payload_bytes, 4 * AUDIO_PES_PAYLOAD as u64);
    assert_eq!(audio.packet_count, 8);
}

#[test]
fn diagnostics_record_one_sample_per_flush() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    for i in 0..3u64 {
        fx.push_video_pes((i + 1) * 3_003, VIDEO_PES_PAYLOAD);
    }

    let result = demux(&fx.finish());
    let samples = &result.diagnostics[&VIDEO_PID];

    // PES 1 establishes the first PTS, so the window it filled is drained by
    // PES 2's timestamp; the third sample comes from the end-of-file pass.
    assert_eq!(samples.len(), 3);
    for sample in samples {
        assert_eq!(sample.bytes, VIDEO_PES_PAYLOAD as u64);
    }
    // A PUSI packet is counted into the window before that window is drained,
    // so each sample carries the next PES's first packet as well.
    let packets: Vec<u64> = samples.iter().map(|s| s.packets).collect();
    assert_eq!(packets, vec![3, 2, 1]);
    assert_eq!(packets.iter().sum::<u64>(), 6);

    assert!(samples[0].marker < samples[1].marker);
    // The end-of-file pass reuses the last PTS, so the final two samples share
    // a marker; it is the extra flush that matters, not a new timestamp.
    assert_eq!(samples[1].marker, samples[2].marker);
}

#[test]
fn audio_windows_flush_on_video_pts() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    fx.push_video_pes(9_000, VIDEO_PES_PAYLOAD);
    fx.push_audio_pes(AUDIO_PES_PAYLOAD);
    fx.push_audio_pes(AUDIO_PES_PAYLOAD);
    fx.push_video_pes(18_000, VIDEO_PES_PAYLOAD);

    let result = demux(&fx.finish());
    let audio = &result.streams[&AUDIO_PID];

    assert_eq!(audio.payload_bytes, 2 * AUDIO_PES_PAYLOAD as u64);
    assert_eq!(audio.packet_count, 4);

    // The diagnostics list exists for every declared stream but only video
    // ever gains samples.
    assert!(result
        .diagnostics
        .get(&AUDIO_PID)
        .is_some_and(Vec::is_empty));
}

#[test]
fn packets_before_the_pmt_are_counted_but_dropped() {
    let mut fx = Fixture::new();
    fx.push_pat();
    // Media before the PMT: no stream object exists yet, so payload is dropped.
    fx.push_video_pes(9_000, VIDEO_PES_PAYLOAD);
    fx.push_default_pmt();
    fx.push_video_pes(18_000, VIDEO_PES_PAYLOAD);
    fx.push_video_pes(27_000, VIDEO_PES_PAYLOAD);

    let result = demux(&fx.finish());
    let video = &result.streams[&VIDEO_PID];

    assert_eq!(video.payload_bytes, 2 * VIDEO_PES_PAYLOAD as u64);
    // All three PES worth of packets are counted, including the early pair.
    assert_eq!(video.packet_count, 6);
}

#[test]
fn packet_size_uses_the_192_byte_arrival_unit() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    fx.push_video_pes(9_000, VIDEO_PES_PAYLOAD);
    fx.push_video_pes(18_000, VIDEO_PES_PAYLOAD);

    let result = demux(&fx.finish());
    let video = &result.streams[&VIDEO_PID];
    // `PacketSize` is PacketCount * 192 in the original, even though the TS
    // packet itself is 188 bytes.
    assert_eq!(video.packet_size(), 4 * 192);
}

#[test]
fn reports_full_file_size() {
    let mut fx = Fixture::new();
    fx.push_pat();
    fx.push_default_pmt();
    fx.push_video_pes(9_000, VIDEO_PES_PAYLOAD);
    fx.push_video_pes(18_000, VIDEO_PES_PAYLOAD);

    let bytes = fx.finish();
    let result = demux(&bytes);
    assert_eq!(result.size, bytes.len() as u64);
    assert_eq!(result.size % 192, 0);
}
