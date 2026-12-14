//! Port of `TSCodecDTS.cs` and `TSCodecDTSHD.cs`.
//!
//! DTS-HD shares the core model with Dolby: when the 16-bit HD sync
//! (`0x64582025`) is absent the payload is handed to the plain DTS parser as an
//! embedded core.

use crate::buffer::StreamBuffer;
use crate::codec::AudioCtx;
use crate::stream::{AudioCore, AudioMode, StreamType};

/// `DcaSampleRates`: index 0 is "no sample rate", not 0 Hz.
const DCA_SAMPLE_RATES: [i32; 16] = [
    0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000, 48_000, 96_000,
    192_000,
];

/// `DcaBitRates`. The final three entries are sentinels, not rates: 1 = open,
/// 2 = variable, 3 = lossless.
const DCA_BIT_RATES: [i64; 31] = [
    32_000, 56_000, 64_000, 96_000, 112_000, 128_000, 192_000, 224_000, 256_000, 320_000, 384_000,
    448_000, 512_000, 576_000, 640_000, 768_000, 896_000, 1_024_000, 1_152_000, 1_280_000,
    1_344_000, 1_408_000, 1_411_200, 1_472_000, 1_509_000, 1_920_000, 2_048_000, 3_072_000,
    3_840_000, 1, 2,
];

/// `DcaBitsPerSample`.
const DCA_BITS_PER_SAMPLE: [i32; 7] = [16, 16, 20, 20, 0, 24, 24];

/// `TSCodecDTSHD.SampleRates`.
const HD_SAMPLE_RATES: [i32; 16] = [
    0x1F40, 0x3E80, 0x7D00, 0x0FA00, 0x1F400, 0x5622, 0x0AC44, 0x15888, 0x2B110, 0x56220, 0x2EE0,
    0x5DC0, 0x0BB80, 0x17700, 0x2EE00, 0x5DC00,
];

/// Port of `TSCodecDTS.Scan`.
///
/// `bitrate` is the PES-level estimate the demuxer hands in; for the "open"
/// bitrate code it becomes the stream bitrate, exactly as the original does.
pub fn scan_dts(
    ctx: &mut AudioCtx<'_>,
    buffer: &mut StreamBuffer<'_>,
    bitrate: i64,
    tag: &mut Option<String>,
) {
    if *ctx.is_initialized {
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
        if sync == 0x7FFE_8001 {
            sync_found = true;
            break;
        }
    }
    if !sync_found {
        return;
    }

    buffer.skip_bits(6, false);
    let crc_present = buffer.read_bits(1, false);
    buffer.skip_bits(7, false);
    let frame_size = buffer.read_bits(14, false);
    if frame_size < 95 {
        return;
    }
    buffer.skip_bits(6, false);
    let sample_rate_code = buffer.read_bits(4, false) as usize;
    if sample_rate_code >= DCA_SAMPLE_RATES.len() {
        return;
    }
    let bit_rate_code = buffer.read_bits(5, false) as usize;
    if bit_rate_code >= DCA_BIT_RATES.len() {
        return;
    }
    buffer.skip_bits(8, false);
    let ext_coding = buffer.read_bits(1, false);
    buffer.skip_bits(1, false);
    let lfe = buffer.read_bits(2, false);
    buffer.skip_bits(1, false);
    if crc_present == 1 {
        buffer.skip_bits(16, false);
    }
    buffer.skip_bits(7, false);
    let source_pcm_res = buffer.read_bits(3, false) as usize;
    buffer.skip_bits(2, false);
    let dialog_norm = buffer.read_bits(4, false) as i32;
    if source_pcm_res >= DCA_BITS_PER_SAMPLE.len() {
        return;
    }
    buffer.skip_bits(4, false);
    let total_channels = buffer.read_bits(3, false) as i32 + 1 + ext_coding as i32;

    ctx.info.sample_rate = DCA_SAMPLE_RATES[sample_rate_code];
    ctx.info.channel_count = total_channels;
    ctx.info.lfe = i32::from(lfe > 0);
    ctx.info.bit_depth = DCA_BITS_PER_SAMPLE[source_pcm_res];
    ctx.info.dial_norm = -dialog_norm;
    if source_pcm_res & 0x1 == 0x1 {
        ctx.info.audio_mode = AudioMode::Extended;
    }

    *ctx.bit_rate = DCA_BIT_RATES[bit_rate_code];
    match *ctx.bit_rate {
        1 => {
            if bitrate > 0 {
                *ctx.bit_rate = bitrate;
                *ctx.is_vbr = false;
                *ctx.is_initialized = true;
            } else {
                *ctx.bit_rate = 0;
            }
        }
        2 | 3 => {
            *ctx.is_vbr = true;
            *ctx.is_initialized = true;
        }
        _ => {
            *ctx.is_vbr = false;
            *ctx.is_initialized = true;
        }
    }

    let _ = tag;
}

