//! Port of `BDInfo/BDROM/TSStreamBuffer.cs`.
//!
//! The C# original is a hybrid cursor: a byte position plus a sub-byte bit
//! offset, with H.26x emulation-prevention (`0x000003`) skipping applied inside
//! every read. Bit reads and byte reads move the same position, so a codec can
//! mix `ReadByte` and `ReadBits` on one stream of payload bytes.
//!
//! This port keeps that shape deliberately. The stage ⑤ codec parsers are
//! mechanical transcriptions of the originals, and they depend on the exact
//! position arithmetic (`pos + (skipBits >> 3) + skippedBytes`) — a "cleaner"
//! bit reader would silently change where they resume.
//!
//! Out-of-range reads return `None` / zero rather than throwing, mirroring how
//! the original tolerates junk: it catches at the call site, not here.

/// Byte-level cursor over one PES payload with a sub-byte bit offset.
#[derive(Debug, Clone)]
pub struct StreamBuffer<'a> {
    data: &'a [u8],
    /// Mirrors `_bufferLength`, i.e. how much payload was appended.
    len: usize,
    /// Mirrors `_stream.Position`.
    pos: usize,
    /// Mirrors `_skipBits`.
    skip_bits: usize,
    /// Mirrors `_skippedBytes`, reset by each bit read.
    skipped_bytes: usize,
    /// Mirrors `TransferLength`: total bytes ever handed to the buffer.
    pub transfer_length: usize,
}

