//! Port of `TSCodecHEVC.cs`.
//!
//! This is the heaviest parser in the project: it walks the Annex-B NAL stream,
//! decodes VPS/SPS/PPS to recover profile, level, chroma format and bit depth,
//! and reads three SEI payloads that decide whether the stream is HDR10,
//! HDR10+ or Dolby Vision.
//!
//! # State
//!
//! The C# original keeps everything in `static` fields that are loaded from
//! `stream.ExtendedData` at the start of each `Scan` and written back at the
//! end. That is why two HEVC streams scanned at the same time corrupt each
//! other's parameter sets. Here the same fields live in [`HevcState`], owned by
//! the probe and keyed by PID.
//!
//! # Faithfully reproduced oddities
//!
//! * Dolby Vision is decided by `PID >= 4117` rather than by any bitstream
//!   signalling, exactly as the original does.
//! * `NalHrdBpPresentFlag` and `CpbDpbDelaysPresentFlag` are always true in the
//!   C# build, because the VUI struct constructs those members unconditionally.
//!   Modelling them as "present" (not `Option`) keeps the SEI walk identical.
//! * The mastering-display colour primaries are guessed from the chromaticity
//!   coordinates by matching against four known colour volumes within ±25
//!   (and ±2/±3 for the white point); a near miss falls back to a formatted
//!   dump of the raw values.

use crate::buffer::StreamBuffer;
use crate::codec::VideoCtx;
use crate::stream::HevcExtended;

/// One entry of `MasteringDisplayColorVolumeValues`.
struct ColorVolume {
    code: u8,
    values: [u16; 8],
}

/// Known mastering display colour volumes, used to name the primaries.
const COLOR_VOLUMES: [ColorVolume; 4] = [
    ColorVolume {
        code: 1,
        values: [15000, 30000, 7500, 3000, 32000, 16500, 15635, 16450],
    },
    ColorVolume {
        code: 9,
        values: [8500, 39850, 6550, 2300, 35400, 14600, 15635, 16450],
    },
    ColorVolume {
        code: 11,
        values: [13250, 34500, 7500, 3000, 34000, 16000, 15700, 17550],
    },
    ColorVolume {
        code: 12,
        values: [13250, 34500, 7500, 3000, 34000, 16000, 15635, 16450],
    },
];

/// A video parameter set, reduced to the one field the original keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoParamSet {
    /// `vps_num_layer_sets_minus1`.
    pub num_layer_sets_minus1: u16,
}

/// The HRD timing-length fields a buffering-period SEI needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct XxlCommon {
    sub_pic_hrd_params_present_flag: bool,
    du_cpb_removal_delay_increment_length_minus1: u8,
    dpb_output_delay_du_length_minus1: u8,
    initial_cpb_removal_delay_length_minus1: u8,
    au_cpb_removal_delay_length_minus1: u8,
    dpb_output_delay_length_minus1: u8,
}

/// The subset of `VUIParametersStruct` that other parsers read back.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct VuiParameters {
    nal_sched_sel_count: usize,
    vcl_sched_sel_count: usize,
    xxl_common: XxlCommon,
    num_units_in_tick: u32,
    time_scale: u32,
    sar_width: u16,
    sar_height: u16,
    aspect_ratio_idc: u8,
    video_format: u8,
    video_full_range_flag: u8,
    colour_primaries: u8,
    transfer_characteristics: u8,
    matrix_coefficients: u8,
    aspect_ratio_info_present_flag: bool,
    video_signal_type_present_flag: bool,
    frame_field_info_present_flag: bool,
    colour_description_present_flag: bool,
    timing_info_present_flag: bool,
}

/// A sequence parameter set, reduced to the fields later code reads.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeqParameterSet {
    vui: VuiParameters,
    profile_space: u8,
    tier_flag: bool,
    profile_idc: u8,
    level_idc: u8,
    pic_width_in_luma_samples: u32,
    pic_height_in_luma_samples: u32,
    conf_win_left_offset: u32,
    conf_win_right_offset: u32,
    conf_win_top_offset: u32,
    conf_win_bottom_offset: u32,
    video_parameter_set_id: u8,
    chroma_format_idc: u8,
    separate_colour_plane_flag: bool,
    log2_max_pic_order_cnt_lsb_minus4: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    general_progressive_source_flag: bool,
    general_interlaced_source_flag: bool,
    general_frame_only_constraint_flag: bool,
}

/// A picture parameter set, reduced to the slice-header fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PicParameterSet {
    seq_parameter_set_id: u8,
    num_ref_idx_l0_default_active_minus1: u8,
    num_ref_idx_l1_default_active_minus1: u8,
    num_extra_slice_header_bits: u8,
    dependent_slice_segments_enabled_flag: bool,
}

/// HEVC parser state that outlives a single PES packet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HevcState {
    /// Video parameter sets, indexed by `vps_video_parameter_set_id`.
    pub video_param_sets: Vec<VideoParamSet>,
    /// Sequence parameter sets, indexed by `sps_seq_parameter_set_id`.
    pub seq_parameter_sets: Vec<SeqParameterSet>,
    /// Picture parameter sets, indexed by `pps_pic_parameter_set_id`.
    pub pic_parameter_sets: Vec<PicParameterSet>,
    /// Format tags in report order, e.g. `"4:2:0"`, `"10 bits"`, `"HDR10"`.
    pub extended_format_info: Vec<String>,
    /// Human-readable mastering display primaries, empty when unknown.
    pub mastering_display_color_primaries: String,
    /// Human-readable mastering display luminance range, empty when unknown.
    pub mastering_display_luminance: String,
    /// `max_content_light_level` from the content light level SEI.
    pub maximum_content_light_level: u32,
    /// `max_pic_average_light_level` from the content light level SEI.
    pub maximum_frame_average_light_level: u32,
    /// True once the content light level SEI has been seen.
    pub light_level_available: bool,
    /// `preferred_transfer_characteristics` from SEI 147.
    pub preferred_transfer_characteristics: u8,
    /// True once an ST 2094-40 SEI message has been seen.
    pub is_hdr10_plus: bool,
}

/// `ColourPrimaries`: also used to name the mastering display colour volume.
fn colour_primaries(value: u8) -> &'static str {
    match value {
        1 => "BT.709",
        4 => "BT.470 System M",
        5 => "BT.601 PAL",
        6 => "BT.601 NTSC",
        7 => "SMPTE 240M",
        8 => "Generic film",
        9 => "BT.2020",
        10 => "XYZ",
        11 => "DCI P3",
        12 => "Display P3",
        22 => "EBU Tech 3213",
        _ => "",
    }
}

/// `TransferCharacteristics`.
fn transfer_characteristics(value: u8) -> &'static str {
    match value {
        1 => "BT.709",
        4 => "BT.470 System M",
        5 => "BT.470 System B/G",
        6 => "BT.601",
        7 => "SMPTE 240M",
        8 => "Linear",
        9 => "Logarithmic (100:1)",
        10 => "Logarithmic (316.22777:1)",
        11 => "xvYCC",
        12 => "BT.1361",
        13 => "sRGB/sYCC",
        14 => "BT.2020 (10-bit)",
        15 => "BT.2020 (12-bit)",
        16 => "PQ",
        17 => "SMPTE 428M",
        18 => "HLG",
        _ => "",
    }
}

/// `MatrixCoefficients`.
fn matrix_coefficients(value: u8) -> &'static str {
    match value {
        0 => "Identity",
        1 => "BT.709",
        4 => "FCC 73.682",
        5 => "BT.470 System B/G",
        6 => "BT.601",
        7 => "SMPTE 240M",
        8 => "YCgCo",
        9 => "BT.2020 non-constant",
        10 => "BT.2020 constant",
        11 => "Y'D'zD'x",
        12 => "Chromaticity-derived non-constant",
        13 => "Chromaticity-derived constant",
        14 => "ICtCp",
        _ => "",
    }
}

