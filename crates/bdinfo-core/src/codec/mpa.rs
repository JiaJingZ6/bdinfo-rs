//! Port of `TSCodecMPA.cs`, `TSCodecAAC.cs` and `TSCodecLPCM.cs`.
//!
//! These three are the "pure header" parsers: every value comes from the first
//! few bytes of the frame, with no sync search beyond the initial word.

use crate::buffer::StreamBuffer;
use crate::codec::AudioCtx;
use crate::stream::AudioMode;

/// `MPABitrate[version][layer][bitrate_index]`, in kbps.
///
/// Layers are indexed the way the original does: 1 = Layer III, 2 = Layer II,
/// 3 = Layer I, 0 = reserved.
const MPA_BIT_RATE: [[[i64; 16]; 4]; 4] = [
    // MPEG Version 2.5
    [
        [0; 16],
        [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ],
        [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0,
        ],
    ],
    // reserved
    [[0; 16], [0; 16], [0; 16], [0; 16]],
    // MPEG Version 2
    [
        [0; 16],
        [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ],
        [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0,
        ],
    ],
    // MPEG Version 1
    [
        [0; 16],
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0,
        ],
        [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0,
        ],
    ],
];

/// `MPASampleRate[version][index]`.
const MPA_SAMPLE_RATE: [[i32; 4]; 4] = [
    [11_025, 12_000, 8_000, 0],
    [0, 0, 0, 0],
    [22_050, 24_000, 16_000, 0],
    [44_100, 48_000, 32_000, 0],
];

/// `MPAChannelModes`, matching the 2-bit channel mode field.
const MPA_CHANNEL_MODES: [AudioMode; 4] = [
    AudioMode::Stereo,
    AudioMode::JointStereo,
    AudioMode::DualMono,
    AudioMode::Mono,
];

/// `MPAChannels`, matching the 2-bit channel mode field.
const MPA_CHANNELS: [i32; 4] = [2, 2, 2, 1];

/// `MPAVersion`, indexed by the 2-bit audio version ID.
const MPA_VERSION: [&str; 4] = ["MPEG 2.5", "Unknown MPEG", "MPEG 2", "MPEG 1"];

/// `MPALayer`, indexed by the 2-bit layer field.
const MPA_LAYER: [&str; 4] = ["Unknown Layer", "Layer III", "Layer II", "Layer I"];

/// Port of `TSCodecMPA.Scan`.
pub fn scan_mpa(ctx: &mut AudioCtx<'_>, buffer: &mut StreamBuffer<'_>) {
    if *ctx.is_initialized {
        return;
    }

    let sync_word = buffer.read_bits(11, false) << 5;
    if sync_word != 0b1111_1111_1110_0000 {
        return;
    }

    let audio_version_id = buffer.read_bits(2, false) as usize;
    let layer_index = buffer.read_bits(2, false) as usize;
    let _protection_bit = buffer.read_bool(false);
    let bitrate_index = buffer.read_bits(4, false) as usize;
    let sampling_rate_index = buffer.read_bits(2, false) as usize;
    let _padding = buffer.read_bool(false);
    let _private_bit = buffer.read_bool(false);
    let channel_mode = buffer.read_bits(2, false) as usize;
    let _mode_extension = buffer.read_bits(2, false);
    let _copyright_bit = buffer.read_bool(false);
    let _original_bit = buffer.read_bool(false);
    let _emphasis = buffer.read_bits(2, false);

    *ctx.bit_rate = MPA_BIT_RATE[audio_version_id][layer_index][bitrate_index] * 1000;
    ctx.info.sample_rate = MPA_SAMPLE_RATE[audio_version_id][sampling_rate_index];
    ctx.info.audio_mode = MPA_CHANNEL_MODES[channel_mode];

    ctx.info.channel_count = MPA_CHANNELS[channel_mode];
    ctx.info.lfe = 0;

    ctx.info.extended_name = Some(format!(
        "{} {}",
        MPA_VERSION[audio_version_id], MPA_LAYER[layer_index]
    ));

    *ctx.is_vbr = false;
    *ctx.is_initialized = true;
}

/// `AacID`, indexed by the 1-bit audio version ID.
const AAC_ID: [&str; 2] = ["MPEG-4", "MPEG-2"];

/// `AacSampleRates`.
const AAC_SAMPLE_RATES: [i32; 31] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350, 0, 0, 57_600, 51_200, 40_000, 38_400, 34_150, 28_800, 25_600, 20_000, 19_200, 17_075,
    14_400, 12_800, 9_600, 0, 0, 0,
];

/// `AacChannels`, matching the 3-bit channel configuration field.
const AAC_CHANNELS: [i32; 8] = [0, 1, 2, 3, 4, 5, 6, 8];