impl<'a> StreamBuffer<'a> {
    /// Wrap a payload. `transfer_length` starts at the payload size, matching
    /// what `Add()` accumulates for a fresh buffer.
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            len: data.len(),
            pos: 0,
            skip_bits: 0,
            skipped_bytes: 0,
            transfer_length: data.len(),
        }
    }

    /// Payload length in bytes (`Length` in the original).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// True when there is no payload.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Current byte position (`Position` in the original).
    #[must_use]
    pub const fn position(&self) -> usize {
        self.pos
    }

    /// Rewind to the start, clearing the bit offset. This is `BeginRead()`.
    pub const fn begin_read(&mut self) {
        self.pos = 0;
        self.skip_bits = 0;
        self.skipped_bytes = 0;
    }

    /// Clear only the bit offset, leaving the byte position alone.
    ///
    /// `BSResetBits()` in the original; the SEI mastering-display parser calls
    /// it before reading 16-bit pairs, which also discards a pending bit
    /// offset it never re-consumes.
    pub const fn reset_bits(&mut self) {
        self.skip_bits = 0;
    }

    /// Bits left, `DataBitStreamRemain()`.
    #[must_use]
    pub const fn remaining_bits(&self) -> i64 {
        ((self.len - self.pos) * 8) as i64 - self.skip_bits as i64
    }

    /// Whole bytes left, `DataBitStreamRemainBytes()`.
    #[must_use]
    pub const fn remaining_bytes(&self) -> usize {
        self.len - self.pos
    }

    /// Move the byte cursor. Equivalent to `Seek(offset, SeekOrigin.Current)`.
    pub fn seek(&mut self, offset: i64) {
        let target = self.pos as i64 + offset;
        self.pos = target.max(0) as usize;
    }

    /// Read one byte, optionally skipping the H.26x emulation-prevention byte.
    ///
    /// `None` means the cursor is past the payload; callers in the original
    /// either check for that (`ReadBytes`) or keep going on stale data, which
    /// this port models as a zero byte.
    pub fn read_byte(&mut self, skip_emulation: bool) -> Option<u8> {
        if self.pos >= self.len {
            self.pos += 1;
            return None;
        }

        let mut pos = self.pos;
        let mut byte = self.data[pos];

        if skip_emulation
            && byte == 0x03
            && pos > 2
            && self.data[pos - 2] == 0x00
            && self.data[pos - 1] == 0x00
        {
            pos += 1;
            byte = self.data.get(pos).copied().unwrap_or(0);
            self.skipped_bytes += 1;
        }

        self.pos = pos + 1;
        Some(byte)
    }

    /// Read one byte without emulation skipping.
    pub fn read_byte_plain(&mut self) -> Option<u8> {
        self.read_byte(false)
    }

    /// Read `n` raw bytes without moving the bit offset.
    ///
    /// Mirrors the original's off-by-one: a request that lands exactly on the
    /// end is rejected, because the check is `pos + bytes >= length`.
    pub fn read_bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.pos + n >= self.len {
            return None;
        }
        let start = self.pos;
        self.pos += n;
        Some(&self.data[start..start + n])
    }

    /// Read a single bit as a bool (`ReadBool`).
    pub fn read_bool(&mut self, skip_emulation: bool) -> bool {
        let pos = self.pos;
        self.skipped_bytes = 0;
        if pos == self.len {
            return false;
        }

        let byte = self.read_byte(skip_emulation).unwrap_or(0);
        let value = (byte >> (7 - self.skip_bits)) & 1 == 1;

        self.skip_bits += 1;
        self.pos = pos + (self.skip_bits >> 3) + self.skipped_bytes;
        self.skip_bits %= 8;
        value
    }

    /// Read `n` bits MSB-first (`ReadBits2` / `ReadBits4` / `ReadBits8`).
    ///
    /// The three C# variants differ only in how many bytes they preload (2, 4
    /// or 8); all of them extract the same `[skip_bits, skip_bits + n)` window,
    /// so one implementation covers them.
    pub fn read_bits(&mut self, n: u32, skip_emulation: bool) -> u64 {
        if n == 0 {
            return 0;
        }

        let start = self.pos;
        self.skipped_bytes = 0;

        let total = self.skip_bits + n as usize;
        let need_bytes = total.div_ceil(8);

        let mut acc = 0u64;
        let mut got = 0usize;
        for _ in 0..need_bytes {
            match self.read_byte(skip_emulation) {
                Some(byte) => {
                    acc = (acc << 8) | u64::from(byte);
                    got += 1;
                }
                None => break,
            }
        }

        let available = got * 8;
        let value = if available >= total {
            (acc >> (available - total)) & low_mask(n as usize)
        } else if available > self.skip_bits {
            (acc & low_mask(available - self.skip_bits)) << (total - available)
        } else {
            0
        };

        self.pos = start + (total >> 3) + self.skipped_bytes;
        self.skip_bits = total % 8;
        value
    }

    /// Skip `n` bits, in 16-bit chunks as `BSSkipBits` does.
    pub fn skip_bits(&mut self, bits: usize, skip_emulation: bool) {
        let mut remaining = bits;
        while remaining > 0 {
            let chunk = remaining.min(16);
            self.read_bits(chunk as u32, skip_emulation);
            remaining -= chunk;
        }
    }

    /// Finish the current byte if a bit offset is pending (`BSSkipNextByte`).
    pub fn skip_next_byte(&mut self) {
        if self.skip_bits > 0 {
            self.skip_bits(8 - self.skip_bits, false);
        }
    }

    /// Skip forward `bytes`, or backward when negative (`BSSkipBytes`).
    pub fn skip_bytes(&mut self, bytes: i64, skip_emulation: bool) {
        if bytes > 0 {
            for _ in 0..bytes {
                self.read_byte(skip_emulation);
            }
        } else {
            let target = self.pos as i64 + (self.skip_bits >> 3) as i64 + bytes;
            self.pos = target.max(0) as usize;
        }
    }

    /// Read an unsigned Exp-Golomb code (`ReadExp`).
    pub fn read_exp(&mut self, skip_emulation: bool) -> u32 {
        let mut leading_zeroes = 0u32;
        while self.remaining_bits() > 0 && !self.read_bool(skip_emulation) {
            leading_zeroes += 1;
        }
        // `Math.Pow(2, leadingZeroes) - 1 + ReadBits4(leadingZeroes)`.
        let base = if leading_zeroes >= 32 {
            u32::MAX
        } else {
            (1u32 << leading_zeroes) - 1
        };
        let suffix = self.read_bits(leading_zeroes, skip_emulation) as u32;
        base.wrapping_add(suffix)
    }

    /// Skip one unsigned Exp-Golomb code (`SkipExp`).
    pub fn skip_exp(&mut self, skip_emulation: bool) {
        let mut leading_zeroes = 0u32;
        while self.remaining_bits() > 0 && !self.read_bool(skip_emulation) {
            leading_zeroes += 1;
        }
        self.skip_bits(leading_zeroes as usize, skip_emulation);
    }

    /// Skip `num` unsigned Exp-Golomb codes (`SkipExpMulti`).
    pub fn skip_exp_multi(&mut self, num: usize, skip_emulation: bool) {
        for _ in 0..num {
            self.skip_exp(skip_emulation);
        }
    }
}

