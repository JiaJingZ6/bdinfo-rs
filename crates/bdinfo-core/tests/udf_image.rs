//! Hermetic end-to-end test for ISO support.
//!
//! Builds a tiny but structurally valid UDF 1.02 image (single physical
//! partition, File Entries with `short_ad`) containing a minimal BDMV tree,
//! then opens it through [`Volume`] and [`Disc`] and checks that structure
//! files, stream files and interleaved files are all read from the image.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use bdinfo_core::udf::UdfImage;
use bdinfo_core::volume::Volume;
use bdinfo_core::Disc;

const SECTOR: usize = 2048;
const IMAGE_SECTORS: usize = 320;
const PARTITION: u32 = 288;

fn temp_image(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bdinfo-udf-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.join("disc.iso")
}

fn put16(sector: &mut [u8], at: usize, value: u16) {
    sector[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(sector: &mut [u8], at: usize, value: u32) {
    sector[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(sector: &mut [u8], at: usize, value: u64) {
    sector[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn tag(sector: &mut [u8], id: u16, crc_length: u16) {
    put16(sector, 0, id);
    put16(sector, 2, 3);
    put16(sector, 10, crc_length);
}

/// A File Identifier Descriptor, padded to a four-byte boundary.
fn fid(characteristics: u8, identifier: &[u8], lbn: u32) -> Vec<u8> {
    let mut out = vec![0u8; 38 + identifier.len()];
    put16(&mut out, 0, 257);
    put16(&mut out, 2, 3);
    put16(&mut out, 16, 1);
    out[18] = characteristics;
    out[19] = identifier.len() as u8;
    put32(&mut out, 20, SECTOR as u32);
    put32(&mut out, 24, lbn);
    put16(&mut out, 28, 0);
    put16(&mut out, 36, 0);
    out[38..].copy_from_slice(identifier);
    out.resize((out.len() + 3) & !3, 0);
    out
}

fn parent_fid() -> Vec<u8> {
    fid(0x0a, &[], 2)
}

fn name_fid(name: &str, characteristics: u8, lbn: u32) -> Vec<u8> {
    let mut identifier = vec![8u8];
    identifier.extend_from_slice(name.as_bytes());
    fid(characteristics, &identifier, lbn)
}

fn fid_stream(entries: &[Vec<u8>]) -> Vec<u8> {
    entries.concat()
}

/// A File Entry (tag 261) with `short_ad` allocation descriptors.
fn file_entry(file_type: u8, size: u64, extents: &[(u32, u32)]) -> Vec<u8> {
    let mut out = vec![0u8; SECTOR];
    tag(&mut out, 261, 168);
    put16(&mut out, 20, 4); // strategy type
    put16(&mut out, 24, 1); // number of entries
    out[27] = file_type;
    put16(&mut out, 34, 0); // flags: short_ad
    put64(&mut out, 56, size);
    put32(&mut out, 168, 0); // length of extended attributes
    put32(&mut out, 172, (extents.len() * 8) as u32);
    for (index, (length, lbn)) in extents.iter().enumerate() {
        put32(&mut out, 176 + index * 8, *length);
        put32(&mut out, 180 + index * 8, *lbn);
    }
    out
}

struct ImageBuilder {
    bytes: Vec<u8>,
}

impl ImageBuilder {
    fn new() -> Self {
        Self {
            bytes: vec![0u8; IMAGE_SECTORS * SECTOR],
        }
    }

    fn sector(&mut self, number: usize) -> &mut [u8] {
        &mut self.bytes[number * SECTOR..(number + 1) * SECTOR]
    }

    fn write(&mut self, number: usize, data: &[u8]) {
        self.sector(number)[..data.len()].copy_from_slice(data);
    }

    fn tag_at(&mut self, number: usize, id: u16, crc_length: u16) {
        tag(self.sector(number), id, crc_length);
    }

    fn finish(self, path: &Path) {
        fs::write(path, &self.bytes).unwrap();
    }
}

/// Build `SECTOR`-aligned descriptors. Sector numbers below are physical;
/// allocation descriptors store partition-relative LBNs (sector - PARTITION).
fn build_image() -> ImageBuilder {
    let mut b = ImageBuilder::new();

    // Volume recognition sequence.
    for (sector, marker) in [(16usize, b"BEA01"), (17, b"NSR02"), (18, b"TEA01")] {
        b.sector(sector)[1..6].copy_from_slice(marker);
        b.sector(sector)[6] = 1;
    }

    // Anchor volume descriptor pointer at 256.
    b.tag_at(256, 2, 496);
    put32(b.sector(256), 16, 6 * SECTOR as u32);
    put32(b.sector(256), 20, 32);

    // Volume descriptor sequence: PVD, IUVD, PD, LVD, unallocated, terminating.
    b.tag_at(32, 1, 496);
    {
        let s = b.sector(32);
        s[24] = 8; // CS0
        s[25..32].copy_from_slice(b"TESTVOL");
        s[55] = 8; // dstring byte count
    }
    b.tag_at(33, 4, 496);
    b.tag_at(34, 5, 496);
    put32(b.sector(34), 188, PARTITION);
    put32(b.sector(34), 192, 32);
    b.tag_at(35, 6, 430);
    {
        let s = b.sector(35);
        put32(s, 212, SECTOR as u32);
        put32(s, 248, 4096); // logical volume contents use (FSD extent)
        put32(s, 252, 0); // FSD at partition LBN 0
        put16(s, 256, 0); // partition reference 0
        put32(s, 264, 6); // map table length
        put32(s, 268, 1); // one partition map
        s[440..446].copy_from_slice(&[1, 6, 0, 0, 0, 0]);
    }
    b.tag_at(36, 7, 8);
    b.tag_at(37, 8, 496);

    // File set descriptor at partition LBN 0 -> sector 288.
    b.tag_at(288, 256, 496);
    put32(b.sector(288), 400, SECTOR as u32); // root directory ICB extent length
    put32(b.sector(288), 404, 2); // root FE at LBN 2
    put16(b.sector(288), 408, 0);

    // Directory FID streams.
    let root_fids = fid_stream(&[
        parent_fid(),
        name_fid("BDMV", 0x02, 3),
        name_fid("README.TXT", 0x00, 12),
    ]);
    let bdmv_fids = fid_stream(&[
        parent_fid(),
        name_fid("CLIPINF", 0x02, 16),
        name_fid("PLAYLIST", 0x02, 18),
        name_fid("STREAM", 0x02, 5),
        name_fid("index.bdmv", 0x00, 7),
    ]);
    let stream_fids = fid_stream(&[
        parent_fid(),
        name_fid("00001.M2TS", 0x00, 9),
        name_fid("SSIF", 0x02, 20),
    ]);
    let ssif_fids = fid_stream(&[parent_fid(), name_fid("00001.SSIF", 0x00, 14)]);
    let empty_fids = fid_stream(&[parent_fid()]);

    // FID streams must live in sectors before the file entries that reference
    // them; the exact order does not matter.
    b.write(289, &root_fids);
    b.write(292, &bdmv_fids);
    b.write(294, &stream_fids);
    b.write(309, &ssif_fids);
    b.write(305, &empty_fids);
    b.write(307, &empty_fids);

    // File entries (directories use one short_ad, the stream file uses two).
    b.write(
        290,
        &file_entry(4, root_fids.len() as u64, &[(root_fids.len() as u32, 1)]),
    );
    b.write(
        291,
        &file_entry(4, bdmv_fids.len() as u64, &[(bdmv_fids.len() as u32, 4)]),
    );
    b.write(
        293,
        &file_entry(
            4,
            stream_fids.len() as u64,
            &[(stream_fids.len() as u32, 6)],
        ),
    );
    b.write(
        304,
        &file_entry(4, empty_fids.len() as u64, &[(empty_fids.len() as u32, 17)]),
    );
    b.write(
        306,
        &file_entry(4, empty_fids.len() as u64, &[(empty_fids.len() as u32, 19)]),
    );
    b.write(
        308,
        &file_entry(4, ssif_fids.len() as u64, &[(ssif_fids.len() as u32, 21)]),
    );
    b.write(295, &file_entry(5, 8, &[(8, 8)]));
    b.write(297, &file_entry(5, 4000, &[(2048, 10), (1952, 11)]));
    b.write(300, &file_entry(5, 5, &[(5, 13)]));
    b.write(302, &file_entry(5, 3, &[(3, 15)]));

    // File contents.
    b.write(296, b"INDX0300");
    let mut stream = vec![0u8; 4000];
    for (index, byte) in stream.iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    b.sector(298).copy_from_slice(&stream[..SECTOR]);
    b.sector(299)[..1952].copy_from_slice(&stream[SECTOR..]);
    b.write(301, b"hello");
    b.write(303, b"ssf");

    b
}

#[test]
fn parses_a_synthetic_udf_image() {
    let path = temp_image("tree");
    build_image().finish(&path);

    let image = UdfImage::open(&path).unwrap();
    assert_eq!(image.label, "TESTVOL");
    assert!(image.dirs.contains("BDMV"));
    assert!(image.dirs.contains("BDMV/STREAM"));
    assert!(image.dirs.contains("BDMV/CLIPINF"));
    assert!(image.dirs.contains("BDMV/PLAYLIST"));
    assert_eq!(image.files.len(), 4);
    assert_eq!(image.files["BDMV/STREAM/00001.M2TS"].size, 4000);
    assert_eq!(image.files["BDMV/STREAM/00001.M2TS"].extents.len(), 2);

    let volume = Volume::open(&path).unwrap();
    assert!(volume.is_image());
    assert_eq!(volume.image_label(), Some("TESTVOL"));
    assert_eq!(
        volume.read(&path.join("BDMV/index.bdmv")).unwrap(),
        b"INDX0300"
    );
    assert_eq!(volume.read(&path.join("README.TXT")).unwrap(), b"hello");

    let mut reader = volume
        .open_reader(&path.join("BDMV/STREAM/00001.M2TS"))
        .unwrap();
    let mut data = Vec::new();
    reader.read_to_end(&mut data).unwrap();
    assert_eq!(data.len(), 4000);
    assert_eq!(data[0], 0);
    assert_eq!(data[2047], (2047 % 251) as u8);
    assert_eq!(data[2048], (2048 % 251) as u8);

    assert_eq!(volume.directory_size(&path), 4013); // .ssif excluded
    assert_eq!(
        volume.file_size(&path.join("BDMV/STREAM/SSIF/00001.SSIF")),
        Some(3)
    );
    assert_eq!(volume.child_dir(&path, "bdmv"), Some(path.join("BDMV")));
    assert_eq!(
        volume.files_with_ext(&path.join("BDMV/STREAM"), "m2ts"),
        vec![path.join("BDMV/STREAM/00001.M2TS")]
    );

    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn disc_opens_a_synthetic_iso() {
    let path = temp_image("disc");
    build_image().finish(&path);

    let disc = Disc::open(&path).unwrap();
    assert_eq!(disc.volume_label, "TESTVOL");
    assert_eq!(disc.size, 4013);
    assert!(disc.is_uhd);
    assert_eq!(disc.playlists.len(), 0);
    assert_eq!(disc.stream_files.len(), 1);
    assert_eq!(disc.stream_files[0].name, "00001.M2TS");
    assert_eq!(disc.stream_files[0].size, 4000);
    assert_eq!(disc.stream_files[0].interleaved_size, 3);
    assert!(disc.is_3d);

    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn rejects_a_non_udf_file() {
    let path = temp_image("bad");
    // Long enough for the volume recognition sequence to be readable, but
    // with no BEA01 marker anywhere in it.
    fs::write(&path, vec![0u8; 20 * SECTOR]).unwrap();
    let err = UdfImage::open(&path).unwrap_err();
    assert!(err.to_string().contains("UDF volume recognition sequence"));
    let _ = fs::remove_dir_all(path.parent().unwrap());
}