/// `AacChannelModes`, matching the 3-bit channel configuration field.
const AAC_CHANNEL_MODES: [AudioMode; 8] = [
    AudioMode::Unknown,
    AudioMode::Mono,
    AudioMode::Stereo,
    AudioMode::Extended,
    AudioMode::Surround,
    AudioMode::Surround,
    AudioMode::Surround,
    AudioMode::Surround,
];

/// `GetAacProfile`: the object type to display name map.
fn aac_profile(profile_type: u32) -> &'static str {
    match profile_type {
        0 => "AAC Main",
        1 => "AAC LC",
        2 => "AAC SSR",
        3 => "AAC LTP",
        16 => "ER AAC LC",
        18 => "ER AAC LTP",
        36 => "SLS",
        _ => "",
    }
}

/// Port of `TSCodecAAC.Scan`.
pub fn scan_aac(ctx: &mut AudioCtx<'_>, buffer: &mut StreamBuffer<'_>) {
    if *ctx.is_initialized {
        return;
    }

    let sync_word = buffer.read_bits(12, false);
    if sync_word != 0b1111_1111_1111 {
        return;
    }

    let audio_version_id = buffer.read_bits(1, false) as usize;
    let _layer_index = buffer.read_bits(2, false);
    let _protection_absent = buffer.read_bool(false);
    let profile_object_type = buffer.read_bits(2, false) as u32;
    let sampling_rate_index = buffer.read_bits(4, false) as usize;
    let _private_bit = buffer.read_bool(false);
    let channel_mode = buffer.read_bits(3, false) as usize;
    let _original_bit = buffer.read_bool(false);
    let _home = buffer.read_bool(false);

    ctx.info.sample_rate = if sampling_rate_index <= 13 {
        AAC_SAMPLE_RATES[sampling_rate_index]
    } else {
        0
    };

    // The C# guard is `channelMode <= AacChannelsSize` with both values 8, so a
    // config of 8 would index past the array; the 3-bit field cannot reach it.
    if channel_mode < AAC_CHANNELS.len() {
        ctx.info.audio_mode = AAC_CHANNEL_MODES[channel_mode];
        ctx.info.channel_count = AAC_CHANNELS[channel_mode];
    } else {
        ctx.info.channel_count = 0;
        ctx.info.audio_mode = AudioMode::Unknown;
    }

    if (7..=8).contains(&channel_mode) {
        ctx.info.channel_count -= 1;
        ctx.info.lfe = 1;
    } else {
        ctx.info.lfe = 0;
    }

    ctx.info.extended_name = Some(format!(
        "{} {}",
        AAC_ID[audio_version_id],
        aac_profile(profile_object_type)
    ));

    *ctx.is_vbr = true;
    *ctx.is_initialized = true;
}

