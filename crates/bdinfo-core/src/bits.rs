//! Port of `BDInfo/BDROM/TSStreamBuffer.cs`.
//!
//! The C# original is a bit-level cursor over a reusable byte buffer, with
//! `ReadBits2`, `BSSkipBits`, `BSReadBits` and friends mutating shared state.
//! Rust gets a plain borrow-based reader instead: no aliasing, no `Reset()`
//! calls, and out-of-bounds reads are an `Err` rather than an exception.
//!
//! Exp-Golomb decoding is included here because it is the single primitive the
//! AVC and HEVC parsers in stage ⑤ are built on, and it is cheap to pin down
//! with tests now.

use std::fmt;

/// Errors produced by the bit reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitError {
    /// Not enough bits left to satisfy the request.
    UnexpectedEof {
        /// Bits requested.
        needed: usize,
        /// Bits actually remaining.
        remaining: usize,
    },
    /// A bit count above 64 was requested.
    LengthOverflow {
        /// Bits requested.
        requested: u32,
    },
}

impl fmt::Display for BitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { needed, remaining } => write!(
                f,
                "unexpected end of bitstream: needed {needed} bits, {remaining} remaining"
            ),
            Self::LengthOverflow { requested } => {
                write!(f, "bit count {requested} exceeds the 64-bit limit")
            }
        }
    }
}

impl std::error::Error for BitError {}