/// Port of `TSCodecHEVC.Scan`.
pub fn scan(
    ctx: &mut VideoCtx<'_>,
    state: &mut HevcState,
    buffer: &mut StreamBuffer<'_>,
    tag: &mut Option<String>,
    extended_diagnostics: bool,
) {
    let is_initialized = *ctx.is_initialized;
    let mut frame_type_read = false;
    let limit = buffer.len() as i64 - 3;

    loop {
        let mut sync_byte_found = false;
        loop {
            let stream_pos = buffer.position();

            if read_start_code(buffer, 4) {
                sync_byte_found = true;
                break;
            }
            buffer.skip_bytes(stream_pos as i64 - buffer.position() as i64, false);

            if read_start_code(buffer, 3) {
                sync_byte_found = true;
                break;
            }
            buffer.skip_bytes(stream_pos as i64 - buffer.position() as i64 + 1, false);

            if !((buffer.position() as i64) < limit && (!is_initialized || !frame_type_read)) {
                break;
            }
        }

        let outer_continues =
            (buffer.position() as i64) < limit && (!is_initialized || !frame_type_read);

        if buffer.position() >= buffer.len() || !sync_byte_found {
            if !outer_continues {
                break;
            }
            continue;
        }

        let last_stream_pos = buffer.position();

        buffer.skip_bits(1, true); // forbidden_zero_bit
        let nal_unit_type = buffer.read_bits(6, true);
        buffer.skip_bits(9, true); // nuh_layer_id, nuh_temporal_id_plus1

        match nal_unit_type {
            0..=9 | 16..=21 => {
                *tag = slice_segment_layer(state, buffer, nal_unit_type);
                frame_type_read = tag.is_some();
            }
            32 => video_parameter_set(state, buffer),
            33 => seq_parameter_set(state, buffer),
            34 => pic_parameter_set(state, buffer),
            35 => {
                // access_unit_delimiter_rbsp: the primary picture type is
                // discarded.
                buffer.skip_bits(3, true);
            }
            39 | 40 => sei(state, buffer, is_initialized),
            _ => {}
        }

        buffer.skip_next_byte();
        buffer.skip_bytes(last_stream_pos as i64 - buffer.position() as i64, true);

        if !((buffer.position() as i64) < limit && (!is_initialized || !frame_type_read)) {
            break;
        }
    }

    if !state.seq_parameter_sets.is_empty() && !*ctx.is_initialized {
        let sps = state.seq_parameter_sets[0];

        if sps.profile_space == 0 {
            let mut profile = String::new();
            if sps.profile_idc > 0 {
                profile = match sps.profile_idc {
                    1 => "Main".to_string(),
                    2 => "Main 10".to_string(),
                    3 => "Main Still".to_string(),
                    _ => String::new(),
                };
            }
            if sps.level_idc > 0 {
                let calc_level = f64::from(sps.level_idc) / 30.0;
                let dec = sps.level_idc % 10;
                let level = if dec >= 1 {
                    format!("{calc_level:.1}")
                } else {
                    format!("{calc_level:.0}")
                };
                profile += &format!(" @ Level {level} @ ");
                profile += if sps.tier_flag { "High" } else { "Main" };
            }

            ctx.info.encoding_profile = Some(profile);

            if sps.chroma_format_idc > 0 {
                let chroma = match sps.chroma_format_idc {
                    1 => "4:2:0",
                    2 => "4:2:2",
                    3 => "4:4:4",
                    _ => "",
                };
                if !chroma.is_empty() && extended_diagnostics {
                    state.extended_format_info.push(chroma.to_string());
                }
            }

            if sps.bit_depth_luma_minus8 == sps.bit_depth_chroma_minus8 {
                state
                    .extended_format_info
                    .push(format!("{} bits", sps.bit_depth_luma_minus8 + 8));
            }

            let hdr_signal = sps.bit_depth_luma_minus8 + 8 == 10
                && sps.chroma_format_idc == 1
                && sps.vui.video_signal_type_present_flag
                && sps.vui.colour_description_present_flag
                && sps.vui.colour_primaries == 9
                && sps.vui.transfer_characteristics == 16
                && matches!(sps.vui.matrix_coefficients, 9 | 10);

            // Without mastering display metadata nothing marks the stream as
            // HDR, even when the VUI signal says so.
            if hdr_signal && !state.mastering_display_color_primaries.is_empty() {
                // Dolby Vision is decided by PID, not by any bitstream flag.
                let label = if ctx.pid >= 4117 {
                    "Dolby Vision"
                } else if state.is_hdr10_plus {
                    "HDR10+"
                } else {
                    "HDR10"
                };
                state.extended_format_info.push(label.to_string());
            }

            if sps.vui.video_signal_type_present_flag {
                if extended_diagnostics {
                    state.extended_format_info.push(
                        if sps.vui.video_full_range_flag == 1 {
                            "Full Range"
                        } else {
                            "Limited Range"
                        }
                        .to_string(),
                    );
                }

                if sps.vui.colour_description_present_flag {
                    state
                        .extended_format_info
                        .push(colour_primaries(sps.vui.colour_primaries).to_string());
                    if extended_diagnostics {
                        state.extended_format_info.push(
                            transfer_characteristics(sps.vui.transfer_characteristics).to_string(),
                        );
                        state
                            .extended_format_info
                            .push(matrix_coefficients(sps.vui.matrix_coefficients).to_string());
                    }
                }
            }
        }
    }

    if extended_diagnostics && !*ctx.is_initialized {
        if !state.mastering_display_color_primaries.is_empty() {
            state.extended_format_info.push(format!(
                "Mastering display color primaries: {}",
                state.mastering_display_color_primaries
            ));
        }
        if !state.mastering_display_luminance.is_empty() {
            state.extended_format_info.push(format!(
                "Mastering display luminance: {}",
                state.mastering_display_luminance
            ));
        }

        if state.light_level_available && state.maximum_content_light_level > 0 {
            state.extended_format_info.push(format!(
                "Maximum Content Light Level: {} cd / m2",
                state.maximum_content_light_level
            ));
            state.extended_format_info.push(format!(
                "Maximum Frame-Average Light Level: {} cd/m2",
                state.maximum_frame_average_light_level
            ));
        }
    }

    *ctx.is_vbr = true;
    if !state.seq_parameter_sets.is_empty() {
        *ctx.is_initialized = true;
    }

    ctx.info.extended = Some(HevcExtended {
        extended_format_info: state.extended_format_info.clone(),
    });
}

/// Read exactly `count` zero bytes followed by one, leaving the cursor after it.
/// Match a start code of `count` bytes: `count - 1` zero bytes then `0x01`.
///
/// The C# search spells both lengths out inline (`0, 0, 0, 1` and `0, 0, 1`);
/// `count` here is the total length, so a 4-byte code is three zeroes plus the
/// one, not four zeroes.
fn read_start_code(buffer: &mut StreamBuffer<'_>, count: usize) -> bool {
    for _ in 1..count {
        if buffer.read_byte_plain() != Some(0) {
            return false;
        }
    }
    buffer.read_byte_plain() == Some(1)
}

