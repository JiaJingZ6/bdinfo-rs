//! Port of `TSCodecPGS.cs`.
//!
//! PGS parsing exists only to count presentation and forced caption frames; the
//! only values it writes are [`GraphicsInfo::width`], `height`, `captions` and
//! `forced_captions`.
//!
//! `TSGraphicsStream.LastFrame` lives in the caller here (see
//! [`crate::codec::StdProbe`]), which keeps the payload struct free of
//! parser-only state. The original also keeps a `CaptionIDs` dictionary, but it
//! is written and never read, so it is not modelled.

use crate::buffer::StreamBuffer;
use crate::codec::GraphicsCtx;

/// Port of the nested `TSCodecPGS.Frame` struct.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frame {
    /// A presentation composition segment opened this frame.
    pub started: bool,
    /// The composition object carries the forced flag.
    pub forced: bool,
    /// An end-of-display segment closed this frame.
    pub finished: bool,
}

/// Port of `TSCodecPGS.Scan`.
pub fn scan(
    ctx: &mut GraphicsCtx<'_>,
    frame: &mut Frame,
    buffer: &mut StreamBuffer<'_>,
    tag: &mut Option<String>,
) {
    let segment_type = buffer.read_byte_plain().unwrap_or(0);

    match segment_type {
        0x15 => {
            // ODS: Object Definition Segment
            *tag = read_ods(ctx, *frame, buffer);
        }
        0x16 => {
            // PCS: Presentation Composition Segment
            read_pcs(ctx, frame, buffer);
        }
        0x80 => frame.finished = true,
        _ => {}
    }

    *ctx.is_vbr = true;
}

/// Port of `ReadODS`: count one caption frame.
fn read_ods(
    ctx: &mut GraphicsCtx<'_>,
    frame: Frame,
    buffer: &mut StreamBuffer<'_>,
) -> Option<String> {
    // `segmentSize` and `objectId` are read and discarded.
    buffer.read_bits(16, false);
    buffer.read_bits(16, false);

    if frame.finished {
        return None;
    }

    if frame.forced {
        ctx.info.forced_captions += 1;
        Some("F".to_string())
    } else {
        ctx.info.captions += 1;
        Some("N".to_string())
    }
}

/// Port of `ReadPCS`: read the composition size and open a frame per object.
fn read_pcs(ctx: &mut GraphicsCtx<'_>, frame: &mut Frame, buffer: &mut StreamBuffer<'_>) {
    // `segmentSize` is read and discarded.
    buffer.read_bits(16, false);

    if *ctx.is_initialized {
        // The composition size is only stored the first time.
        buffer.read_bits(16, false);
        buffer.read_bits(16, false);
    } else {
        ctx.info.width = buffer.read_bits(16, false) as i32;
        ctx.info.height = buffer.read_bits(16, false) as i32;
        *ctx.is_initialized = true;
    }

    buffer.read_byte_plain();
    // `compositionNumber` is only used to key the original's unused
    // `CaptionIDs` dictionary.
    let _composition_number = buffer.read_bits(16, false);
    let _composition_state = buffer.read_byte_plain();
    buffer.read_bits(16, false);
    let num_composition_objects = buffer.read_byte_plain().unwrap_or(0);

    for _ in 0..num_composition_objects {
        // Object ID, window ID, then the cropped flag.
        buffer.read_bits(16, false);
        buffer.read_byte_plain();
        let forced = buffer.read_byte_plain().unwrap_or(0);
        // Object horizontal/vertical position and the four cropping fields.
        for _ in 0..6 {
            buffer.read_bits(16, false);
        }

        *frame = Frame {
            started: true,
            forced: forced & 0x40 == 0x40,
            finished: false,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{Stream, StreamType};

    fn graphics_stream() -> (Stream, StreamBuffer<'static>) {
        // Leak a fixed payload: the buffer only ever borrows it.
        let payload: &'static [u8] = Box::leak(vec![0u8; 32].into_boxed_slice());
        (
            Stream::new(0x1200, StreamType::PresentationGraphics),
            StreamBuffer::new(payload),
        )
    }

    #[test]
    fn ods_counts_a_caption_unless_the_frame_is_finished() {
        let (mut stream, mut buffer) = graphics_stream();
        let mut ctx = GraphicsCtx::of(&mut stream).unwrap();
        let mut frame = Frame::default();
        let mut tag = None;

        buffer.begin_read();
        buffer.read_byte_plain(); // consume nothing meaningful; test drives scan directly
        let payload = [0x15u8, 0, 0, 0, 1, 0, 0];
        let mut inner = StreamBuffer::new(&payload);
        inner.begin_read();
        scan(&mut ctx, &mut frame, &mut inner, &mut tag);

        assert_eq!(ctx.info.captions, 1);
        assert_eq!(ctx.info.forced_captions, 0);
        assert_eq!(tag.as_deref(), Some("N"));
        assert!(*ctx.is_vbr);
    }

    #[test]
    fn finished_frames_are_not_counted() {
        let (mut stream, _) = graphics_stream();
        let mut ctx = GraphicsCtx::of(&mut stream).unwrap();
        let mut frame = Frame {
            finished: true,
            ..Frame::default()
        };
        let payload = [0x15u8, 0, 0, 0, 1, 0, 0];
        let mut inner = StreamBuffer::new(&payload);
        inner.begin_read();
        let mut tag = None;
        scan(&mut ctx, &mut frame, &mut inner, &mut tag);

        assert_eq!(ctx.info.captions, 0);
        assert_eq!(tag, None);
    }

    #[test]
    fn forced_frames_are_counted_separately() {
        let (mut stream, _) = graphics_stream();
        let mut ctx = GraphicsCtx::of(&mut stream).unwrap();
        let mut frame = Frame {
            forced: true,
            ..Frame::default()
        };
        let payload = [0x15u8, 0, 0, 0, 1, 0, 0];
        let mut inner = StreamBuffer::new(&payload);
        inner.begin_read();
        let mut tag = None;
        scan(&mut ctx, &mut frame, &mut inner, &mut tag);

        assert_eq!(ctx.info.forced_captions, 1);
        assert_eq!(tag.as_deref(), Some("F"));
    }

    #[test]
    fn end_of_display_marks_the_frame_finished() {
        let (mut stream, _) = graphics_stream();
        let mut ctx = GraphicsCtx::of(&mut stream).unwrap();
        let mut frame = Frame::default();
        let payload = [0x80u8];
        let mut inner = StreamBuffer::new(&payload);
        inner.begin_read();
        let mut tag = None;
        scan(&mut ctx, &mut frame, &mut inner, &mut tag);
        assert!(frame.finished);
    }
}
