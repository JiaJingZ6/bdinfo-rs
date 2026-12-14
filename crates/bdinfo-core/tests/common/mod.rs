//! Shared fixtures for the integration tests.
//!
//! The stream-file builder writes 192-byte units (4-byte arrival timestamp plus
//! one 188-byte transport packet), which is what Blu-ray `.m2ts` actually is and
//! what the demuxer assumes.
#![allow(dead_code)]

pub const PAT_PID: u16 = 0x0000;
pub const PMT_PID: u16 = 0x0100;
pub const VIDEO_PID: u16 = 0x1011;
pub const AUDIO_PID: u16 = 0x1100;

pub const TS_HEADER: usize = 4;
pub const PACKET_PAYLOAD: usize = 188 - TS_HEADER;

/// Payload per video PES used by most tests; spans two TS packets.
pub const VIDEO_PES_PAYLOAD: usize = 300;
/// Payload per audio PES; the 9-byte PES header makes it span two packets too.
pub const AUDIO_PES_PAYLOAD: usize = 300;

/// Builds a synthetic `.m2ts` in memory.
#[derive(Default)]
pub struct Fixture {
    bytes: Vec<u8>,
}

impl Fixture {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one 192-byte unit: 4-byte arrival timestamp, then the TS packet.
    pub fn push_packet(&mut self, pid: u16, pusi: bool, adaptation: Option<&[u8]>, payload: &[u8]) {
        let afc = if adaptation.is_some() { 0x3 } else { 0x1 };
        let mut packet = Vec::with_capacity(188);

        packet.push(0x47);
        let mut b1 = ((pid >> 8) & 0x1f) as u8;
        if pusi {
            b1 |= 0x40;
        }
        packet.push(b1);
        packet.push((pid & 0xff) as u8);
        packet.push(afc << 4);

        if let Some(af) = adaptation {
            packet.push(af.len() as u8);
            packet.extend_from_slice(af);
        }
        packet.extend_from_slice(payload);

        assert_eq!(packet.len(), 188, "packet must be exactly 188 bytes");

        self.bytes.extend_from_slice(&[0, 0, 0, 0]);
        self.bytes.extend_from_slice(&packet);
    }

    /// Emit a PAT declaring program 1 -> [`PMT_PID`].
    pub fn push_pat(&mut self) {
        let mut section = vec![
            0x00, // pointer_field
            0x00, // table_id
            0xB0, // section_syntax_indicator + top of length
            0x0D, // section_length = 13
            0x00,
            0x01, // transport_stream_id
            0xC1, // version 0, current_next_indicator 1
            0x00, // section_number
            0x00, // last_section_number
            0x00,
            0x01, // program_number 1
            0xE0 | (PMT_PID >> 8) as u8,
            (PMT_PID & 0xff) as u8,
            0x00,
            0x00,
            0x00,
            0x00, // CRC32 (not validated by the parser)
        ];
        section.resize(PACKET_PAYLOAD, 0xFF);
        self.push_packet(PAT_PID, true, None, &section);
    }

    /// Emit a PMT declaring the given `(stream_type, pid)` pairs.
    pub fn push_pmt(&mut self, entries: &[(u8, u16)]) {
        // program_number(2) + version(1) + section_number(1) + last(1)
        // + PCR_PID(2) + program_info_length(2) + entries + CRC(4)
        let section_length = 9 + entries.len() * 5 + 4;

        let mut section = vec![
            0x00, // pointer_field
            0x02, // table_id
            0xB0 | ((section_length >> 8) as u8 & 0x0F),
            (section_length & 0xFF) as u8,
            0x00,
            0x01, // program_number
            0xC1, // version 0, current_next 1
            0x00, // section_number
            0x00, // last_section_number
            0xE0 | (VIDEO_PID >> 8) as u8,
            (VIDEO_PID & 0xff) as u8, // PCR_PID
            0xF0,
            0x00, // program_info_length = 0
        ];
        for (ty, pid) in entries {
            section.push(*ty);
            section.push(0xE0 | ((pid >> 8) as u8 & 0x1F));
            section.push((pid & 0xff) as u8);
            section.push(0xF0); // ES_info_length high
            section.push(0x00); // ES_info_length low
        }
        section.extend_from_slice(&[0, 0, 0, 0]); // CRC32
        section.resize(PACKET_PAYLOAD, 0xFF);
        self.push_packet(PMT_PID, true, None, &section);
    }

    /// Declare the usual AVC + AC-3 pair.
    pub fn push_default_pmt(&mut self) {
        self.push_pmt(&[(0x1B, VIDEO_PID), (0x81, AUDIO_PID)]);
    }

    /// Encode a 33-bit PTS into its five PES bytes.
    pub fn pts_bytes(pts: u64) -> [u8; 5] {
        [
            0x21 | (((pts >> 29) & 0x0E) as u8),
            ((pts >> 22) & 0xFF) as u8,
            0x01 | (((pts >> 14) & 0xFE) as u8),
            ((pts >> 7) & 0xFF) as u8,
            0x01 | (((pts << 1) & 0xFE) as u8),
        ]
    }

