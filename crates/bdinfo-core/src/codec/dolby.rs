//! Port of `TSCodecAC3.cs` and `TSCodecTrueHD.cs`.
//!
//! Both parsers share the "core stream" model: a TrueHD or E-AC-3 frame can
//! carry an AC-3 compatible core, and the parser recurses into [`scan_ac3`] with
//! the core as the target stream. The C# code does that by calling
//! `TSCodecAC3.Scan(stream.CoreStream, ...)` after the sync-word search fails.

use crate::buffer::StreamBuffer;
use crate::codec::AudioCtx;
use crate::stream::{AudioCore, AudioMode, StreamType};

/// `AC3Bitrate`, in kbps.
const AC3_BIT_RATE: [i64; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

/// Channels declared by the 3-bit `acmod` field, LFE excluded.
const AC3_CHANNELS: [i32; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

/// `AC3ChanMap`: count the extra channels a program channel map adds.
///
/// Only bit positions 5, 6, 9, 10 and 11 are counted, and each contributes two
/// channels. That set is what the original hard-codes, so it is kept as-is.
fn channel_map(chan_map: u32) -> i32 {
    let mut channels = 0;
    for i in 0..16u32 {
        if chan_map & (1 << (15 - i)) != 0 && matches!(i, 5 | 6 | 9 | 10 | 11) {
            channels += 2;
        }
    }
    channels
}

/// Port of `TSCodecAC3.Scan`, covering AC-3, E-AC-3 and E-AC-3 secondary audio.
pub fn scan_ac3(ctx: &mut AudioCtx<'_>, buffer: &mut StreamBuffer<'_>, tag: &mut Option<String>) {
    if *ctx.is_initialized {
        return;
    }

    if let Some(sync) = buffer.read_bytes(2) {
        if sync[0] != 0x0B || sync[1] != 0x77 {
            return;
        }
    }

    let second_frame = ctx.info.channel_count > 0;

    let sr_code: u32;
    let mut frame_size: u32 = 0;
    let mut frame_size_code: u32 = 0;
    let channel_mode: u32;
    let mut lfe_on: u32;
    let mut dial_norm: u32 = 0;
    let mut dial_norm_ext: u32 = 0;
    let mut num_blocks: u32 = 0;

    let Some(hdr) = buffer.read_bytes(4) else {
        return;
    };
    let mut bsid = u32::from((hdr[3] & 0xF8) >> 3);
    buffer.seek(-4);

    if bsid <= 10 {
        buffer.skip_bytes(2, false);
        sr_code = buffer.read_bits(2, false) as u32;
        frame_size_code = buffer.read_bits(6, false) as u32;
        bsid = buffer.read_bits(5, false) as u32;
        buffer.skip_bits(3, false);

        channel_mode = buffer.read_bits(3, false) as u32;
        if channel_mode & 0x1 > 0 && channel_mode != 0x1 {
            buffer.skip_bits(2, false);
        }
        if channel_mode & 0x4 > 0 {
            buffer.skip_bits(2, false);
        }
        if channel_mode == 0x2 {
            let dsurmod = buffer.read_bits(2, false);
            if dsurmod == 0x2 {
                ctx.info.audio_mode = AudioMode::Surround;
            }
        }
        lfe_on = buffer.read_bits(1, false) as u32;
        dial_norm = buffer.read_bits(5, false) as u32;
        if buffer.read_bool(false) {
            buffer.skip_bits(8, false);
        }
        if buffer.read_bool(false) {
            buffer.skip_bits(8, false);
        }
        if buffer.read_bool(false) {
            buffer.skip_bits(7, false);
        }
        if channel_mode == 0 {
            buffer.skip_bits(5, false);
            if buffer.read_bool(false) {
                buffer.skip_bits(8, false);
            }
            if buffer.read_bool(false) {
                buffer.skip_bits(8, false);
            }
            if buffer.read_bool(false) {
                buffer.skip_bits(7, false);
            }
        }
        buffer.skip_bits(2, false);
        if bsid == 6 {
            if buffer.read_bool(false) {
                buffer.skip_bits(14, false);
            }
            if buffer.read_bool(false) {
                let dsurexmod = buffer.read_bits(2, false);
                // `dheadphonmod` is read and then discarded by the original.
                let _dheadphonmod = buffer.read_bits(2, false);
                buffer.skip_bits(10, false);
                if dsurexmod == 2 {
                    ctx.info.audio_mode = AudioMode::Extended;
                }
            }
        }
    } else {
        let frame_type = buffer.read_bits(2, false);
        buffer.skip_bits(3, false);

        // `(ReadBits4(11) + 1) << 1`: additive binds tighter than shift.
        frame_size = ((buffer.read_bits(11, false) as u32) + 1) << 1;

        sr_code = buffer.read_bits(2, false) as u32;
        if sr_code == 3 {
            let _sr_code_2 = buffer.read_bits(2, false);
            num_blocks = 3;
        } else {
            num_blocks = buffer.read_bits(2, false) as u32;
        }
        channel_mode = buffer.read_bits(3, false) as u32;
        lfe_on = buffer.read_bits(1, false) as u32;
        bsid = buffer.read_bits(5, false) as u32;
        dial_norm_ext = buffer.read_bits(5, false) as u32;

        if buffer.read_bool(false) {
            buffer.skip_bits(8, false);
        }
        if channel_mode == 0 {
            // 1+1
            buffer.skip_bits(5, false);
            if buffer.read_bool(false) {
                buffer.skip_bits(8, false);
            }
        }
        if frame_type == 1 {
            // Dependent stream: the current state becomes the AC-3 core.
            let core = AudioCore {
                stream_type: StreamType::Ac3Audio,
                bit_rate: *ctx.bit_rate,
                is_vbr: *ctx.is_vbr,
                is_initialized: *ctx.is_initialized,
                info: ctx.info.clone(),
            };
            ctx.info.core_stream = Some(Box::new(core));

            if buffer.read_bool(false) {
                let chanmap = buffer.read_bits(16, false) as u32;
                let core_info = &ctx.info.core_stream.as_ref().expect("just set").info;
                let mut channel_count = core_info.channel_count;
                channel_count += channel_map(chanmap);
                ctx.info.channel_count = channel_count;
                lfe_on = core_info.lfe as u32;
            }
        }

        let mut emdf_found = false;
        loop {
            let emdf_sync = buffer.read_bits(16, false);
            if emdf_sync == 0x5838 {
                emdf_found = true;
                break;
            }
            buffer.seek(-2);
            buffer.skip_bits(1, false);
            if buffer.position() >= buffer.len() {
                break;
            }
        }

        if emdf_found {
            let emdf_container_size = buffer.read_bits(16, false);
            let remain_after_emdf = buffer.remaining_bits() - (emdf_container_size as i64) * 8;

            let mut emdf_version = buffer.read_bits(2, false) as u32;
            if emdf_version == 3 {
                emdf_version += buffer.read_bits(2, false) as u32;
            }

            if emdf_version > 0 {
                let skip = buffer.remaining_bits() - remain_after_emdf;
                buffer.skip_bits(skip.max(0) as usize, false);
            } else {
                let temp = buffer.read_bits(3, false);
                if temp == 0x7 {
                    buffer.skip_bits(2, false);
                }

                let mut emdf_payload_id = buffer.read_bits(5, false) as u32;
                if (1..16).contains(&emdf_payload_id) {
                    if emdf_payload_id == 0x1F {
                        buffer.skip_bits(5, false);
                    }
                    emdf_payload_config(buffer);
                    let emdf_payload_size = (buffer.read_bits(8, false) as u32) * 8;
                    buffer.skip_bits(emdf_payload_size as usize + 1, false);
                }

                loop {
                    emdf_payload_id = buffer.read_bits(5, false) as u32;
                    if emdf_payload_id == 14 || buffer.position() >= buffer.len() {
                        break;
                    }
                    if emdf_payload_id == 0x1F {
                        buffer.skip_bits(5, false);
                    }
                    emdf_payload_config(buffer);
                    let emdf_payload_size = (buffer.read_bits(8, false) as u32) * 8;
                    buffer.read_bits(emdf_payload_size + 1, false);
                }

                if buffer.position() < buffer.len() && emdf_payload_id == 14 {
                    emdf_payload_config(buffer);
                    buffer.skip_bits(12, false);

                    let joc_num_objects_bits = buffer.read_bits(6, false);
                    if joc_num_objects_bits > 0 {
                        ctx.info.has_extensions = true;
                    }
                }
            }
        }
    }

    if channel_mode < 8 && ctx.info.channel_count == 0 {
        ctx.info.channel_count = AC3_CHANNELS[channel_mode as usize];
    }

    if ctx.info.audio_mode == AudioMode::Unknown {
        ctx.info.audio_mode = match channel_mode {
            0 => AudioMode::DualMono,
            2 => AudioMode::Stereo,
            _ => AudioMode::Unknown,
        };
    }

    ctx.info.sample_rate = match sr_code {
        0 => 48_000,
        1 => 44_100,
        2 => 32_000,
        _ => 0,
    };

    if bsid <= 10 {
        let f_size = (frame_size_code >> 1) as usize;
        if f_size < AC3_BIT_RATE.len() {
            *ctx.bit_rate = AC3_BIT_RATE[f_size] * 1000;
        }
    } else {
        let sample_rate = i64::from(ctx.info.sample_rate);
        *ctx.bit_rate =
            (4.0 * f64::from(frame_size) * sample_rate as f64 / f64::from(num_blocks * 256)) as i64;
        if let Some(core) = &ctx.info.core_stream {
            *ctx.bit_rate += core.bit_rate;
        }
    }

    ctx.info.lfe = lfe_on as i32;

    if ctx.stream_type != StreamType::Ac3PlusSecondaryAudio {
        match ctx.stream_type {
            StreamType::Ac3Audio => ctx.info.dial_norm = -(dial_norm as i32),
            StreamType::Ac3PlusAudio if bsid == 6 => ctx.info.dial_norm = -(dial_norm as i32),
            StreamType::Ac3PlusAudio if second_frame => {
                ctx.info.dial_norm = -(dial_norm_ext as i32);
            }
            _ => {}
        }
    }

    *ctx.is_vbr = false;
    // An E-AC-3 stream with bsid 6 in its first frame is only half parsed: the
    // original leaves it uninitialised so a later frame is read again.
    let half_parsed = ctx.stream_type == StreamType::Ac3PlusAudio && bsid == 6 && !second_frame;
    *ctx.is_initialized = !half_parsed;

    // The original never writes `tag` in this parser.
    let _ = tag;
}

/// `EmdfPayloadConfig`: walk one E-AC-3 EMDF payload configuration.
fn emdf_payload_config(buffer: &mut StreamBuffer<'_>) {
    let sample_offset_e = buffer.read_bool(false);
    if sample_offset_e {
        buffer.skip_bits(12, false);
    }

    if buffer.read_bool(false) {
        // duration
        buffer.skip_bits(11, false);
    }

    if buffer.read_bool(false) {
        // groupid
        buffer.skip_bits(2, false);
    }

    if buffer.read_bool(false) {
        buffer.skip_bits(8, false);
    }

    if buffer.read_bool(false) {
        // discard_unknown_payload
        return;
    }

    buffer.skip_bits(1, false);

    if sample_offset_e {
        return;
    }

    if buffer.read_bool(false) {
        // payload_frame_aligned
        buffer.skip_bits(9, false);
    }
}

/// Port of `TSCodecTrueHD.Scan`.
pub fn scan_truehd(
    ctx: &mut AudioCtx<'_>,
    buffer: &mut StreamBuffer<'_>,
    tag: &mut Option<String>,
) {
    let core_ready = ctx
        .info
        .core_stream
        .as_ref()
        .is_some_and(|core| core.is_initialized);
    if *ctx.is_initialized && core_ready {
        return;
    }

    let mut sync_found = false;
    let mut sync: u32 = 0;
    let len = buffer.len();
    for _ in 0..len {
        let Some(byte) = buffer.read_byte_plain() else {
            break;
        };
        sync = (sync << 8) + u32::from(byte);
        if sync == 0xF872_6FBA {
            sync_found = true;
            break;
        }
    }

    if !sync_found {
        *tag = Some("CORE".to_string());

        let core = ctx.info.core_stream.get_or_insert_with(|| {
            Box::new(AudioCore {
                stream_type: StreamType::Ac3Audio,
                ..AudioCore::default()
            })
        });
        if core.is_initialized {
            return;
        }

        buffer.begin_read();
        let mut core_ctx = AudioCtx {
            stream_type: StreamType::Ac3Audio,
            bit_rate: &mut core.bit_rate,
            is_vbr: &mut core.is_vbr,
            is_initialized: &mut core.is_initialized,
            info: &mut core.info,
        };
        scan_ac3(&mut core_ctx, buffer, tag);
        return;
    }

    *tag = Some("HD".to_string());

    let ratebits = buffer.read_bits(4, false) as u32;
    if ratebits != 0xF {
        let base = if ratebits & 8 > 0 { 44_100 } else { 48_000 };
        ctx.info.sample_rate = base << (ratebits & 7);
    }
    buffer.skip_bits(15, false);

    ctx.info.channel_count = 0;
    ctx.info.lfe = 0;
    if buffer.read_bool(false) {
        ctx.info.lfe += 1;
    }
    let channel_steps = [1, 2, 2, 1, 1, 2, 2, 2, 2];
    for step in channel_steps {
        if buffer.read_bool(false) {
            ctx.info.channel_count += step;
        }
    }
    if buffer.read_bool(false) {
        ctx.info.lfe += 1;
    }
    if buffer.read_bool(false) {
        ctx.info.channel_count += 1;
    }
    if buffer.read_bool(false) {
        ctx.info.channel_count += 2;
    }

    buffer.skip_bits(49, false);

    let peak_bitrate = buffer.read_bits(15, false) as u32;
    let peak_bitrate = (i64::from(peak_bitrate) * i64::from(ctx.info.sample_rate)) >> 4;
    let peak_bitdepth = peak_bitrate as f64
        / f64::from(ctx.info.channel_count + ctx.info.lfe)
        / f64::from(ctx.info.sample_rate);

    ctx.info.bit_depth = if peak_bitdepth > 14.0 { 24 } else { 16 };

    buffer.skip_bits(79, false);

    let has_extensions = buffer.read_bool(false);
    let num_extensions = (buffer.read_bits(4, false) as u32) * 2 + 1;
    let mut has_content = buffer.read_bits(4, false) != 0;

    if has_extensions {
        for _ in 0..num_extensions {
            if buffer.read_bits(8, false) != 0 {
                has_content = true;
            }
        }

        if has_content {
            ctx.info.has_extensions = true;
        }
    }

    *ctx.is_vbr = true;
    if ctx
        .info
        .core_stream
        .as_ref()
        .is_some_and(|core| core.is_initialized)
    {
        *ctx.is_initialized = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::testbits::BitWriter;
    use crate::stream::{AudioInfo, Stream};

    fn audio_stream(ty: StreamType) -> Stream {
        Stream::new(0x1100, ty)
    }

    #[test]
    fn channel_map_counts_only_the_extension_positions() {
        assert_eq!(channel_map(0), 0);
        // Bit 15 (i = 0) is not one of the counted positions.
        assert_eq!(channel_map(0x8000), 0);
        // i = 5 -> bit 10, i = 6 -> bit 9.
        assert_eq!(channel_map(0x0400), 2);
        assert_eq!(channel_map(0x0200), 2);
        assert_eq!(channel_map(0x0600), 4);
        // Bits 8..10 are i = 7, 6, 5, so only two of them count.
        assert_eq!(channel_map(0x0700), 4);
        // i = 9, 10, 11 -> bits 6, 5, 4.
        assert_eq!(channel_map(0x0070), 6);
        assert_eq!(channel_map(0x0010), 2);
        assert_eq!(channel_map(0x1000), 0);
    }

    #[test]
    fn ac3_rejects_a_foreign_sync_word() {
        let mut stream = audio_stream(StreamType::Ac3Audio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let payload = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_ac3(&mut ctx, &mut buffer, &mut tag);
        assert!(!*ctx.is_initialized);
        assert_eq!(*ctx.bit_rate, 0);
    }

    /// A byte-aligned AC-3 frame header: 48 kHz, 32 kbps, 2/0, dialnorm 27.
    fn ac3_header() -> Vec<u8> {
        let mut w = BitWriter::new();
        w.put(0x0B77, 16) // syncword
            .put(0, 16) // crc1
            .put(0, 2) // fscod = 0 -> 48 kHz
            .put(0, 6) // frmsizecod = 0 -> 32 kbps
            .put(8, 5) // bsid = 8
            .put(0, 3) // bsmod
            .put(2, 3) // acmod = 2 -> 2/0
            .put(0, 2) // dsurmod
            .put(0, 1) // lfeon
            .put(27, 5) // dialnorm
            .put(0, 1) // compre
            .put(0, 1) // langcode
            .put(0, 1) // audprodi
            .put(0, 2); // reserved
        w.bytes()
    }

    #[test]
    fn ac3_reads_a_real_style_frame_header() {
        let payload = ac3_header();
        assert_eq!(payload.len(), 8);

        let mut stream = audio_stream(StreamType::Ac3Audio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_ac3(&mut ctx, &mut buffer, &mut tag);

        assert_eq!(ctx.info.sample_rate, 48_000);
        assert_eq!(ctx.info.channel_count, 2);
        assert_eq!(ctx.info.lfe, 0);
        assert_eq!(ctx.info.dial_norm, -27);
        assert_eq!(*ctx.bit_rate, 32_000);
        assert!(*ctx.is_initialized);
        assert!(!*ctx.is_vbr);
    }

    #[test]
    fn truehd_falls_back_to_the_ac3_core() {
        // No 0xF8726FBA anywhere, so the payload is treated as an AC-3 core.
        // The padding keeps `ReadBytes(4)` inside the buffer.
        let mut payload = ac3_header();
        payload.extend_from_slice(&[0u8; 8]);
        let mut stream = audio_stream(StreamType::Ac3TrueHdAudio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_truehd(&mut ctx, &mut buffer, &mut tag);

        assert_eq!(tag.as_deref(), Some("CORE"));
        let core = ctx.info.core_stream.as_ref().expect("core stream created");
        assert_eq!(core.stream_type, StreamType::Ac3Audio);
        assert_eq!(core.bit_rate, 32_000);
        assert!(core.is_initialized);
        // The outer stream stays uninitialised: its own frame was never found.
        assert!(!*ctx.is_initialized);
    }

    #[test]
    fn default_audio_info_is_empty() {
        assert_eq!(AudioInfo::default().channel_count, 0);
    }
}