/// Port of `TSCodecLPCM.Scan`.
///
/// LPCM channels and rates are declared in the 2-byte flags field at offset 2,
/// so the parser reads four bytes even though only two carry information.
pub fn scan_lpcm(ctx: &mut AudioCtx<'_>, buffer: &mut StreamBuffer<'_>) {
    if *ctx.is_initialized {
        return;
    }

    if let Some(header) = buffer.read_bytes(4) {
        let flags = (u32::from(header[2]) << 8) + u32::from(header[3]);

        match (flags & 0xF000) >> 12 {
            1 => {
                // 1/0/0
                ctx.info.channel_count = 1;
                ctx.info.lfe = 0;
            }
            3 => {
                // 2/0/0
                ctx.info.channel_count = 2;
                ctx.info.lfe = 0;
            }
            4 => {
                // 3/0/0
                ctx.info.channel_count = 3;
                ctx.info.lfe = 0;
            }
            5 => {
                // 2/1/0
                ctx.info.channel_count = 3;
                ctx.info.lfe = 0;
            }
            6 => {
                // 3/1/0
                ctx.info.channel_count = 4;
                ctx.info.lfe = 0;
            }
            7 => {
                // 2/2/0
                ctx.info.channel_count = 4;
                ctx.info.lfe = 0;
            }
            8 => {
                // 3/2/0
                ctx.info.channel_count = 5;
                ctx.info.lfe = 0;
            }
            9 => {
                // 3/2/1
                ctx.info.channel_count = 5;
                ctx.info.lfe = 1;
            }
            10 => {
                // 3/4/0
                ctx.info.channel_count = 7;
                ctx.info.lfe = 0;
            }
            11 => {
                // 3/4/1
                ctx.info.channel_count = 7;
                ctx.info.lfe = 1;
            }
            _ => {
                ctx.info.channel_count = 0;
                ctx.info.lfe = 0;
            }
        }

        ctx.info.bit_depth = match (flags & 0xC0) >> 6 {
            1 => 16,
            2 => 20,
            3 => 24,
            _ => 0,
        };

        ctx.info.sample_rate = match (flags & 0xF00) >> 8 {
            1 => 48_000,
            4 => 96_000,
            5 => 192_000,
            _ => 0,
        };
    }

    *ctx.bit_rate = i64::from(ctx.info.sample_rate)
        * i64::from(ctx.info.bit_depth)
        * i64::from(ctx.info.channel_count + ctx.info.lfe);

    *ctx.is_vbr = false;
    *ctx.is_initialized = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::testbits::BitWriter;
    use crate::stream::Stream;

    fn ctx_stream(ty: crate::stream::StreamType) -> Stream {
        Stream::new(0x1100, ty)
    }

    #[test]
    fn mpa_rejects_a_foreign_sync_word() {
        let mut stream = ctx_stream(crate::stream::StreamType::Mpeg2Audio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let payload = [0x00, 0x00, 0x00, 0x00];
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_mpa(&mut ctx, &mut buffer);
        assert!(!*ctx.is_initialized);
    }

    #[test]
    fn mpa_reads_mpeg1_layer2_384k() {
        // sync 0x7FF, version 3 (MPEG 1), layer 2 (Layer II), protection 1,
        // bitrate index 14 (384 kbps), sample rate index 1 (48 kHz).
        let mut w = BitWriter::new();
        w.put(0x7FF, 11)
            .put(3, 2)
            .put(2, 2)
            .put(1, 1)
            .put(14, 4)
            .put(1, 2)
            .put(0, 1)
            .put(0, 1)
            .put(0, 2)
            .put(0, 2)
            .put(0, 1)
            .put(0, 1)
            .put(0, 2);
        let payload = w.bytes();
        let mut stream = ctx_stream(crate::stream::StreamType::Mpeg2Audio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_mpa(&mut ctx, &mut buffer);

        assert_eq!(*ctx.bit_rate, 384_000);
        assert_eq!(ctx.info.sample_rate, 48_000);
        assert_eq!(ctx.info.channel_count, 2);
        assert_eq!(ctx.info.extended_name.as_deref(), Some("MPEG 1 Layer II"));
        assert!(*ctx.is_initialized);
    }

    /// One AAC frame header with the given channel configuration.
    fn aac_header(channel_config: u64) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.put(0xFFF, 12) // sync
            .put(0, 1) // MPEG-4
            .put(0, 2) // layer
            .put(1, 1) // protection absent
            .put(1, 2) // profile: AAC LC
            .put(3, 4) // sampling rate index: 48 kHz
            .put(0, 1) // private
            .put(channel_config, 3)
            .put(0, 1) // original
            .put(0, 1); // home
        w.bytes()
    }

    #[test]
    fn aac_reads_a_stereo_lc_frame() {
        let payload = aac_header(2);
        let mut stream = ctx_stream(crate::stream::StreamType::Mpeg4AacAudio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_aac(&mut ctx, &mut buffer);

        assert_eq!(ctx.info.sample_rate, 48_000);
        assert_eq!(ctx.info.channel_count, 2);
        assert_eq!(ctx.info.lfe, 0);
        assert_eq!(ctx.info.extended_name.as_deref(), Some("MPEG-4 AAC LC"));
        assert!(*ctx.is_vbr);
        assert!(*ctx.is_initialized);
    }

    #[test]
    fn aac_seven_channels_reports_lfe() {
        // Channel config 7 = 8 channels, one of which is the LFE.
        let payload = aac_header(7);
        let mut stream = ctx_stream(crate::stream::StreamType::Mpeg4AacAudio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_aac(&mut ctx, &mut buffer);

        assert_eq!(ctx.info.channel_count, 7);
        assert_eq!(ctx.info.lfe, 1);
    }

    #[test]
    fn lpcm_five_one_48k_24bit() {
        // Flags 0x91C0: channel assignment 9 (3/2/1), 24-bit, 48 kHz.
        let payload = [0x00, 0x00, 0x91, 0xC0, 0x00];
        let mut stream = ctx_stream(crate::stream::StreamType::LpcmAudio);
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_lpcm(&mut ctx, &mut buffer);

        assert_eq!(ctx.info.channel_count, 5);
        assert_eq!(ctx.info.lfe, 1);
        assert_eq!(ctx.info.bit_depth, 24);
        assert_eq!(ctx.info.sample_rate, 48_000);
        // 48000 * 24 * (5 + 1)
        assert_eq!(*ctx.bit_rate, 6_912_000);
    }

    #[test]
    fn lpcm_bitrate_uses_existing_channels_when_the_header_is_short() {
        let mut stream = ctx_stream(crate::stream::StreamType::LpcmAudio);
        {
            let audio = stream.audio_mut().unwrap();
            audio.channel_count = 2;
            audio.lfe = 0;
            audio.bit_depth = 16;
            audio.sample_rate = 48_000;
        }
        let mut ctx = AudioCtx::of(&mut stream).unwrap();
        let payload = [0x00, 0x00];
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_lpcm(&mut ctx, &mut buffer);

        assert_eq!(*ctx.bit_rate, 1_536_000);
        assert!(*ctx.is_initialized);
    }
}