/// Most-significant-bit-first reader over a byte slice.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    /// Wrap a byte slice.
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    /// Current position in bits from the start of the buffer.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.bit_pos
    }

    /// Total buffer length in bits.
    #[must_use]
    pub const fn len_bits(&self) -> usize {
        self.data.len() * 8
    }

    /// Bits still available.
    #[must_use]
    pub const fn remaining_bits(&self) -> usize {
        self.len_bits() - self.bit_pos
    }

    /// True when the buffer is exhausted.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.remaining_bits() == 0
    }

    /// Advance to the next byte boundary.
    pub fn align_to_byte(&mut self) {
        self.bit_pos = (self.bit_pos + 7) & !7;
        if self.bit_pos > self.len_bits() {
            self.bit_pos = self.len_bits();
        }
    }

    /// Read a single bit as 0 or 1.
    pub fn read_bit(&mut self) -> Result<u32, BitError> {
        if self.bit_pos >= self.len_bits() {
            return Err(BitError::UnexpectedEof {
                needed: 1,
                remaining: 0,
            });
        }
        let byte = self.data[self.bit_pos >> 3];
        let bit = u32::from((byte >> (7 - (self.bit_pos & 7))) & 1);
        self.bit_pos += 1;
        Ok(bit)
    }

    /// Read `count` bits (max 64) as an unsigned value, MSB first.
    pub fn read_bits(&mut self, count: u32) -> Result<u64, BitError> {
        if count == 0 {
            return Ok(0);
        }
        if count > 64 {
            return Err(BitError::LengthOverflow { requested: count });
        }
        if self.remaining_bits() < count as usize {
            return Err(BitError::UnexpectedEof {
                needed: count as usize,
                remaining: self.remaining_bits(),
            });
        }

        let mut value = 0u64;
        for _ in 0..count {
            let byte = self.data[self.bit_pos >> 3];
            let bit = (byte >> (7 - (self.bit_pos & 7))) & 1;
            value = (value << 1) | u64::from(bit);
            self.bit_pos += 1;
        }
        Ok(value)
    }

    /// Skip `count` bits.
    pub fn skip_bits(&mut self, count: usize) -> Result<(), BitError> {
        if self.remaining_bits() < count {
            return Err(BitError::UnexpectedEof {
                needed: count,
                remaining: self.remaining_bits(),
            });
        }
        self.bit_pos += count;
        Ok(())
    }

    /// Read an unsigned Exp-Golomb code (`ue(v)` in H.264/H.265 syntax tables).
    pub fn read_ue(&mut self) -> Result<u64, BitError> {
        let mut leading_zeros = 0u32;
        while self.read_bit()? == 0 {
            leading_zeros += 1;
            if leading_zeros > 63 {
                return Err(BitError::LengthOverflow {
                    requested: leading_zeros,
                });
            }
        }
        if leading_zeros == 0 {
            return Ok(0);
        }
        let suffix = self.read_bits(leading_zeros)?;
        Ok((1u64 << leading_zeros) - 1 + suffix)
    }

    /// Read a signed Exp-Golomb code (`se(v)`), mapping `ue` to 0, 1, -1, 2, ...
    pub fn read_se(&mut self) -> Result<i64, BitError> {
        let ue = self.read_ue()?;
        if ue & 1 == 1 {
            Ok(ue.div_ceil(2) as i64)
        } else {
            Ok(-((ue / 2) as i64))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a reader from a `"0b101"`-style bit string.
    fn reader(bits: &str) -> BitReader<'static> {
        let cleaned: Vec<u8> = bits.bytes().filter(|b| *b == b'0' || *b == b'1').collect();
        assert_eq!(cleaned.len() % 8, 0, "test bit string must be byte-aligned");
        let bytes: Vec<u8> = cleaned
            .chunks(8)
            .map(|chunk| {
                chunk
                    .iter()
                    .fold(0u8, |acc, bit| (acc << 1) | u8::from(*bit == b'1'))
            })
            .collect();
        BitReader::new(Box::leak(bytes.into_boxed_slice()))
    }

    #[test]
    fn reads_bits_msb_first() {
        let mut r = BitReader::new(&[0b1011_0010, 0b1100_0000]);
        assert_eq!(r.read_bits(3).unwrap(), 0b101);
        assert_eq!(r.read_bits(5).unwrap(), 0b1_0010);
        assert_eq!(r.read_bits(2).unwrap(), 0b11);
        assert_eq!(r.remaining_bits(), 6);
    }

    #[test]
    fn reads_zero_bits() {
        let mut r = BitReader::new(&[0xff]);
        assert_eq!(r.read_bits(0).unwrap(), 0);
        assert_eq!(r.position(), 0);
    }

    #[test]
    fn reads_full_u64() {
        let data = [0xff_u8; 8];
        let mut r = BitReader::new(&data);
        assert_eq!(r.read_bits(64).unwrap(), u64::MAX);
    }

    #[test]
    fn reports_eof() {
        let mut r = BitReader::new(&[0xff]);
        assert_eq!(
            r.read_bits(9).unwrap_err(),
            BitError::UnexpectedEof {
                needed: 9,
                remaining: 8
            }
        );
    }

    #[test]
    fn rejects_oversized_read() {
        let mut r = BitReader::new(&[0xff; 16]);
        assert_eq!(
            r.read_bits(65).unwrap_err(),
            BitError::LengthOverflow { requested: 65 }
        );
    }

    #[test]
    fn skips_bits() {
        let mut r = BitReader::new(&[0b1111_0000]);
        r.skip_bits(4).unwrap();
        assert_eq!(r.read_bits(4).unwrap(), 0);
        assert!(r.skip_bits(1).is_err());
    }

    #[test]
    fn aligns_to_byte() {
        let mut r = BitReader::new(&[0xaa, 0xbb]);
        r.skip_bits(3).unwrap();
        r.align_to_byte();
        assert_eq!(r.position(), 8);
        assert_eq!(r.read_bits(8).unwrap(), 0xbb);
    }

    #[test]
    fn decodes_exp_golomb_unsigned() {
        // ue: "1"=0, "010"=1, "011"=2, "00100"=3, "00101"=4, "00110"=5
        assert_eq!(reader("10000000").read_ue().unwrap(), 0);
        assert_eq!(reader("01000000").read_ue().unwrap(), 1);
        assert_eq!(reader("01100000").read_ue().unwrap(), 2);
        assert_eq!(reader("00100000").read_ue().unwrap(), 3);
        assert_eq!(reader("00101000").read_ue().unwrap(), 4);
        assert_eq!(reader("00110000").read_ue().unwrap(), 5);
    }

    #[test]
    fn decodes_exp_golomb_signed() {
        // se: 0, 1, -1, 2, -2 correspond to ue 0, 1, 2, 3, 4
        assert_eq!(reader("10000000").read_se().unwrap(), 0);
        assert_eq!(reader("01000000").read_se().unwrap(), 1);
        assert_eq!(reader("01100000").read_se().unwrap(), -1);
        assert_eq!(reader("00100000").read_se().unwrap(), 2);
        assert_eq!(reader("00101000").read_se().unwrap(), -2);
    }

    #[test]
    fn exp_golomb_round_trips_in_sequence() {
        // ue(3) + ue(0) + se(-2) = 00100 1 00101 -> 00100100 10100000
        let mut r = reader("0010010010100000");
        assert_eq!(r.read_ue().unwrap(), 3);
        assert_eq!(r.read_ue().unwrap(), 0);
        assert_eq!(r.read_se().unwrap(), -2);
    }
}
