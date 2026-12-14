//! Port of `TSCodecMPEG2.cs`, `TSCodecVC1.cs`, `TSCodecAVC.cs` and
//! `TSCodecMVC.cs`.
//!
//! All four walk the payload byte by byte looking for Annex-B start codes, so
//! they share the `parse = (parse << 8) + byte` rolling-window idiom. The
//! window must be 32 bits wide and must wrap, which is why it is a `u32` here
//! and not a wider accumulator.
//!
//! # MPEG-2 and the `#if DEBUG` blocks
//!
//! `TSCodecMPEG2` wraps its sequence-header parsing in `#if DEBUG`, so a release
//! build of BDInfo only records the frame type and the initialised flag. This
//! port keeps the debug behaviour, i.e. the superset: resolution, aspect ratio,
//! frame rate, bitrate and the interlace flag are all recovered. That only
//! differs from a release build for MPEG-2 discs, where the CLPI already
//! supplies the same fields for the report.

use crate::buffer::StreamBuffer;
use crate::codec::VideoCtx;

/// Port of `TSCodecMPEG2.Scan`.
pub fn scan_mpeg2(ctx: &mut VideoCtx<'_>, buffer: &mut StreamBuffer<'_>, tag: &mut Option<String>) {
    let mut parse: u32 = 0;
    let mut picture_parse = 0;
    let mut sequence_header_parse = 0;
    let mut extension_parse = 0;
    let mut sequence_extension_parse = 0;

    let len = buffer.len();
    for _ in 0..len {
        let Some(byte) = buffer.read_byte_plain() else {
            break;
        };
        parse = (parse << 8) + u32::from(byte);

        if parse == 0x0000_0100 {
            picture_parse = 2;
        } else if parse == 0x0000_01B3 {
            sequence_header_parse = 7;
        } else if sequence_header_parse > 0 {
            sequence_header_parse -= 1;
            match sequence_header_parse {
                4 => {
                    ctx.info.width = ((parse & 0x00FF_F000) >> 12) as i32;
                    ctx.info.height = (parse & 0xFFF) as i32;
                }
                3 => {
                    ctx.info.aspect_ratio =
                        crate::stream::AspectRatio::from_u8(((parse & 0xF0) >> 4) as u8);

                    match parse & 0xF {
                        1 => {
                            // 23.976
                            ctx.info.frame_rate_num = 24_000;
                            ctx.info.frame_rate_den = 1001;
                        }
                        2 => {
                            // 24
                            ctx.info.frame_rate_num = 24_000;
                            ctx.info.frame_rate_den = 1000;
                        }
                        3 => {
                            // 25
                            ctx.info.frame_rate_num = 25_000;
                            ctx.info.frame_rate_den = 1000;
                        }
                        4 => {
                            // 29.97
                            ctx.info.frame_rate_num = 30_000;
                            ctx.info.frame_rate_den = 1001;
                        }
                        5 => {
                            // 30
                            ctx.info.frame_rate_num = 30_000;
                            ctx.info.frame_rate_den = 1000;
                        }
                        6 => {
                            // 50
                            ctx.info.frame_rate_num = 50_000;
                            ctx.info.frame_rate_den = 1000;
                        }
                        7 => {
                            // 59.94
                            ctx.info.frame_rate_num = 60_000;
                            ctx.info.frame_rate_den = 1001;
                        }
                        8 => {
                            // 60
                            ctx.info.frame_rate_num = 60_000;
                            ctx.info.frame_rate_den = 1000;
                        }
                        _ => {
                            ctx.info.frame_rate_num = 0;
                            ctx.info.frame_rate_den = 0;
                        }
                    }
                }
                0 => {
                    *ctx.bit_rate = i64::from((parse & 0x00FF_FFC0) >> 6) * 200;
                    *ctx.is_vbr = true;
                    *ctx.is_initialized = true;
                }
                _ => {}
            }
        } else if picture_parse > 0 {
            picture_parse -= 1;
            if picture_parse != 0 {
                continue;
            }
            match (parse & 0x38) >> 3 {
                1 => *tag = Some("I".to_string()),
                2 => *tag = Some("P".to_string()),
                3 => *tag = Some("B".to_string()),
                _ => {}
            }
            if *ctx.is_initialized {
                return;
            }
        } else if parse == 0x0000_01B5 {
            extension_parse = 1;
        } else if extension_parse > 0 {
            extension_parse -= 1;
            if extension_parse != 0 {
                continue;
            }
            if (parse & 0xF0) == 0x10 {
                sequence_extension_parse = 1;
            }
        } else if sequence_extension_parse > 0 {
            sequence_extension_parse -= 1;
            if sequence_extension_parse != 0 {
                continue;
            }
            let sequence_extension = (parse & 0x8) >> 3;
            ctx.info.is_interlaced = sequence_extension == 0;
        }
    }
}

