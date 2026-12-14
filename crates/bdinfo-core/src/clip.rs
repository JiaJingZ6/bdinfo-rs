//! Port of `BDInfo/BDROM/TSStreamClip.cs`.
//!
//! A clip is one `<PlayItem>`: a time window into one `.m2ts` file. The playlist
//! owns a list of them, and the demuxer accumulates that window's payload bytes,
//! packets and presentation seconds onto the clip as it scans.
//!
//! # Time bases
//!
//! `time_in` / `time_out` are absolute PTS seconds inside the referenced stream.
//! `relative_time_in` / `relative_time_out` are offsets into the playlist, i.e.
//! the concatenation of all previous base-view clips.

/// One playlist item: a time window into a stream file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamClip {
    /// Stream file name, e.g. `"00001.M2TS"`.
    pub name: String,
    /// 0 for the base view, 1.. for additional angles.
    pub angle_index: usize,

    /// Absolute start PTS in seconds.
    pub time_in: f64,
    /// Absolute end PTS in seconds.
    pub time_out: f64,
    /// Start offset within the playlist, in seconds.
    pub relative_time_in: f64,
    /// End offset within the playlist, in seconds.
    pub relative_time_out: f64,
    /// `time_out - time_in`.
    pub length: f64,
    /// `length / playlist length so far`.
    ///
    /// The original divides by the running total *before* adding the clip, so
    /// the first clip of a playlist yields `length / 0.0` — a positive infinity
    /// that compares greater than the 0.01 threshold used elsewhere. Kept as-is.
    pub relative_length: f64,

    /// Size of the referenced stream file in bytes.
    pub file_size: u64,
    /// Size of the interleaved `.ssif` file, 0 when absent.
    pub interleaved_file_size: u64,

    /// Payload bytes accumulated by the demuxer for this window.
    pub payload_bytes: u64,
    /// Transport packets accumulated by the demuxer for this window.
    pub packet_count: u64,
    /// Presentation seconds accumulated by the demuxer for this window.
    pub packet_seconds: f64,

    /// Chapter marks inside this clip, as absolute PTS seconds.
    pub chapters: Vec<f64>,
}

impl StreamClip {
    /// Name shown in the report: the interleaved `.SSIF` when one exists and
    /// SSIF handling is on, else the stream file name.
    ///
    /// Mirrors `TSStreamClip.DisplayName`, which swaps in
    /// `StreamFile.InterleavedFile.Name` for 3D presentations.
    #[must_use]
    pub fn display_name(&self, enable_ssif: bool) -> String {
        if enable_ssif && self.interleaved_file_size > 0 {
            if let Some((stem, _)) = self.name.rsplit_once('.') {
                return format!("{stem}.SSIF");
            }
        }
        self.name.clone()
    }

    /// Bytes attributed to this window, at 192 bytes per packet.
    #[must_use]
    pub const fn packet_size(&self) -> u64 {
        self.packet_count * 192
    }

    /// Bitrate implied by the accumulated bytes and seconds.
    #[must_use]
    pub fn packet_bit_rate(&self) -> u64 {
        if self.packet_seconds > 0.0 {
            (self.packet_size() as f64 * 8.0 / self.packet_seconds).round() as u64
        } else {
            0
        }
    }

    /// Reset the counters the demuxer fills in.
    ///
    /// Mirrors the clip half of `TSPlaylistFile.ClearBitrates`: the timing and
    /// size fields survive, only the measurements are dropped.
    pub fn clear_bitrates(&mut self) {
        self.payload_bytes = 0;
        self.packet_count = 0;
        self.packet_seconds = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_size_uses_192_byte_units() {
        let clip = StreamClip {
            packet_count: 3,
            ..StreamClip::default()
        };
        assert_eq!(clip.packet_size(), 576);
    }

    #[test]
    fn bit_rate_needs_a_positive_window() {
        let mut clip = StreamClip {
            packet_count: 100,
            packet_seconds: 0.0,
            ..StreamClip::default()
        };
        assert_eq!(clip.packet_bit_rate(), 0);

        clip.packet_seconds = 2.0;
        // 100 * 192 * 8 / 2 = 76800
        assert_eq!(clip.packet_bit_rate(), 76_800);
    }

    #[test]
    fn clear_bitrates_keeps_timing() {
        let mut clip = StreamClip {
            time_in: 1.5,
            length: 2.5,
            payload_bytes: 10,
            packet_count: 4,
            packet_seconds: 0.5,
            ..StreamClip::default()
        };
        clip.clear_bitrates();
        assert_eq!(clip.time_in, 1.5);
        assert_eq!(clip.length, 2.5);
        assert_eq!(clip.payload_bytes, 0);
        assert_eq!(clip.packet_count, 0);
        assert_eq!(clip.packet_seconds, 0.0);
    }
}