/// Port of `SliceSegmentLayer`; returns the frame type letter.
fn slice_segment_layer(
    state: &HevcState,
    buffer: &mut StreamBuffer<'_>,
    nal_unit_type: u64,
) -> Option<String> {
    let first_slice_segment_in_pic_flag = buffer.read_bool(true);

    if (16..=23).contains(&nal_unit_type) {
        // no_output_of_prior_pics_flag
        buffer.read_bool(true);
    }

    let slice_pic_parameter_set_id = buffer.read_exp(true) as usize;

    if slice_pic_parameter_set_id >= state.pic_parameter_sets.len() {
        return None;
    }

    let pps = state.pic_parameter_sets[slice_pic_parameter_set_id];

    if !first_slice_segment_in_pic_flag {
        // The flag is read and then dropped: a non-first segment never carries
        // the frame type, so the original returns null either way.
        if pps.dependent_slice_segments_enabled_flag {
            let _dependent_slice_segment_flag = buffer.read_bool(true);
        }
        return None;
    }

    buffer.skip_bits(pps.num_extra_slice_header_bits as usize, false);
    let slice_type = buffer.read_exp(true);

    match slice_type {
        0 => Some("P".to_string()),
        1 => Some("B".to_string()),
        2 => Some("I".to_string()),
        _ => None,
    }
}

/// Fields `ProfileTierLevel` leaves behind for the SPS to pick up.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default)]
struct ProfileTierLevel {
    profile_space: u8,
    tier_flag: bool,
    profile_idc: u8,
    level_idc: u8,
    general_progressive_source_flag: bool,
    general_interlaced_source_flag: bool,
    general_frame_only_constraint_flag: bool,
}

/// Port of `ProfileTierLevel`.
fn profile_tier_level(buffer: &mut StreamBuffer<'_>, sub_layer_count: u32) -> ProfileTierLevel {
    let mut out = ProfileTierLevel {
        profile_space: buffer.read_bits(2, true) as u8,
        tier_flag: buffer.read_bool(true),
        profile_idc: buffer.read_bits(5, true) as u8,
        ..ProfileTierLevel::default()
    };

    buffer.skip_bits(32, true); // general_profile_compatibility_flags

    out.general_progressive_source_flag = buffer.read_bool(true);
    out.general_interlaced_source_flag = buffer.read_bool(true);
    buffer.skip_bits(1, true); // general_non_packed_constraint_flag
    out.general_frame_only_constraint_flag = buffer.read_bool(true);

    buffer.skip_bits(44, true); // general_reserved_zero_44bits

    out.level_idc = buffer.read_bits(8, true) as u8;

    let mut sub_layer_profile_present_flags = Vec::new();
    let mut sub_layer_level_present_flags = Vec::new();

    for _ in 0..sub_layer_count {
        sub_layer_profile_present_flags.push(buffer.read_bool(true));
        sub_layer_level_present_flags.push(buffer.read_bool(true));
    }

    if sub_layer_count > 0 {
        buffer.skip_bits(2, true); // reserved_zero_2bits
    }

    for index in 0..sub_layer_count as usize {
        if sub_layer_profile_present_flags[index] {
            buffer.skip_bits(88, true);
        }
        if sub_layer_level_present_flags[index] {
            buffer.skip_bits(8, true);
        }
    }

    out
}

/// Port of `VideoParameterSet`.
fn video_parameter_set(state: &mut HevcState, buffer: &mut StreamBuffer<'_>) {
    if !state.seq_parameter_sets.is_empty() {
        // The original gates on `_isInitialized`, which the caller handles.
    }

    let vps_video_parameter_set_id = buffer.read_bits(4, true) as usize;

    buffer.skip_bits(8, true); // vps_reserved_three_2bits, vps_reserved_zero_6bits

    let max_sub_layers = buffer.read_bits(3, true) as u32;

    buffer.skip_bits(17, true); // vps_temporal_id_nesting_flag, vps_reserved_0xffff

    let _ = profile_tier_level(buffer, max_sub_layers);

    let sub_layer_ordering_info_present_flag = buffer.read_bool(true);
    let start = if sub_layer_ordering_info_present_flag {
        0
    } else {
        max_sub_layers
    };
    for _ in start..=max_sub_layers {
        buffer.skip_exp_multi(3, true);
    }

    let vps_max_layer_id = buffer.read_bits(6, true);
    let vps_num_layer_sets_minus1 = buffer.read_exp(true);

    for _ in 1..=vps_num_layer_sets_minus1 {
        for _ in 0..=vps_max_layer_id {
            buffer.skip_bits(1, true); // layer_id_included_flag
        }
    }

    let vps_timing_info_present_flag = buffer.read_bool(true);
    if vps_timing_info_present_flag {
        buffer.skip_bits(64, true); // vps_num_units_in_tick, vps_time_scale

        let vps_poc_proportional_to_timing_flag = buffer.read_bool(true);
        if !vps_poc_proportional_to_timing_flag {
            buffer.skip_exp(true);
        }

        let vps_num_hrd_parameters = buffer.read_exp(true);
        let vps_num_hrd_parameters = if vps_num_hrd_parameters > 1024 {
            0
        } else {
            vps_num_hrd_parameters as usize
        };
        for hrd_pos in 0..vps_num_hrd_parameters {
            buffer.skip_exp(true); // hrd_layer_set_idx
            let cprms_present_flag = hrd_pos == 0 || buffer.read_bool(true);

            let mut xxl_common = XxlCommon::default();
            let mut nal_sched_sel = 0usize;
            let mut vcl_sched_sel = 0usize;
            hrd_parameters(
                buffer,
                cprms_present_flag,
                vps_num_layer_sets_minus1,
                &mut xxl_common,
                &mut nal_sched_sel,
                &mut vcl_sched_sel,
            );
        }
    }

    buffer.skip_bits(1, true); // vps_extension_flag

    while state.video_param_sets.len() <= vps_video_parameter_set_id {
        state.video_param_sets.push(VideoParamSet::default());
    }
    state.video_param_sets[vps_video_parameter_set_id] = VideoParamSet {
        num_layer_sets_minus1: vps_num_layer_sets_minus1 as u16,
    };
}