/// Port of `TSCodecDTSHD.Scan`.
pub fn scan_dts_hd(
    ctx: &mut AudioCtx<'_>,
    buffer: &mut StreamBuffer<'_>,
    bitrate: i64,
    tag: &mut Option<String>,
) {
    let core_ready = ctx
        .info
        .core_stream
        .as_ref()
        .is_some_and(|core| core.is_initialized);
    if *ctx.is_initialized && (ctx.stream_type == StreamType::DtsHdSecondaryAudio || core_ready) {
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
        if sync == 0x6458_2025 {
            sync_found = true;
            break;
        }
    }

    if !sync_found {
        *tag = Some("CORE".to_string());

        let core = ctx.info.core_stream.get_or_insert_with(|| {
            Box::new(AudioCore {
                stream_type: StreamType::DtsAudio,
                ..AudioCore::default()
            })
        });
        if core.is_initialized {
            return;
        }

        buffer.begin_read();
        let mut core_ctx = AudioCtx {
            stream_type: StreamType::DtsAudio,
            bit_rate: &mut core.bit_rate,
            is_vbr: &mut core.is_vbr,
            is_initialized: &mut core.is_initialized,
            info: &mut core.info,
        };
        scan_dts(&mut core_ctx, buffer, bitrate, tag);
        return;
    }

    *tag = Some("HD".to_string());

    buffer.skip_bits(8, false);
    let nu_sub_stream_index = buffer.read_bits(2, false) as usize;
    let blown_up_header = buffer.read_bool(false);

    buffer.skip_bits(if blown_up_header { 32 } else { 24 }, false);

    let mut nu_num_assets = 1usize;
    let static_fields_present = buffer.read_bool(false);
    if static_fields_present {
        buffer.skip_bits(5, false);

        if buffer.read_bool(false) {
            buffer.skip_bits(36, false);
        }
        let nu_num_audio_present = buffer.read_bits(3, false) as usize + 1;
        nu_num_assets = buffer.read_bits(3, false) as usize + 1;

        // `nuActiveExSsMask` is read but never used afterwards.
        for _ in 0..nu_num_audio_present {
            buffer.read_bits((nu_sub_stream_index + 1) as u32, false);
        }
        for _ in 0..nu_num_audio_present {
            for j in 0..=nu_sub_stream_index {
                if (j + 1) % 2 == 1 {
                    buffer.skip_bits(8, false);
                }
            }
        }
        if buffer.read_bool(false) {
            buffer.skip_bits(2, false);
            let nu_bits4_mix_out_mask = (buffer.read_bits(2, false) as usize) * 4 + 4;
            let nu_num_mix_out_configs = buffer.read_bits(2, false) as usize + 1;
            for _ in 0..nu_num_mix_out_configs {
                buffer.read_bits(nu_bits4_mix_out_mask as u32, false);
            }
        }
    }

    // `assetSizes` is filled in but only the read itself matters here.
    for _ in 0..nu_num_assets {
        if blown_up_header {
            buffer.read_bits(20, false);
        } else {
            buffer.read_bits(16, false);
        }
    }

    for _ in 0..nu_num_assets {
        buffer.skip_bits(12, false);
        if static_fields_present {
            if buffer.read_bool(false) {
                buffer.skip_bits(4, false);
            }
            if buffer.read_bool(false) {
                buffer.skip_bits(24, false);
            }
            if buffer.read_bool(false) {
                let nu_info_text_byte_size = buffer.read_bits(10, false) as usize + 1;
                for _ in 0..nu_info_text_byte_size {
                    buffer.read_bits(8, false);
                }
            }
            let nu_bit_resolution = buffer.read_bits(5, false) as i32 + 1;
            let nu_max_sample_rate = buffer.read_bits(4, false) as usize;
            let nu_total_num_chs = buffer.read_bits(8, false) as i32 + 1;

            let mut nu_spkr_activity_mask: u32 = 0;
            if buffer.read_bool(false) {
                if nu_total_num_chs > 2 {
                    buffer.skip_bits(1, false);
                }
                if nu_total_num_chs > 6 {
                    buffer.skip_bits(1, false);
                }
                if buffer.read_bool(false) {
                    let mut nu_num_bits4_sa_mask = buffer.read_bits(2, false) as usize;
                    nu_num_bits4_sa_mask = nu_num_bits4_sa_mask * 4 + 4;
                    nu_spkr_activity_mask =
                        buffer.read_bits(nu_num_bits4_sa_mask as u32, false) as u32;
                }
            }

            ctx.info.sample_rate = HD_SAMPLE_RATES[nu_max_sample_rate.min(15)];
            ctx.info.bit_depth = nu_bit_resolution;

            ctx.info.lfe = 0;
            if nu_spkr_activity_mask & 0x8 == 0x8 {
                ctx.info.lfe += 1;
            }
            if nu_spkr_activity_mask & 0x1000 == 0x1000 {
                ctx.info.lfe += 1;
            }
            ctx.info.channel_count = nu_total_num_chs - ctx.info.lfe;
        }

        if nu_num_assets > 1 {
            // The original bails out of the loop once a non-asset-only frame is
            // seen; kept verbatim.
            break;
        }
    }

    // Look for DTS:X, announced by an XLL/XBR/XSA/X96k/XXch/Xch extension
    // followed by the 0x02000850 pattern.
    let mut temp2: u32 = 0;
    while buffer.position() < buffer.len() && !ctx.info.has_extensions {
        let Some(byte) = buffer.read_byte_plain() else {
            break;
        };
        temp2 = (temp2 << 8) + u32::from(byte);

        if matches!(
            temp2,
            0x41A2_9547 | 0x655E_315E | 0x0A80_1921 | 0x1D95_F262 | 0x4700_4A03 | 0x5A5A_5A5A
        ) {
            let mut temp3: u32 = 0;
            while buffer.position() < buffer.len() {
                let Some(next) = buffer.read_byte_plain() else {
                    break;
                };
                temp3 = (temp3 << 8) + u32::from(next);
                if temp3 == 0x0200_0850 {
                    ctx.info.has_extensions = true;
                    break;
                }
            }
        }
    }

    if let Some(core) = &ctx.info.core_stream {
        if core.info.audio_mode == AudioMode::Extended && ctx.info.channel_count == 5 {
            ctx.info.audio_mode = AudioMode::Extended;
        }
    }

    if ctx.stream_type == StreamType::DtsHdMasterAudio {
        *ctx.is_vbr = true;
        *ctx.is_initialized = true;
    } else if bitrate > 0 {
        *ctx.is_vbr = false;
        *ctx.bit_rate = bitrate;
        if let Some(core) = &ctx.info.core_stream {
            *ctx.bit_rate += core.bit_rate;
            *ctx.is_initialized = true;
        }
        *ctx.is_initialized = *ctx.bit_rate > 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::Stream;

    #[test]
    fn dts_open_bitrate_uses_the_pes_estimate() {
        // Build a 96-bit header: syncword then the fields scan_dts reads.
        let mut bits: Vec<bool> = Vec::new();
        let mut push = |value: u64, count: u32| {
            for i in (0..count).rev() {
                bits.push((value >> i) & 1 == 1);
            }
        };
        push(0x7FFE_8001, 32); // sync
        push(0, 6); // ftype etc.
        push(0, 1); // crc present
        push(0, 7); // nblks
        push(96, 14); // frame size, must be >= 95
        push(0, 6); // amode
        push(13, 4); // sample rate 48 kHz
        push(29, 5); // bitrate code 29 == "open"
        push(0, 8);
        push(0, 1); // ext coding
        push(0, 1);
        push(0, 2); // lfe
        push(0, 1);
        push(0, 7);
        push(5, 3); // source pcm res -> 24 bit
        push(0, 2);
        push(0, 4); // dialog norm
        push(0, 4);
        push(4, 3); // 5 channels after +1

        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, bit) in bits.iter().enumerate() {
            if *bit {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }

        let mut stream = Stream::new(0x1100, StreamType::DtsAudio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&bytes);
        buffer.begin_read();
        let mut tag = None;
        scan_dts(&mut ctx, &mut buffer, 1_509_000, &mut tag);

        assert_eq!(ctx.info.sample_rate, 48_000);
        assert_eq!(ctx.info.bit_depth, 24);
        assert_eq!(ctx.info.channel_count, 5);
        assert_eq!(*ctx.bit_rate, 1_509_000);
        assert!(!*ctx.is_vbr);
        assert!(*ctx.is_initialized);
    }

    #[test]
    fn dts_lossless_code_is_vbr_without_a_rate() {
        let mut bits: Vec<bool> = Vec::new();
        let mut push = |value: u64, count: u32| {
            for i in (0..count).rev() {
                bits.push((value >> i) & 1 == 1);
            }
        };
        push(0x7FFE_8001, 32);
        push(0, 6);
        push(0, 1);
        push(0, 7);
        push(96, 14);
        push(0, 6);
        push(13, 4);
        push(30, 5); // variable bitrate sentinel
        push(0, 8);
        push(0, 1);
        push(0, 1);
        push(0, 2);
        push(0, 1);
        push(0, 7);
        push(0, 3);
        push(0, 2);
        push(0, 4);
        push(0, 4);
        push(4, 3);

        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, bit) in bits.iter().enumerate() {
            if *bit {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }

        let mut stream = Stream::new(0x1100, StreamType::DtsAudio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&bytes);
        buffer.begin_read();
        let mut tag = None;
        scan_dts(&mut ctx, &mut buffer, 0, &mut tag);

        assert!(*ctx.is_vbr);
        assert!(*ctx.is_initialized);
    }
}