    /// Emit a video PES carrying `payload_len` payload bytes and a PTS.
    pub fn push_video_pes(&mut self, pts: u64, payload_len: usize) {
        let mut pes = Vec::new();
        pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xE0]);
        let packet_length = 3 + 5 + payload_len;
        pes.push((packet_length >> 8) as u8);
        pes.push((packet_length & 0xff) as u8);
        pes.extend_from_slice(&[0x80, 0x80, 0x05]);
        pes.extend_from_slice(&Self::pts_bytes(pts));
        pes.extend(std::iter::repeat(0xAA).take(payload_len));

        self.push_pes(VIDEO_PID, &pes);
    }

    /// Emit an audio PES carrying `payload_len` payload bytes, without a PTS.
    pub fn push_audio_pes(&mut self, payload_len: usize) {
        let mut pes = Vec::new();
        pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xBD]);
        let packet_length = 3 + payload_len;
        pes.push((packet_length >> 8) as u8);
        pes.push((packet_length & 0xff) as u8);
        pes.extend_from_slice(&[0x80, 0x00, 0x00]);
        pes.extend(std::iter::repeat(0x55).take(payload_len));

        self.push_pes(AUDIO_PID, &pes);
    }

    /// Split a PES across TS packets, padding the tail with an adaptation field
    /// so that no stuffing bytes are ever counted as payload.
    pub fn push_pes(&mut self, pid: u16, pes: &[u8]) {
        let mut rest = pes;
        let mut first = true;
        while !rest.is_empty() {
            if rest.len() >= PACKET_PAYLOAD {
                self.push_packet(pid, first, None, &rest[..PACKET_PAYLOAD]);
                rest = &rest[PACKET_PAYLOAD..];
            } else {
                let adapt_len = PACKET_PAYLOAD - rest.len() - 1;
                let mut af = vec![0u8];
                af.resize(adapt_len, 0xFF);
                self.push_packet(pid, first, Some(&af), rest);
                rest = &[];
            }
            first = false;
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

// ---------------------------------------------------------------------------
// Clip info (.clpi) builder
// ---------------------------------------------------------------------------

/// Offset of the ClipInfo block pointer inside the header.
const CLIP_INDEX: u32 = 40;

/// Builds a minimal but structurally faithful `.clpi` buffer.
pub struct ClipFixture {
    body: Vec<u8>,
}

impl Default for ClipFixture {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipFixture {
    pub fn new() -> Self {
        let mut body = vec![0u8; 10];
        body[0..8].copy_from_slice(b"HDMV0200");
        Self { body }
    }

    /// Append one `StreamCodingInfo` entry.
    pub fn push(mut self, pid: u16, coding: &[u8]) -> Self {
        self.body.extend_from_slice(&pid.to_be_bytes());
        self.body.push(coding.len() as u8);
        self.body.extend_from_slice(coding);
        self
    }

    pub fn finish(mut self) -> Vec<u8> {
        let mut count = 0u8;
        let mut offset = 10;
        while offset < self.body.len() {
            offset += 3 + self.body[offset + 2] as usize;
            count += 1;
        }
        self.body[8] = count;

        let mut file = vec![0u8; CLIP_INDEX as usize];
        file[0..8].copy_from_slice(b"HDMV0200");
        file[12..16].copy_from_slice(&CLIP_INDEX.to_be_bytes());
        file.extend_from_slice(&(self.body.len() as u32).to_be_bytes());
        file.extend_from_slice(&self.body);
        file
    }
}

// ---------------------------------------------------------------------------
// Playlist (.mpls) builder
// ---------------------------------------------------------------------------

/// One `<PlayItem>` for [`PlaylistFixture`].
pub struct ItemSpec {
    /// Five-character clip stem, e.g. `"00001"`.
    pub name: &'static str,
    pub time_in: u32,
    pub time_out: u32,
    /// Additional angle clip stems; empty for a single-angle item.
    pub angle_names: Vec<&'static str>,
    pub videos: Vec<Vec<u8>>,
    pub audios: Vec<Vec<u8>>,
    /// Presentation graphics and text descriptors share the PG count.
    pub graphics: Vec<Vec<u8>>,
}

impl ItemSpec {
    pub fn new(name: &'static str, time_in: u32, time_out: u32) -> Self {
        Self {
            name,
            time_in,
            time_out,
            angle_names: Vec::new(),
            videos: Vec::new(),
            audios: Vec::new(),
            graphics: Vec::new(),
        }
    }
}

/// Video stream descriptor: `(stream_type, format_and_rate, aspect)`.
pub fn video_descriptor(pid: u16, format: u8, rate: u8, aspect: u8) -> Vec<u8> {
    let mut out = vec![3, 1, (pid >> 8) as u8, (pid & 0xff) as u8];
    out.extend_from_slice(&[5, 0x1B, (format << 4) | rate, aspect << 4, 0, 0]);
    out
}

/// Audio stream descriptor: layout nibble, sample-rate nibble, language.
pub fn audio_descriptor(pid: u16, layout: u8, rate: u8, lang: [u8; 3]) -> Vec<u8> {
    let mut out = vec![3, 1, (pid >> 8) as u8, (pid & 0xff) as u8];
    out.extend_from_slice(&[5, 0x81, (layout << 4) | rate]);
    out.extend_from_slice(&lang);
    out
}

/// Presentation graphics descriptor.
pub fn graphics_descriptor(pid: u16, lang: [u8; 3]) -> Vec<u8> {
    let mut out = vec![3, 1, (pid >> 8) as u8, (pid & 0xff) as u8];
    out.push(6);
    out.push(0x90);
    out.extend_from_slice(&lang);
    out.push(0);
    out.push(0);
    out
}

/// Text subtitle descriptor.
pub fn subtitle_descriptor(pid: u16, lang: [u8; 3]) -> Vec<u8> {
    let mut out = vec![3, 1, (pid >> 8) as u8, (pid & 0xff) as u8];
    out.extend_from_slice(&[5, 0x92, 0]);
    out.extend_from_slice(&lang);
    out
}

/// Builds a `.mpls` buffer laid out the way the parser walks it.
#[derive(Default)]
pub struct PlaylistFixture {
    items: Vec<Vec<u8>>,
    marks: Vec<(usize, u32)>,
}

impl PlaylistFixture {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_item(&mut self, spec: ItemSpec) {
        let ItemSpec {
            name,
            time_in,
            time_out,
            angle_names,
            videos,
            audios,
            graphics,
        } = spec;

        let mut c = Vec::new();
        c.extend_from_slice(name.as_bytes());
        c.extend_from_slice(b"M2TS");
        c.push(0);
        c.push(if angle_names.is_empty() { 0 } else { 0x10 });
        c.push(0);
        c.extend_from_slice(&time_in.to_be_bytes());
        c.extend_from_slice(&time_out.to_be_bytes());
        c.extend_from_slice(&[0u8; 12]);

        if !angle_names.is_empty() {
            c.push((angle_names.len() + 1) as u8);
            c.push(0);
            for name in &angle_names {
                c.extend_from_slice(name.as_bytes());
                c.extend_from_slice(b"M2TS");
                c.push(0);
            }
        }

        c.extend_from_slice(&0u16.to_be_bytes()); // stream info length
        c.extend_from_slice(&[0u8; 2]);
        c.push(videos.len() as u8);
        c.push(audios.len() as u8);
        c.push(graphics.len() as u8);
        c.push(0); // IG
        c.push(0); // secondary audio
        c.push(0); // secondary video
        c.push(0); // PiP
        c.extend_from_slice(&[0u8; 5]);

        for group in [&videos, &audios, &graphics] {
            for descriptor in group {
                c.extend_from_slice(descriptor);
            }
        }

        let mut item = Vec::with_capacity(c.len() + 2);
        item.extend_from_slice(&(c.len() as u16).to_be_bytes());
        item.extend_from_slice(&c);
        self.items.push(item);
    }

    /// Mark a chapter at `ticks` inside item `index`.
    pub fn push_chapter(&mut self, index: usize, ticks: u32) {
        self.marks.push((index, ticks));
    }

    pub fn finish(self) -> Vec<u8> {
        const HEADER_LEN: usize = 0x40;

        let mut playlist = Vec::new();
        playlist.extend_from_slice(&0u32.to_be_bytes()); // playlist length
        playlist.extend_from_slice(&0u16.to_be_bytes()); // reserved
        playlist.extend_from_slice(&(self.items.len() as u16).to_be_bytes());
        playlist.extend_from_slice(&0u16.to_be_bytes()); // sub play items
        for item in &self.items {
            playlist.extend_from_slice(item);
        }

        let playlist_offset = HEADER_LEN as u32;
        let chapters_offset = playlist_offset + playlist.len() as u32;

        let mut chapters = Vec::new();
        chapters.extend_from_slice(&0u32.to_be_bytes());
        chapters.extend_from_slice(&(self.marks.len() as u16).to_be_bytes());
        for (index, ticks) in &self.marks {
            let mut mark = [0u8; 14];
            mark[1] = 1;
            mark[2] = (*index >> 8) as u8;
            mark[3] = (*index & 0xff) as u8;
            mark[4..8].copy_from_slice(&ticks.to_be_bytes());
            chapters.extend_from_slice(&mark);
        }

        let mut file = vec![0u8; HEADER_LEN];
        file[0..8].copy_from_slice(b"MPLS0200");
        file[8..12].copy_from_slice(&playlist_offset.to_be_bytes());
        file[12..16].copy_from_slice(&chapters_offset.to_be_bytes());
        file.extend_from_slice(&playlist);
        file.extend_from_slice(&chapters);
        file
    }
}