/// Port of `TSCodecVC1.Scan`.
pub fn scan_vc1(ctx: &mut VideoCtx<'_>, buffer: &mut StreamBuffer<'_>, tag: &mut Option<String>) {
    let mut parse: u32 = 0;
    let mut frame_header_parse: u8 = 0;
    let mut sequence_header_parse: u8 = 0;
    let mut is_interlaced = false;

    let len = buffer.len();
    for _ in 0..len {
        let Some(byte) = buffer.read_byte_plain() else {
            break;
        };
        parse = (parse << 8) + u32::from(byte);

        if parse == 0x0000_010D {
            frame_header_parse = 4;
        } else if frame_header_parse > 0 {
            frame_header_parse -= 1;

            if frame_header_parse != 0 {
                continue;
            }

            // The original keeps `parse` as a signed `int`, so the shifts are
            // arithmetic; that changes the high bits of `pictureType`.
            let signed = parse as i32;
            let picture_type: u32 = if is_interlaced {
                if signed & i32::MIN == 0 {
                    ((signed & 0x7800_0000) >> 13) as u32
                } else {
                    ((signed & 0x3c00_0000) >> 12) as u32
                }
            } else {
                ((signed & (0xf000_0000u32 as i32)) >> 14) as u32
            };

            if picture_type & 0x2_0000 == 0 {
                *tag = Some("P".to_string());
            } else if picture_type & 0x1_0000 == 0 {
                *tag = Some("B".to_string());
            } else if picture_type & 0x8000 == 0 {
                *tag = Some("I".to_string());
            } else if picture_type & 0x4000 == 0 {
                *tag = Some("BI".to_string());
            } else {
                *tag = None;
            }
            if *ctx.is_initialized {
                return;
            }
        } else if parse == 0x0000_010F {
            sequence_header_parse = 6;
        } else if sequence_header_parse > 0 {
            sequence_header_parse -= 1;
            match sequence_header_parse {
                5 => {
                    let profile_level = (parse & 0x38) >> 3;
                    ctx.info.encoding_profile = Some(if (parse & 0xC0) >> 6 == 3 {
                        format!("Advanced Profile {profile_level}")
                    } else {
                        format!("Main Profile {profile_level}")
                    });
                }
                0 => is_interlaced = (parse & 0x40) >> 6 > 0,
                _ => {}
            }
            *ctx.is_vbr = true;
            *ctx.is_initialized = true;
        }
    }
}