/// `(1 << n) - 1`, saturating at a full word.
const fn low_mask(n: usize) -> u64 {
    if n >= 64 {
        u64::MAX
    } else {
        (1u64 << n) - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bits_across_bytes() {
        let data = [0b1011_0010, 0b1100_0000];
        let mut b = StreamBuffer::new(&data);
        assert_eq!(b.read_bits(3, false), 0b101);
        assert_eq!(b.read_bits(5, false), 0b1_0010);
        assert_eq!(b.read_bits(2, false), 0b11);
        assert_eq!(b.position(), 1);
    }

    #[test]
    fn byte_reads_and_bit_reads_share_a_cursor() {
        let data = [0xaa, 0x5c, 0xcc];
        let mut b = StreamBuffer::new(&data);
        assert_eq!(b.read_byte(false), Some(0xaa));
        assert_eq!(b.read_bits(4, false), 0x5);
        // The cursor sits at byte 1 with a 4-bit offset, so this reads the low
        // nibble of 0x5c rather than the high nibble of the next byte.
        assert_eq!(b.read_bits(4, false), 0xc);
        assert_eq!(b.position(), 2);
        assert_eq!(b.read_byte(false), Some(0xcc));
    }

    #[test]
    fn skips_emulation_prevention_bytes() {
        // The original only looks for the two zeroes at `pos - 2` and `pos - 1`
        // when `pos > 2`, so the check needs a leading byte to fire.
        let data = [0xaa, 0x00, 0x00, 0x03, 0x01];
        let mut b = StreamBuffer::new(&data);
        assert_eq!(b.read_byte(true), Some(0xaa));
        assert_eq!(b.read_byte(true), Some(0x00));
        assert_eq!(b.read_byte(true), Some(0x00));
        // The 0x03 is a prevention byte and is dropped.
        assert_eq!(b.read_byte(true), Some(0x01));
        assert_eq!(b.position(), 5);
    }

    #[test]
    fn emulation_prevention_is_best_effort_at_the_start() {
        // Faithful to the original: at `pos == 2` the guard is false, so a
        // payload that begins with 00 00 03 keeps the 0x03.
        let data = [0x00, 0x00, 0x03, 0x01];
        let mut b = StreamBuffer::new(&data);
        assert_eq!(b.read_byte(true), Some(0x00));
        assert_eq!(b.read_byte(true), Some(0x00));
        assert_eq!(b.read_byte(true), Some(0x03));
    }

    #[test]
    fn emulation_prevention_needs_two_leading_zeroes() {
        let data = [0x01, 0x00, 0x03, 0x02];
        let mut b = StreamBuffer::new(&data);
        assert_eq!(b.read_byte(true), Some(0x01));
        assert_eq!(b.read_byte(true), Some(0x00));
        // Only one zero before the 0x03, so it is real data.
        assert_eq!(b.read_byte(true), Some(0x03));
    }

    #[test]
    fn read_bytes_rejects_an_exact_fit() {
        let data = [0u8; 4];
        let mut b = StreamBuffer::new(&data);
        // `pos + bytes >= length` is the original's check.
        assert!(b.read_bytes(4).is_none());
        assert_eq!(b.read_bytes(3), Some(&data[..3][..]));
    }

    #[test]
    fn skip_bytes_moves_backwards_from_the_bit_position() {
        let data = [0u8; 8];
        let mut b = StreamBuffer::new(&data);
        b.read_bits(16, false);
        assert_eq!(b.position(), 2);
        b.skip_bytes(-1, false);
        assert_eq!(b.position(), 1);
    }

    #[test]
    fn exp_golomb_matches_known_codes() {
        // ue: "1"=0, "010"=1, "011"=2, "00100"=3 -> 1 010 011 00100
        let data = [0b1010_0110, 0b0100_0000];
        let mut b = StreamBuffer::new(&data);
        assert_eq!(b.read_exp(false), 0);
        assert_eq!(b.read_exp(false), 1);
        assert_eq!(b.read_exp(false), 2);
        assert_eq!(b.read_exp(false), 3);
    }

    #[test]
    fn skip_exp_advances_like_read_exp() {
        let data = [0b1010_0110, 0b0100_0000];
        let mut a = StreamBuffer::new(&data);
        let mut c = StreamBuffer::new(&data);
        a.read_exp(false);
        a.read_exp(false);
        c.skip_exp(false);
        c.skip_exp(false);
        assert_eq!(a.position(), c.position());
    }

    #[test]
    fn remaining_bits_accounts_for_the_bit_offset() {
        let data = [0u8; 2];
        let mut b = StreamBuffer::new(&data);
        b.read_bits(3, false);
        assert_eq!(b.remaining_bits(), 13);
        // Whole bytes are counted from the byte cursor, which has not moved.
        assert_eq!(b.remaining_bytes(), 2);

        b.read_bits(5, false);
        assert_eq!(b.position(), 1);
        assert_eq!(b.remaining_bytes(), 1);
    }
}