/// Port of `SeqParameterSet`.
fn seq_parameter_set(state: &mut HevcState, buffer: &mut StreamBuffer<'_>) {
    let video_parameter_set_id = buffer.read_bits(4, true) as usize;

    if video_parameter_set_id >= state.video_param_sets.len() {
        return;
    }

    let max_sub_layers_minus1 = buffer.read_bits(3, true) as u32;
    buffer.skip_bits(1, true);
    let ptl = profile_tier_level(buffer, max_sub_layers_minus1);

    let sps_seq_parameter_set_id = buffer.read_exp(true) as usize;
    let chroma_format_idc = buffer.read_exp(true);
    let mut separate_colour_plane_flag = false;
    match chroma_format_idc {
        4.. => return,
        3 => separate_colour_plane_flag = buffer.read_bool(true),
        _ => {}
    }

    let pic_width_in_luma_samples = buffer.read_exp(true);
    let pic_height_in_luma_samples = buffer.read_exp(true);

    let mut conf_win_left_offset = 0;
    let mut conf_win_right_offset = 0;
    let mut conf_win_top_offset = 0;
    let mut conf_win_bottom_offset = 0;
    if buffer.read_bool(true) {
        // conformance_window_flag
        conf_win_left_offset = buffer.read_exp(true);
        conf_win_right_offset = buffer.read_exp(true);
        conf_win_top_offset = buffer.read_exp(true);
        conf_win_bottom_offset = buffer.read_exp(true);
    }

    let bit_depth_luma_minus8 = buffer.read_exp(true);
    if bit_depth_luma_minus8 > 6 {
        return;
    }
    let bit_depth_chroma_minus8 = buffer.read_exp(true);
    if bit_depth_chroma_minus8 > 6 {
        return;
    }
    let log2_max_pic_order_cnt_lsb_minus4 = buffer.read_exp(true);
    if log2_max_pic_order_cnt_lsb_minus4 > 12 {
        return;
    }

    let sps_sub_layer_ordering_info_present_flag = buffer.read_bool(true);
    let start = if sps_sub_layer_ordering_info_present_flag {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in start..=max_sub_layers_minus1 {
        buffer.skip_exp_multi(3, true);
    }
    buffer.skip_exp_multi(6, true);

    if buffer.read_bool(true) {
        // scaling_list_enabled_flag
        if buffer.read_bool(true) {
            // sps_scaling_list_data_present_flag
            scaling_list_data(buffer);
        }
    }

    buffer.skip_bits(2, true);
    if buffer.read_bool(true) {
        // pcm_enabled_flag
        buffer.skip_bits(8, true);
        buffer.skip_exp_multi(2, true);
        buffer.skip_bits(1, true);
    }

    let num_short_term_ref_pic_sets = buffer.read_exp(true);
    short_term_ref_pic_sets(buffer, num_short_term_ref_pic_sets);

    if buffer.read_bool(true) {
        // long_term_ref_pics_present_flag
        let num_long_term_ref_pics_sps = buffer.read_exp(true);
        for _ in 0..num_long_term_ref_pics_sps {
            buffer.skip_bits((log2_max_pic_order_cnt_lsb_minus4 + 4) as usize, true);
            buffer.skip_bits(1, true);
        }
    }

    buffer.skip_bits(2, true);
    let mut vui = VuiParameters::default();
    if buffer.read_bool(true) {
        // vui_parameters_present_flag
        vui = vui_parameters(buffer, state.video_param_sets[video_parameter_set_id]);
    }

    while state.seq_parameter_sets.len() <= sps_seq_parameter_set_id {
        state.seq_parameter_sets.push(SeqParameterSet::default());
    }
    state.seq_parameter_sets[sps_seq_parameter_set_id] = SeqParameterSet {
        vui,
        profile_space: ptl.profile_space,
        tier_flag: ptl.tier_flag,
        profile_idc: ptl.profile_idc,
        level_idc: ptl.level_idc,
        pic_width_in_luma_samples,
        pic_height_in_luma_samples,
        conf_win_left_offset,
        conf_win_right_offset,
        conf_win_top_offset,
        conf_win_bottom_offset,
        video_parameter_set_id: video_parameter_set_id as u8,
        chroma_format_idc: chroma_format_idc as u8,
        separate_colour_plane_flag,
        log2_max_pic_order_cnt_lsb_minus4: log2_max_pic_order_cnt_lsb_minus4 as u8,
        bit_depth_luma_minus8: bit_depth_luma_minus8 as u8,
        bit_depth_chroma_minus8: bit_depth_chroma_minus8 as u8,
        general_progressive_source_flag: ptl.general_progressive_source_flag,
        general_interlaced_source_flag: ptl.general_interlaced_source_flag,
        general_frame_only_constraint_flag: ptl.general_frame_only_constraint_flag,
    };
}

/// Port of `PicParameterSet`.
fn pic_parameter_set(state: &mut HevcState, buffer: &mut StreamBuffer<'_>) {
    let pps_pic_parameter_set_id = buffer.read_exp(true) as usize;
    if pps_pic_parameter_set_id >= 64 {
        return;
    }
    let pps_seq_parameter_set_id = buffer.read_exp(true) as usize;
    if pps_seq_parameter_set_id >= 16 {
        return;
    }
    if pps_seq_parameter_set_id >= state.seq_parameter_sets.len() {
        return;
    }

    let dependent_slice_segments_enabled_flag = buffer.read_bool(true);
    buffer.skip_bits(1, true);
    let num_extra_slice_header_bits = buffer.read_bits(3, true) as u8;
    buffer.skip_bits(2, true);
    let num_ref_idx_l0_default_active_minus1 = buffer.read_exp(true) as u8;
    let num_ref_idx_l1_default_active_minus1 = buffer.read_exp(true) as u8;
    buffer.skip_exp(true);
    buffer.skip_bits(2, true);

    if buffer.read_bool(true) {
        // cu_qp_delta_enabled_flag
        buffer.skip_exp(true);
    }
    buffer.skip_exp_multi(2, true);
    buffer.skip_bits(4, true);

    let tiles_enabled_flag = buffer.read_bool(true);
    buffer.skip_bits(1, true);
    if tiles_enabled_flag {
        let num_tile_columns_minus1 = buffer.read_exp(true);
        let num_tile_rows_minus1 = buffer.read_exp(true);
        let uniform_spacing_flag = buffer.read_bool(true);
        if !uniform_spacing_flag {
            buffer.skip_exp_multi(num_tile_columns_minus1 as usize, true);
            buffer.skip_exp_multi(num_tile_rows_minus1 as usize, true);
        }
        buffer.skip_bits(1, true);
    }
    buffer.skip_bits(1, true);

    if buffer.read_bool(true) {
        // deblocking_filter_control_present_flag
        buffer.skip_bits(1, true);
        if !buffer.read_bool(true) {
            buffer.skip_exp_multi(2, true);
        }
    }

    if buffer.read_bool(true) {
        // pps_scaling_list_data_present_flag
        scaling_list_data(buffer);
    }

    buffer.skip_bits(1, true);
    buffer.skip_exp(true);
    buffer.skip_bits(1, true);
    if buffer.read_bool(true) {
        // pps_extension_flag
        buffer.skip_next_byte();
    }

    while state.pic_parameter_sets.len() <= pps_pic_parameter_set_id {
        state.pic_parameter_sets.push(PicParameterSet::default());
    }
    state.pic_parameter_sets[pps_pic_parameter_set_id] = PicParameterSet {
        seq_parameter_set_id: pps_seq_parameter_set_id as u8,
        num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1,
        num_extra_slice_header_bits,
        dependent_slice_segments_enabled_flag,
    };
}

/// Port of `ShortTermRefPicSets`.
fn short_term_ref_pic_sets(buffer: &mut StreamBuffer<'_>, num_short_term_ref_pic_sets: u32) {
    let mut num_pics: u32 = 0;

    for st_rps_idx in 0..num_short_term_ref_pic_sets {
        let mut inter_ref_pic_set_prediction_flag = false;
        if st_rps_idx > 0 {
            inter_ref_pic_set_prediction_flag = buffer.read_bool(true);
        }

        if inter_ref_pic_set_prediction_flag {
            let mut delta_idx_minus1 = 0u32;
            if st_rps_idx == num_short_term_ref_pic_sets {
                delta_idx_minus1 = buffer.read_exp(true);
            }
            if delta_idx_minus1 + 1 > st_rps_idx {
                return;
            }

            buffer.skip_bits(1, true);
            buffer.skip_exp(true);

            let mut num_pics_new = 0u32;
            for _ in 0..=num_pics {
                // Either `used_by_curr_pic_flag` or, when that is zero,
                // `use_delta_flag` keeps the picture in the set.
                if buffer.read_bool(true) || buffer.read_bool(true) {
                    num_pics_new += 1;
                }
            }
            num_pics = num_pics_new;
        } else {
            let num_negative_pics = buffer.read_exp(true);
            let num_positive_pics = buffer.read_exp(true);
            num_pics = num_negative_pics + num_positive_pics;
            for _ in 0..num_negative_pics {
                buffer.skip_exp(true);
                buffer.skip_bits(1, true);
            }
            for _ in 0..num_positive_pics {
                buffer.skip_exp(true);
                buffer.skip_bits(1, true);
            }
        }
    }
}

/// Port of `ScalingListData`.
fn scaling_list_data(buffer: &mut StreamBuffer<'_>) {
    for size_id in 0..4u32 {
        let matrix_count = if size_id == 3 { 2 } else { 6 };
        for _ in 0..matrix_count {
            if buffer.read_bool(true) {
                // scaling_list_pred_mode_flag: explicit coefficients follow.
                let coef_num = 64.min(1u32 << (4 + (size_id << 1)));
                if size_id > 1 {
                    buffer.skip_exp(true);
                }
                for _ in 0..coef_num {
                    buffer.skip_exp(true);
                }
            } else {
                buffer.skip_exp(true);
            }
        }
    }
}

/// Port of `VUIParameters`.
fn vui_parameters(buffer: &mut StreamBuffer<'_>, video_param_set: VideoParamSet) -> VuiParameters {
    let mut out = VuiParameters {
        num_units_in_tick: u32::MAX,
        time_scale: u32::MAX,
        sar_width: u16::MAX,
        sar_height: u16::MAX,
        video_format: 5,
        colour_primaries: 2,
        transfer_characteristics: 2,
        matrix_coefficients: 2,
        ..VuiParameters::default()
    };

    out.aspect_ratio_info_present_flag = buffer.read_bool(true);
    if out.aspect_ratio_info_present_flag {
        out.aspect_ratio_idc = buffer.read_bits(8, true) as u8;
        if out.aspect_ratio_idc == 0xFF {
            out.sar_width = buffer.read_bits(16, true) as u16;
            out.sar_height = buffer.read_bits(16, true) as u16;
        }
    }

    if buffer.read_bool(true) {
        // overscan_info_present_flag
        buffer.skip_bits(1, true);
    }

    out.video_signal_type_present_flag = buffer.read_bool(true);
    if out.video_signal_type_present_flag {
        out.video_format = buffer.read_bits(3, true) as u8;
        out.video_full_range_flag = buffer.read_bits(1, true) as u8;
        out.colour_description_present_flag = buffer.read_bool(true);
        if out.colour_description_present_flag {
            out.colour_primaries = buffer.read_bits(8, true) as u8;
            out.transfer_characteristics = buffer.read_bits(8, true) as u8;
            out.matrix_coefficients = buffer.read_bits(8, true) as u8;
        }
    }

    if buffer.read_bool(true) {
        // chroma_loc_info_present_flag
        buffer.read_exp(true);
        buffer.read_exp(true);
    }

    buffer.skip_bits(2, true);
    out.frame_field_info_present_flag = buffer.read_bool(true);

    if buffer.read_bool(true) {
        // default_display_window_flag
        buffer.skip_exp_multi(4, true);
    }

    out.timing_info_present_flag = buffer.read_bool(true);
    if out.timing_info_present_flag {
        out.num_units_in_tick = buffer.read_bits(32, true) as u32;
        out.time_scale = buffer.read_bits(32, true) as u32;
        if buffer.read_bool(true) {
            // vui_poc_proportional_to_timing_flag
            buffer.skip_exp(true);
        }
        if buffer.read_bool(true) {
            // hrd_parameters_present_flag
            hrd_parameters(
                buffer,
                true,
                u32::from(video_param_set.num_layer_sets_minus1),
                &mut out.xxl_common,
                &mut out.nal_sched_sel_count,
                &mut out.vcl_sched_sel_count,
            );
        }
    }

    if buffer.read_bool(true) {
        // bitstream_restriction_flag
        buffer.skip_bits(3, true);
        buffer.skip_exp_multi(5, true);
    }

    out
}

/// Port of `HRDParameters`.
fn hrd_parameters(
    buffer: &mut StreamBuffer<'_>,
    common_inf_present_flag: bool,
    max_num_sub_layers_minus1: u32,
    xxl_common: &mut XxlCommon,
    nal_sched_sel_count: &mut usize,
    vcl_sched_sel_count: &mut usize,
) {
    let mut bit_rate_scale = 0u8;
    let mut cpb_size_scale = 0u8;
    let mut du_cpb_removal_delay_increment_length_minus1 = 0u8;
    let mut dpb_output_delay_du_length_minus1 = 0u8;
    let mut initial_cpb_removal_delay_length_minus1 = 0u8;
    let mut au_cpb_removal_delay_length_minus1 = 0u8;
    let mut dpb_output_delay_length_minus1 = 0u8;
    let mut nal_hrd_parameters_present_flag = false;
    let mut vcl_hrd_parameters_present_flag = false;
    let mut sub_pic_hrd_params_present_flag = false;

    if common_inf_present_flag {
        nal_hrd_parameters_present_flag = buffer.read_bool(true);
        vcl_hrd_parameters_present_flag = buffer.read_bool(true);
        if nal_hrd_parameters_present_flag || vcl_hrd_parameters_present_flag {
            sub_pic_hrd_params_present_flag = buffer.read_bool(true);
            if sub_pic_hrd_params_present_flag {
                buffer.skip_bits(8, true); // tick_divisor_minus2
                du_cpb_removal_delay_increment_length_minus1 = buffer.read_bits(5, true) as u8;
                buffer.skip_bits(1, true);
                dpb_output_delay_du_length_minus1 = buffer.read_bits(5, true) as u8;
            }
            bit_rate_scale = buffer.read_bits(4, true) as u8;
            cpb_size_scale = buffer.read_bits(4, true) as u8;
            if sub_pic_hrd_params_present_flag {
                buffer.skip_bits(4, true); // cpb_size_du_scale
            }
            initial_cpb_removal_delay_length_minus1 = buffer.read_bits(5, true) as u8;
            au_cpb_removal_delay_length_minus1 = buffer.read_bits(5, true) as u8;
            dpb_output_delay_length_minus1 = buffer.read_bits(5, true) as u8;
        }
    }

    for _ in 0..=max_num_sub_layers_minus1 {
        let mut cpb_cnt_minus1 = 0u32;
        let mut fixed_pic_rate_within_cvs_flag = true;
        let mut low_delay_hrd_flag = false;

        let fixed_pic_rate_general_flag = buffer.read_bool(true);
        if !fixed_pic_rate_general_flag {
            fixed_pic_rate_within_cvs_flag = buffer.read_bool(true);
        }
        if fixed_pic_rate_within_cvs_flag {
            buffer.skip_exp(true); // elemental_duration_in_tc_minus1
        } else {
            low_delay_hrd_flag = buffer.read_bool(true);
        }
        if !low_delay_hrd_flag {
            cpb_cnt_minus1 = buffer.read_exp(true);
            if cpb_cnt_minus1 > 31 {
                return;
            }
        }

        if nal_hrd_parameters_present_flag || vcl_hrd_parameters_present_flag {
            *xxl_common = XxlCommon {
                sub_pic_hrd_params_present_flag,
                du_cpb_removal_delay_increment_length_minus1,
                dpb_output_delay_du_length_minus1,
                initial_cpb_removal_delay_length_minus1,
                au_cpb_removal_delay_length_minus1,
                dpb_output_delay_length_minus1,
            };
        }

        if nal_hrd_parameters_present_flag {
            *nal_sched_sel_count = sub_layer_hrd_parameters(
                buffer,
                *xxl_common,
                bit_rate_scale,
                cpb_size_scale,
                cpb_cnt_minus1,
            );
        }
        if vcl_hrd_parameters_present_flag {
            *vcl_sched_sel_count = sub_layer_hrd_parameters(
                buffer,
                *xxl_common,
                bit_rate_scale,
                cpb_size_scale,
                cpb_cnt_minus1,
            );
        }
    }
}

/// Port of `SubLayerHrdParameters`; returns the schedule-select entry count.
fn sub_layer_hrd_parameters(
    buffer: &mut StreamBuffer<'_>,
    xxl_common: XxlCommon,
    _bit_rate_scale: u8,
    _cpb_size_scale: u8,
    cpb_cnt_minus1: u32,
) -> usize {
    let mut count = 0;
    for _ in 0..=cpb_cnt_minus1 {
        buffer.skip_exp(true); // bit_rate_value_minus1
        buffer.skip_exp(true); // cpb_size_value_minus1
        if xxl_common.sub_pic_hrd_params_present_flag {
            buffer.skip_exp_multi(2, true);
        }
        buffer.read_bool(true); // cbr_flag
        count += 1;
    }
    count
}

/// Port of `Sei`.
fn sei(state: &mut HevcState, buffer: &mut StreamBuffer<'_>, is_initialized: bool) {
    if is_initialized {
        return;
    }

    let element_start = buffer.position();

    // Find the next start code, which terminates this SEI NAL.
    let num_bytes = loop {
        let stream_pos = buffer.position();

        if read_start_code(buffer, 4) {
            break 4usize;
        }
        buffer.skip_bytes(stream_pos as i64 - buffer.position() as i64, false);

        if read_start_code(buffer, 3) {
            break 3usize;
        }
        buffer.skip_bytes(stream_pos as i64 - buffer.position() as i64 + 1, false);

        if buffer.position() >= buffer.len() {
            break 0usize;
        }
    };

    let element_size = buffer.position() - element_start;
    buffer.skip_bytes(-(element_size as i64), false);

    let element_size = element_size.saturating_sub(num_bytes + 1);

    loop {
        let mut seq_parameter_set_id = u32::MAX;
        let mut payload_type: u32 = 0;
        let mut payload_size: u32 = 0;

        loop {
            let byte = buffer.read_byte(true).unwrap_or(0);
            payload_type += u32::from(byte);
            if byte != 0xFF {
                break;
            }
        }
        loop {
            let byte = buffer.read_byte(true).unwrap_or(0);
            payload_size += u32::from(byte);
            if byte != 0xFF {
                break;
            }
        }

        let saved_pos = buffer.position() as u64 + u64::from(payload_size);
        if saved_pos > buffer.len() as u64 {
            return;
        }

        match payload_type {
            0 => sei_buffering_period(state, buffer, &mut seq_parameter_set_id, payload_size),
            1 => sei_pic_timing(state, buffer, &mut seq_parameter_set_id, payload_size),
            6 => {
                // recovery_poc_cnt, exact_match_flag, broken_link_flag
                buffer.skip_exp(true);
                buffer.skip_bits(2, true);
            }
            129 => {
                buffer.skip_bits(6, true);
                let num_sps_ids_minus1 = buffer.read_exp(true);
                buffer.skip_exp_multi(num_sps_ids_minus1 as usize + 1, true);
            }
            137 => sei_mastering_display_colour_volume(state, buffer),
            144 => {
                state.maximum_content_light_level = buffer.read_bits(16, true) as u32;
                state.maximum_frame_average_light_level = buffer.read_bits(16, true) as u32;
                state.light_level_available = true;
            }
            147 => {
                state.preferred_transfer_characteristics = buffer.read_bits(8, true) as u8;
            }
            4 => sei_user_data_registered_itu_t_t35(state, buffer, payload_size),
            _ => buffer.skip_bytes(i64::from(payload_size), true),
        }

        if saved_pos > buffer.position() as u64 {
            buffer.skip_bytes((saved_pos - buffer.position() as u64) as i64, true);
        }

        if buffer.position() >= element_start + element_size {
            break;
        }
    }
}

/// SEI 4: `user_data_registered_itu_t_t35`, the carrier for HDR10+ metadata.
fn sei_user_data_registered_itu_t_t35(
    state: &mut HevcState,
    buffer: &mut StreamBuffer<'_>,
    payload_size: u32,
) {
    let country_code = buffer.read_bits(8, true);
    let terminal_provider_code = buffer.read_bits(16, true);
    let terminal_provider_oriented_code = buffer.read_bits(16, true);
    let application_id = buffer.read_bits(8, true);
    let application_version = buffer.read_bits(8, true);
    let num_windows = buffer.read_bits(2, true);
    buffer.skip_bits(6, true);

    if country_code == 0xB5
        && terminal_provider_code == 0x003C
        && terminal_provider_oriented_code == 0x0001
        && application_id == 4
        && matches!(application_version, 0 | 1)
        && num_windows == 1
    {
        state.is_hdr10_plus = true;
    }

    // The original subtracts 8 from an unsigned size; a short payload would
    // wrap there, so this saturates instead.
    let remaining = payload_size.saturating_sub(8);
    buffer.skip_bytes(i64::from(remaining), true);
}

/// SEI 0: `buffering_period`.
fn sei_buffering_period(
    state: &HevcState,
    buffer: &mut StreamBuffer<'_>,
    seq_parameter_set_id: &mut u32,
    payload_size: u32,
) {
    *seq_parameter_set_id = buffer.read_exp(true);

    let index = *seq_parameter_set_id as usize;
    if index >= state.seq_parameter_sets.len() {
        buffer.skip_bits(payload_size as usize * 8, true);
        return;
    }
    let sps = state.seq_parameter_sets[index];

    // `sub_pic_hrd_params_present_flag` is a local `false` in the original, so
    // the irap flag is always read.
    let irap_cpb_params_present_flag = buffer.read_bool(true);

    let au_length = sps.vui.xxl_common.au_cpb_removal_delay_length_minus1;
    let dpb_length = sps.vui.xxl_common.dpb_output_delay_length_minus1;

    if irap_cpb_params_present_flag {
        buffer.skip_bits(usize::from(au_length + dpb_length + 2), true);
    }

    buffer.skip_bits(usize::from(au_length + 2), true);

    sei_buffering_period_xxl(
        buffer,
        sps.vui.xxl_common,
        irap_cpb_params_present_flag,
        sps.vui.nal_sched_sel_count,
        payload_size,
    );
    sei_buffering_period_xxl(
        buffer,
        sps.vui.xxl_common,
        irap_cpb_params_present_flag,
        sps.vui.vcl_sched_sel_count,
        payload_size,
    );
}

/// Port of `SeiMessageBufferingPeriodXXL`.
fn sei_buffering_period_xxl(
    buffer: &mut StreamBuffer<'_>,
    xxl_common: XxlCommon,
    irap_cpb_params_present_flag: bool,
    sched_sel_count: usize,
    _payload_size: u32,
) {
    for _ in 0..sched_sel_count {
        buffer.skip_bits(
            usize::from(xxl_common.initial_cpb_removal_delay_length_minus1) + 1,
            true,
        );
        buffer.skip_bits(
            usize::from(xxl_common.initial_cpb_removal_delay_length_minus1) + 1,
            true,
        );

        if !xxl_common.sub_pic_hrd_params_present_flag && !irap_cpb_params_present_flag {
            continue;
        }

        buffer.skip_bits(
            usize::from(xxl_common.initial_cpb_removal_delay_length_minus1) + 1,
            true,
        );
        buffer.skip_bits(
            usize::from(xxl_common.initial_cpb_removal_delay_length_minus1) + 1,
            true,
        );
    }
}

/// SEI 1: `pic_timing`.
fn sei_pic_timing(
    state: &HevcState,
    buffer: &mut StreamBuffer<'_>,
    seq_parameter_set_id: &mut u32,
    payload_size: u32,
) {
    if *seq_parameter_set_id == u32::MAX && state.seq_parameter_sets.len() == 1 {
        *seq_parameter_set_id = 0;
    }

    let index = *seq_parameter_set_id as usize;
    if index >= state.seq_parameter_sets.len() {
        buffer.skip_bits(payload_size as usize * 8, true);
        return;
    }
    let sps = state.seq_parameter_sets[index];

    let frame_field_info = sps.vui.frame_field_info_present_flag
        || (sps.general_progressive_source_flag && sps.general_interlaced_source_flag);
    if frame_field_info {
        buffer.skip_bits(7, true); // pic_struct, source_scan_type, duplicate_flag
    }

    // `CpbDpbDelaysPresentFlag` is always true in the C# build.
    let au_length = sps.vui.xxl_common.au_cpb_removal_delay_length_minus1;
    let dpb_length = sps.vui.xxl_common.dpb_output_delay_length_minus1;
    let sub_pic = sps.vui.xxl_common.sub_pic_hrd_params_present_flag;

    buffer.skip_bits(usize::from(au_length + dpb_length + 2), true);

    if !sub_pic {
        return;
    }

    buffer.skip_bits(
        usize::from(sps.vui.xxl_common.dpb_output_delay_du_length_minus1) + 1,
        true,
    );
}

/// SEI 137: `mastering_display_colour_volume`.
fn sei_mastering_display_colour_volume(state: &mut HevcState, buffer: &mut StreamBuffer<'_>) {
    let mut primaries = [0u16; 8];
    let mut luminance = [0u32; 2];

    buffer.reset_bits();
    for i in 0..3 {
        primaries[i * 2] = buffer.read_bits(16, true) as u16;
        primaries[i * 2 + 1] = buffer.read_bits(16, true) as u16;
    }
    primaries[3 * 2] = buffer.read_bits(16, true) as u16;
    primaries[3 * 2 + 1] = buffer.read_bits(16, true) as u16;

    luminance[1] = buffer.read_bits(32, true) as u32;
    luminance[0] = buffer.read_bits(32, true) as u32;

    // Reorder to RGB by chromaticity: blue is the low-x/low-y corner, green is
    // where y >= x, red is the rest.
    let mut r = 4usize;
    let mut g = 4usize;
    let mut b = 4usize;
    for c in 0..3usize {
        if primaries[c * 2] < 17500 && primaries[c * 2 + 1] < 17500 {
            b = c;
        } else if primaries[c * 2 + 1] >= primaries[c * 2] {
            g = c;
        } else {
            r = c;
        }
    }
    if r | b | g >= 4 {
        // Order not automatically detected; bet on GBR order.
        g = 0;
        b = 1;
        r = 2;
    }

    let not_valid = primaries.contains(&u16::MAX);

    state.mastering_display_color_primaries.clear();
    let mut human_readable_primaries = false;

    if !not_valid {
        for volume in &COLOR_VOLUMES {
            let mut code = volume.code;

            for j in 0..2usize {
                // +/- 0.0005 (3 digits after comma)
                if primaries[g * 2 + j] < volume.values[j].wrapping_sub(25)
                    || primaries[g * 2 + j] >= volume.values[j] + 25
                {
                    code = 0;
                }
                if primaries[b * 2 + j] < volume.values[2 + j].wrapping_sub(25)
                    || primaries[b * 2 + j] >= volume.values[2 + j] + 25
                {
                    code = 0;
                }
                if primaries[r * 2 + j] < volume.values[4 + j].wrapping_sub(25)
                    || primaries[r * 2 + j] >= volume.values[4 + j] + 25
                {
                    code = 0;
                }
                // +/- 0.00005 (4 digits after comma)
                if primaries[3 * 2 + j] < volume.values[6 + j].wrapping_sub(2)
                    || primaries[3 * 2 + j] >= volume.values[6 + j] + 3
                {
                    code = 0;
                }
            }

            if code == 0 {
                continue;
            }

            state.mastering_display_color_primaries = colour_primaries(code).to_string();
            human_readable_primaries = true;
            break;
        }

        if !human_readable_primaries {
            let format = |pair: usize| {
                (
                    f64::from(primaries[pair * 2]) / 50000.0,
                    f64::from(primaries[pair * 2 + 1]) / 50000.0,
                )
            };
            let (rx, ry) = format(r);
            let (gx, gy) = format(g);
            let (bx, by) = format(b);
            let (wx, wy) = format(3);
            state.mastering_display_color_primaries = format!(
                "R: x={rx:.6} y={ry:.6}, G: x={gx:.6} y={gy:.6}, B: x={bx:.6} y={by:.6}, White point: x={wx:.6} y={wy:.6}"
            );
        }
    }

    state.mastering_display_luminance = format!(
        "min: {:.4} cd/m2, max: {:.4} cd/m2",
        f64::from(luminance[0]) / 10000.0,
        f64::from(luminance[1]) / 10000.0
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::testbits::BitWriter;
    use crate::stream::{Stream, StreamType};

    /// Append an unsigned Exp-Golomb code.
    fn put_ue(writer: &mut BitWriter, value: u32) {
        let data = u64::from(value) + 1;
        let bits = 64 - data.leading_zeros();
        writer.put(0, bits - 1);
        writer.put(data, bits);
    }

    #[test]
    fn colour_primaries_names_the_known_volumes() {
        assert_eq!(colour_primaries(1), "BT.709");
        assert_eq!(colour_primaries(9), "BT.2020");
        assert_eq!(colour_primaries(11), "DCI P3");
        assert_eq!(colour_primaries(12), "Display P3");
        assert_eq!(colour_primaries(3), "");
    }

    /// A VPS NAL, needed because an SPS is only accepted once its
    /// `sps_video_parameter_set_id` refers to a known VPS.
    fn minimal_vps() -> Vec<u8> {
        let mut w = BitWriter::new();

        // NAL header: forbidden_zero_bit, nal_unit_type 32, layer 0, tid 1.
        w.put(0, 1).put(32, 6).put(0, 6).put(1, 3);

        w.put(0, 4) // vps_video_parameter_set_id
            .put(0, 8) // vps_reserved_three_2bits, vps_reserved_zero_6bits
            .put(0, 3) // vps_max_sub_layers_minus1
            .put(0, 17); // vps_temporal_id_nesting_flag, reserved

        // profile_tier_level with no sub-layers.
        w.put(0, 2)
            .put(1, 1)
            .put(2, 5)
            .put(0, 32)
            .put(1, 1)
            .put(0, 1)
            .put(0, 1)
            .put(0, 1)
            .put(0, 44)
            .put(153, 8);

        w.put(0, 1); // vps_sub_layer_ordering_info_present_flag
        for _ in 0..3 {
            put_ue(&mut w, 0);
        }
        w.put(0, 6) // vps_max_layer_id
            .put(1, 1) // vps_num_layer_sets_minus1 == 0 (ue)
            .put(0, 1) // vps_timing_info_present_flag
            .put(0, 1); // vps_extension_flag

        let mut payload = vec![0x00, 0x00, 0x00, 0x01];
        payload.extend_from_slice(&w.bytes());
        payload
    }

    /// A 3840x2160 Main 10 SPS at level 5.1 with a BT.2020 / PQ VUI, preceded by
    /// the VPS it references.
    fn main10_vps_and_sps() -> Vec<u8> {
        let mut w = BitWriter::new();

        // NAL header: forbidden_zero_bit, nal_unit_type 33, layer 0, tid 1.
        w.put(0, 1).put(33, 6).put(0, 6).put(1, 3);

        // sps_video_parameter_set_id, sps_max_sub_layers_minus1,
        // sps_temporal_id_nesting_flag.
        w.put(0, 4).put(0, 3).put(1, 1);

        // profile_tier_level
        w.put(0, 2) // general_profile_space
            .put(1, 1) // general_tier_flag: High tier
            .put(2, 5) // general_profile_idc: Main 10
            .put(0, 32) // general_profile_compatibility_flags
            .put(1, 1) // general_progressive_source_flag
            .put(0, 1) // general_interlaced_source_flag
            .put(0, 1) // general_non_packed_constraint_flag
            .put(0, 1) // general_frame_only_constraint_flag
            .put(0, 44) // general_reserved_zero_44bits
            .put(153, 8); // general_level_idc -> 5.1

        put_ue(&mut w, 0); // sps_seq_parameter_set_id
        put_ue(&mut w, 1); // chroma_format_idc: 4:2:0
        put_ue(&mut w, 3840); // pic_width_in_luma_samples
        put_ue(&mut w, 2160); // pic_height_in_luma_samples
        w.put(0, 1); // conformance_window_flag
        put_ue(&mut w, 2); // bit_depth_luma_minus8 -> 10 bits
        put_ue(&mut w, 2); // bit_depth_chroma_minus8
        put_ue(&mut w, 4); // log2_max_pic_order_cnt_lsb_minus4
        w.put(0, 1); // sps_sub_layer_ordering_info_present_flag

        // One sub-layer of ordering info, then the six unconditional codes.
        for _ in 0..3 {
            put_ue(&mut w, 0);
        }
        for _ in 0..6 {
            put_ue(&mut w, 0);
        }

        w.put(0, 1) // scaling_list_enabled_flag
            .put(0, 2) // amp/sao enabled flags
            .put(0, 1); // pcm_enabled_flag

        put_ue(&mut w, 0); // num_short_term_ref_pic_sets
        w.put(0, 1) // long_term_ref_pics_present_flag
            .put(0, 2) // temporal_mvp / strong_intra_smoothing
            .put(1, 1); // vui_parameters_present_flag

        // VUI
        w.put(0, 1) // aspect_ratio_info_present_flag
            .put(0, 1) // overscan_info_present_flag
            .put(1, 1) // video_signal_type_present_flag
            .put(5, 3) // video_format
            .put(0, 1) // video_full_range_flag
            .put(1, 1) // colour_description_present_flag
            .put(9, 8) // colour_primaries: BT.2020
            .put(16, 8) // transfer_characteristics: PQ
            .put(9, 8) // matrix_coefficients: BT.2020 non-constant
            .put(0, 1) // chroma_loc_info_present_flag
            .put(0, 2) // neutral_chroma / field_seq
            .put(0, 1) // frame_field_info_present_flag
            .put(0, 1) // default_display_window_flag
            .put(0, 1) // timing_info_present_flag
            .put(0, 1); // bitstream_restriction_flag

        let mut payload = minimal_vps();
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        payload.extend_from_slice(&w.bytes());
        payload
    }

    #[test]
    fn reads_a_main10_sps_with_a_bt2020_pq_vui() {
        let payload = main10_vps_and_sps();
        let mut stream = Stream::new(0x1011, StreamType::HevcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut state = HevcState::default();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;

        scan(&mut ctx, &mut state, &mut buffer, &mut tag, true);

        assert_eq!(state.video_param_sets.len(), 1);
        assert_eq!(state.seq_parameter_sets.len(), 1);
        let sps = state.seq_parameter_sets[0];
        assert_eq!(sps.profile_idc, 2);
        assert_eq!(sps.level_idc, 153);
        assert!(sps.tier_flag);
        assert_eq!(sps.chroma_format_idc, 1);
        assert_eq!(sps.bit_depth_luma_minus8, 2);
        assert_eq!(sps.pic_width_in_luma_samples, 3840);
        assert_eq!(sps.pic_height_in_luma_samples, 2160);

        assert_eq!(
            ctx.info.encoding_profile.as_deref(),
            Some("Main 10 @ Level 5.1 @ High")
        );
        assert!(*ctx.is_initialized);

        // The HDR tag needs mastering display metadata, which this SPS has not
        // provided yet, so only the VUI tags are listed.
        let extended = ctx.info.extended.as_ref().expect("extended data");
        assert_eq!(
            extended.extended_format_info,
            vec![
                "4:2:0".to_string(),
                "10 bits".to_string(),
                "Limited Range".to_string(),
                "BT.2020".to_string(),
                "PQ".to_string(),
                "BT.2020 non-constant".to_string(),
            ]
        );
    }

    #[test]
    fn no_nal_units_leaves_the_stream_uninitialised() {
        let mut stream = Stream::new(0x1011, StreamType::HevcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut state = HevcState::default();
        let payload = [0u8; 16];
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;

        scan(&mut ctx, &mut state, &mut buffer, &mut tag, true);

        assert!(!*ctx.is_initialized);
        assert!(*ctx.is_vbr);
        assert!(tag.is_none());
        assert!(state.seq_parameter_sets.is_empty(), "no SPS was parsed");
        // The extended payload is attached even when empty.
        assert_eq!(
            ctx.info
                .extended
                .as_ref()
                .map(|e| e.extended_format_info.len()),
            Some(0)
        );
    }

    /// A minimal PPS NAL body (after the start code and NAL header) whose only
    /// meaningful field is the two zero ids.
    fn empty_pps_bits() -> Vec<u8> {
        let mut w = BitWriter::new();
        put_ue(&mut w, 0); // pps_pic_parameter_set_id
        put_ue(&mut w, 0); // pps_seq_parameter_set_id
        w.put(0, 1) // dependent_slice_segments_enabled_flag
            .put(0, 1) // output_flag_present_flag
            .put(0, 3) // num_extra_slice_header_bits
            .put(0, 2) // sign_data_hiding / cabac_init_present
            .put(1, 1); // num_ref_idx_l0_default_active_minus1 = ue(0)
        w.put(1, 1) // num_ref_idx_l1_default_active_minus1 = ue(0)
            .put(1, 1) // init_qp_minus26 = ue(0)
            .put(0, 2) // constrained_intra_pred / transform_skip_enabled
            .put(0, 1) // cu_qp_delta_enabled_flag
            .put(1, 1) // diff_cu_qp_delta_depth = ue(0)
            .put(1, 1) // pps_cb_qp_offset = ue(0)
            .put(0, 4) // pps_slice_chroma_qp_offsets / deblocking_filter_present 等
            .put(0, 1) // tiles_enabled_flag
            .put(0, 1) // entropy_coding_sync_enabled_flag
            .put(0, 1) // pps_loop_filter_across_slices_enabled_flag
            .put(0, 1) // deblocking_filter_control_present_flag
            .put(0, 1) // pps_scaling_list_data_present_flag
            .put(0, 1) // lists_modification_present_flag
            .put(1, 1) // log2_parallel_merge_level_minus2 = ue(0)
            .put(0, 1) // slice_segment_header_extension_present_flag
            .put(0, 1); // pps_extension_present_flag
        w.bytes()
    }

    #[test]
    fn a_slice_behind_a_three_byte_start_code_still_gets_a_tag() {
        // Real streams use the short form for the slices that follow a longer
        // header: PES payloads open with `00 00 00 01` AUDs and then switch to
        // `00 00 01` for the SEI and slice NALs. The start-code matcher has to
        // accept both lengths, or scanning stops at the access unit delimiter.
        let mut payload = main10_vps_and_sps();

        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x44, 0x01]);
        payload.extend_from_slice(&empty_pps_bits());

        // AUD with the 4-byte form, then a slice with the 3-byte form.
        payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x46, 0x01, 0x50]);
        let mut slice = BitWriter::new();
        slice
            .put(1, 1) // first_slice_segment_in_pic_flag
            .put(1, 1) // slice_pic_parameter_set_id = ue(0)
            .put(1, 1); // slice_type = ue(0) -> "P"
        payload.extend_from_slice(&[0x00, 0x00, 0x01, 0x02, 0x01]);
        payload.extend_from_slice(&slice.bytes());

        let mut stream = Stream::new(0x1011, StreamType::HevcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut state = HevcState::default();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;

        scan(&mut ctx, &mut state, &mut buffer, &mut tag, true);

        assert_eq!(state.pic_parameter_sets.len(), 1);
        assert_eq!(tag.as_deref(), Some("P"));
    }
}