/// Port of `TSCodecAVC.Scan`.
pub fn scan_avc(ctx: &mut VideoCtx<'_>, buffer: &mut StreamBuffer<'_>, tag: &mut Option<String>) {
    let mut parse: u32 = 0;
    let mut access_unit_delimiter_parse: u8 = 0;
    let mut sequence_parameter_set_parse: u8 = 0;
    let mut profile = String::new();
    let mut constraint_set0_flag: u8 = 0;
    let mut constraint_set1_flag: u8 = 0;
    let mut _constraint_set2_flag: u8 = 0;
    let mut constraint_set3_flag: u8 = 0;

    let len = buffer.len();
    for _ in 0..len {
        let Some(byte) = buffer.read_byte(true) else {
            break;
        };
        parse = (parse << 8) + u32::from(byte);

        if parse == 0x0000_0109 {
            access_unit_delimiter_parse = 1;
        } else if access_unit_delimiter_parse > 0 {
            access_unit_delimiter_parse -= 1;

            if access_unit_delimiter_parse != 0 {
                continue;
            }

            match (parse & 0xFF) >> 5 {
                0 | 3 | 5 => *tag = Some("I".to_string()),
                1 | 4 | 6 => *tag = Some("P".to_string()),
                2 | 7 => *tag = Some("B".to_string()),
                _ => {}
            }
            if *ctx.is_initialized {
                return;
            }
        } else if parse == 0x0000_0127 || parse == 0x0000_0167 {
            sequence_parameter_set_parse = 3;
        } else if sequence_parameter_set_parse > 0 {
            sequence_parameter_set_parse -= 1;
            if !*ctx.is_initialized {
                match sequence_parameter_set_parse {
                    2 => {
                        profile = match parse & 0xFF {
                            66 => "Baseline Profile".to_string(),
                            77 => "Main Profile".to_string(),
                            88 => "Extended Profile".to_string(),
                            100 => "High Profile".to_string(),
                            110 => "High 10 Profile".to_string(),
                            122 => "High 4:2:2 Profile".to_string(),
                            144 => "High 4:4:4 Profile".to_string(),
                            _ => "Unknown Profile".to_string(),
                        };
                    }
                    1 => {
                        constraint_set0_flag = ((parse & 0x80) >> 7) as u8;
                        constraint_set1_flag = ((parse & 0x40) >> 6) as u8;
                        _constraint_set2_flag = ((parse & 0x20) >> 5) as u8;
                        constraint_set3_flag = ((parse & 0x10) >> 4) as u8;
                    }
                    0 => {
                        let b = (parse & 0xFF) as u8;
                        let level = if b == 11 && constraint_set3_flag == 1 {
                            "1b".to_string()
                        } else {
                            format!("{}.{}", b / 10, b - b / 10 * 10)
                        };
                        ctx.info.encoding_profile = Some(format!("{profile} {level}"));
                        *ctx.is_vbr = true;
                        *ctx.is_initialized = true;
                        let _ = (constraint_set0_flag, constraint_set1_flag);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Port of `TSCodecMVC.Scan`, which only marks the stream as analysed.
pub fn scan_mvc(ctx: &mut VideoCtx<'_>, _buffer: &mut StreamBuffer<'_>) {
    *ctx.is_vbr = true;
    *ctx.is_initialized = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{AspectRatio, Stream, StreamType};

    fn video_stream(ty: StreamType) -> Stream {
        Stream::new(0x1011, ty)
    }

    #[test]
    fn avc_reads_profile_and_level() {
        // Start code, NAL header 0x67, profile 100 (High), constraints 0x00,
        // level 41.
        let payload = [0x00, 0x00, 0x00, 0x01, 0x67, 100, 0x00, 41, 0x00];
        let mut stream = video_stream(StreamType::AvcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_avc(&mut ctx, &mut buffer, &mut tag);

        assert_eq!(
            ctx.info.encoding_profile.as_deref(),
            Some("High Profile 4.1")
        );
        assert!(*ctx.is_initialized);
        assert!(*ctx.is_vbr);
    }

    #[test]
    fn avc_reports_level_1b_for_constraint_set3() {
        // profile 66 (Baseline), constraint flags 0b0001_0000 -> set3, level 11.
        let payload = [0x00, 0x00, 0x01, 0x67, 66, 0x10, 11, 0x00];
        let mut stream = video_stream(StreamType::AvcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_avc(&mut ctx, &mut buffer, &mut tag);

        assert_eq!(
            ctx.info.encoding_profile.as_deref(),
            Some("Baseline Profile 1b")
        );
    }

    #[test]
    fn avc_reads_the_picture_type_from_the_delimiter() {
        // Start code, 0x09, then primary_pic_type 2 in the top 3 bits.
        let payload = [0x00, 0x00, 0x01, 0x09, 0b0100_0000];
        let mut stream = video_stream(StreamType::AvcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_avc(&mut ctx, &mut buffer, &mut tag);

        assert_eq!(tag.as_deref(), Some("B"));
        // Nothing was initialised: no SPS was seen.
        assert!(!*ctx.is_initialized);
    }

    #[test]
    fn mpeg2_reads_the_sequence_header() {
        // Start code 0x000001B3, then 12 bits width, 12 bits height,
        // 4 bits aspect (3 = 16:9), 4 bits frame rate (4 = 29.97),
        // 18 bits bitrate, marker, vbv, constrained.
        let mut bits: Vec<bool> = Vec::new();
        let mut push = |value: u32, count: u32| {
            for i in (0..count).rev() {
                bits.push((value >> i) & 1 == 1);
            }
        };
        push(0x0000_01B3, 32);
        push(720, 12);
        push(480, 12);
        push(3, 4);
        push(4, 4);
        push(4000, 18);
        push(1, 1);
        push(0, 10);
        push(0, 1);
        push(0, 1);

        let mut bytes = vec![0u8; bits.len().div_ceil(8)];
        for (i, bit) in bits.iter().enumerate() {
            if *bit {
                bytes[i / 8] |= 0x80 >> (i % 8);
            }
        }

        let mut stream = video_stream(StreamType::Mpeg2Video);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&bytes);
        buffer.begin_read();
        let mut tag = None;
        scan_mpeg2(&mut ctx, &mut buffer, &mut tag);

        assert_eq!(ctx.info.width, 720);
        assert_eq!(ctx.info.height, 480);
        assert_eq!(ctx.info.aspect_ratio, AspectRatio::R16x9);
        assert_eq!(ctx.info.frame_rate_num, 30_000);
        assert_eq!(ctx.info.frame_rate_den, 1001);
        // (4000 * 200) bits per second.
        assert_eq!(*ctx.bit_rate, 800_000);
        assert!(*ctx.is_initialized);
    }

    #[test]
    fn vc1_reads_advanced_profile() {
        // Start code 0x0000010F then the sequence header bit that carries
        // profile (2 bits) and level (3 bits) in the byte after.
        let payload = [0x00, 0x00, 0x01, 0x0F, 0b1100_1000];
        let mut stream = video_stream(StreamType::Vc1Video);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        let mut tag = None;
        scan_vc1(&mut ctx, &mut buffer, &mut tag);

        // parse at sequenceHeaderParse == 5 is the byte holding 0b1100_1000:
        // top two bits 3 -> Advanced Profile, level (0x38 >> 3) == 1.
        assert_eq!(
            ctx.info.encoding_profile.as_deref(),
            Some("Advanced Profile 1")
        );
        assert!(*ctx.is_initialized);
    }

    #[test]
    fn mvc_just_marks_the_stream() {
        let mut stream = video_stream(StreamType::MvcVideo);
        let mut ctx = VideoCtx::of(&mut stream).unwrap();
        let payload = [0u8; 8];
        let mut buffer = StreamBuffer::new(&payload);
        buffer.begin_read();
        scan_mvc(&mut ctx, &mut buffer);
        assert!(*ctx.is_vbr);
        assert!(*ctx.is_initialized);
    }
}
