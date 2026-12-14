//! A small UDF reader for Blu-ray `.iso` images.
//!
//! The original BDInfo opens images with `DiscUtils.Udf`. This module does the
//! same job with `std` only: it walks the volume recognition sequence, the
//! volume descriptor sequence, the partition maps (including the UDF 2.50
//! **metadata partition** used by almost every Blu-ray image), the file set
//! descriptor and the tree of file entries, then flattens every file into a
//! list of physical byte extents inside the image.
//!
//! Nothing here decodes UDF timestamps, permissions or extended attributes —
//! a report only needs names, sizes and byte ranges. Descriptor offsets follow
//! ECMA-167 / UDF 2.60; both `File Entry` (tag 261) and `Extended File Entry`
//! (tag 266) are handled, as are `short_ad`, `long_ad` and chained allocation
//! extent descriptors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// UDF logical (and Blu-ray physical) sector size.
pub const SECTOR_SIZE: u64 = 2048;

const TAG_PRIMARY_VOLUME: u16 = 1;
const TAG_ANCHOR: u16 = 2;
const TAG_PARTITION: u16 = 5;
const TAG_LOGICAL_VOLUME: u16 = 6;
const TAG_TERMINATING: u16 = 8;
const TAG_FILE_SET: u16 = 256;
const TAG_FILE_IDENTIFIER: u16 = 257;
const TAG_ALLOCATION_EXTENT: u16 = 258;
const TAG_FILE_ENTRY: u16 = 261;
const TAG_EXTENDED_FILE_ENTRY: u16 = 266;

const FILE_TYPE_DIRECTORY: u8 = 4;
const FID_PARENT: u8 = 0x08;
const FID_DELETED: u8 = 0x04;
const FID_DIRECTORY: u8 = 0x02;
const AD_EXTENT_CHAIN: u32 = 3;

/// One contiguous run of bytes inside the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extent {
    /// Byte offset from the start of the `.iso`.
    pub offset: u64,
    /// Number of bytes in this run.
    pub length: u64,
}

/// A regular file: its reported length and the extents that hold it.
#[derive(Debug, Clone)]
pub struct ImageFile {
    pub size: u64,
    pub extents: Vec<Extent>,
}

impl ImageFile {
    /// Read the whole file into memory (structure files only).
    pub fn read_all(&self, image_path: &Path) -> io::Result<Vec<u8>> {
        let mut file = File::open(image_path)?;
        read_extents(&mut file, &self.extents, self.size)
    }
}

/// Read at most `size` bytes from a list of extents, in order.
pub fn read_extents(file: &mut File, extents: &[Extent], size: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::with_capacity(size.min(16 * 1024 * 1024) as usize);
    for extent in extents {
        let take = extent.length.min(size.saturating_sub(data.len() as u64));
        if take == 0 {
            break;
        }
        file.seek(SeekFrom::Start(extent.offset))?;
        let before = data.len();
        data.resize(before + take as usize, 0);
        file.read_exact(&mut data[before..])?;
    }
    Ok(data)
}

/// A parsed image, keyed by upper-cased virtual path (`BDMV/STREAM/00000.M2TS`).
#[derive(Debug, Clone)]
pub struct UdfImage {
    pub path: PathBuf,
    /// `VolumeLabel` from the primary volume descriptor.
    pub label: String,
    pub files: BTreeMap<String, ImageFile>,
    pub dirs: BTreeSet<String>,
}

/// Why an image could not be read.
#[derive(Debug)]
pub enum UdfError {
    Io(io::Error),
    /// The volume recognition sequence is missing: not a UDF image.
    NotUdf(String),
    /// A descriptor is truncated, has the wrong tag or points out of bounds.
    Malformed(String),
    /// A valid but unsupported UDF feature.
    Unsupported(String),
}

impl fmt::Display for UdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::NotUdf(text) | Self::Malformed(text) | Self::Unsupported(text) => {
                f.write_str(text)
            }
        }
    }
}

impl std::error::Error for UdfError {}

impl From<io::Error> for UdfError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

fn u16le(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn u32le(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn u64le(data: &[u8], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&data[at..at + 8]);
    u64::from_le_bytes(bytes)
}

fn read_sector(file: &mut File, lbn: u64) -> io::Result<Vec<u8>> {
    let mut sector = vec![0u8; SECTOR_SIZE as usize];
    file.seek(SeekFrom::Start(lbn.saturating_mul(SECTOR_SIZE)))?;
    file.read_exact(&mut sector)?;
    Ok(sector)
}

/// Decode a UDF `dstring`.
///
/// The first byte is the character set. Volume identifiers put the total byte
/// count (charset byte included) in the *last* byte; file identifiers are
/// usually zero-padded instead. Both forms are handled here.
fn dstring(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let payload = &bytes[1..];
    let declared = usize::from(bytes[bytes.len() - 1]);
    let usable = if (1..bytes.len()).contains(&declared) {
        declared - 1
    } else {
        payload.len()
    };
    let payload = &payload[..usable.min(payload.len())];
    let mut text = String::new();
    match bytes[0] {
        // CS0: one byte per character, Latin-1.
        8 => {
            let mut end = payload.len();
            while end > 0 && payload[end - 1] == 0 {
                end -= 1;
            }
            for &byte in &payload[..end] {
                text.push(char::from(byte));
            }
        }
        // CS2: big-endian UTF-16.
        16 => {
            let mut pairs = payload.len() / 2;
            while pairs > 0 && payload[pairs * 2 - 2] == 0 && payload[pairs * 2 - 1] == 0 {
                pairs -= 1;
            }
            for index in 0..pairs {
                let code = u32::from(u16::from_be_bytes([
                    payload[index * 2],
                    payload[index * 2 + 1],
                ]));
                text.push(char::from_u32(code).unwrap_or('\u{fffd}'));
            }
        }
        // Unknown charset: fall back to the raw bytes.
        _ => {
            for &byte in payload {
                if byte != 0 {
                    text.push(char::from(byte));
                }
            }
        }
    }
    text
}

/// The fixed part of a File Entry / Extended File Entry.
#[derive(Debug, Clone, Copy)]
struct FileEntryInfo {
    tag: u16,
    file_type: u8,
    flags: u16,
    size: u64,
    lea: usize,
    lad: usize,
    base: usize,
}

fn file_entry_info(sector: &[u8]) -> Result<FileEntryInfo, UdfError> {
    let tag = u16le(sector, 0);
    let (lea, lad, base) = match tag {
        // ECMA-167 File Entry: three timestamps, no stream-directory ICB.
        TAG_FILE_ENTRY => (
            u32le(sector, 168) as usize,
            u32le(sector, 172) as usize,
            176,
        ),
        // UDF 2.x Extended File Entry: four timestamps plus two long_ad ICBs.
        TAG_EXTENDED_FILE_ENTRY => (
            u32le(sector, 208) as usize,
            u32le(sector, 212) as usize,
            216,
        ),
        other => {
            return Err(UdfError::Malformed(format!(
                "expected a file entry, found descriptor tag {other}"
            )))
        }
    };
    if base + lea + lad > sector.len() {
        return Err(UdfError::Malformed(
            "file entry allocation descriptors run past the descriptor".into(),
        ));
    }
    Ok(FileEntryInfo {
        tag,
        file_type: sector[27],
        flags: u16le(sector, 34),
        size: u64le(sector, 56),
        lea,
        lad,
        base,
    })
}

/// How a partition reference number maps to bytes in the image.
#[derive(Debug, Clone)]
enum PartitionMap {
    /// Type 1: logical blocks start at a fixed sector.
    Physical { start: u32 },
    /// Type 2: logical blocks index the metadata file's byte stream.
    Metadata { extents: Vec<Extent> },
}

#[derive(Debug)]
struct Mapper {
    maps: Vec<PartitionMap>,
    physical: usize,
}

impl Mapper {
    fn offset(&self, part: usize, lbn: u32) -> Result<u64, UdfError> {
        let map = self.maps.get(part).ok_or_else(|| {
            UdfError::Malformed(format!(
                "partition reference {part} is not in the map table"
            ))
        })?;
        match map {
            PartitionMap::Physical { start } => {
                Ok((u64::from(*start) + u64::from(lbn)) * SECTOR_SIZE)
            }
            PartitionMap::Metadata { extents } => {
                let mut target = u64::from(lbn) * SECTOR_SIZE;
                for extent in extents {
                    if target < extent.length {
                        return Ok(extent.offset + target);
                    }
                    target -= extent.length;
                }
                Err(UdfError::Malformed(
                    "metadata partition block lies outside the metadata file".into(),
                ))
            }
        }
    }

    /// `short_ad` has no partition reference: for metadata-partition file
    /// entries, directory data stays in the metadata partition while regular
    /// file data lives in the physical partition.
    fn short_target(&self, fe_part: usize, file_type: u8) -> usize {
        if matches!(self.maps.get(fe_part), Some(PartitionMap::Metadata { .. })) {
            if file_type == FILE_TYPE_DIRECTORY {
                fe_part
            } else {
                self.physical
            }
        } else {
            fe_part
        }
    }
}

/// One allocation-descriptor kind, shared by file entries and AED chains.
#[derive(Debug, Clone, Copy)]
enum AdKind {
    Short,
    Long,
}

struct Reader<'a> {
    file: &'a mut File,
    mapper: &'a Mapper,
}

impl Reader<'_> {
    /// Turn an allocation-descriptor byte slice into physical extents.
    fn collect(
        &mut self,
        bytes: &[u8],
        kind: AdKind,
        short_target: usize,
        out: &mut Vec<Extent>,
        depth: usize,
    ) -> Result<(), UdfError> {
        if depth > 32 {
            return Err(UdfError::Malformed(
                "allocation extent descriptor chain is too deep".into(),
            ));
        }
        let stride = match kind {
            AdKind::Short => 8,
            AdKind::Long => 16,
        };
        let mut at = 0usize;
        while at + stride <= bytes.len() {
            let raw_length = u32le(bytes, at);
            let length = u64::from(raw_length & 0x3fff_ffff);
            let flags = raw_length >> 30;
            let position = u32le(bytes, at + 4);
            let part = match kind {
                AdKind::Short => short_target,
                AdKind::Long => u16le(bytes, at + 8) as usize,
            };
            if flags == AD_EXTENT_CHAIN {
                let sector =
                    read_sector(self.file, self.mapper.offset(part, position)? / SECTOR_SIZE)?;
                if u16le(&sector, 0) != TAG_ALLOCATION_EXTENT {
                    return Err(UdfError::Malformed(
                        "allocation extent chain points at a different descriptor".into(),
                    ));
                }
                let end = (16 + u16le(&sector, 10) as usize).min(sector.len());
                if end <= 20 {
                    return Err(UdfError::Malformed(
                        "allocation extent descriptor is empty".into(),
                    ));
                }
                self.collect(&sector[20..end], kind, short_target, out, depth + 1)?;
            } else if length > 0 {
                out.push(Extent {
                    offset: self.mapper.offset(part, position)?,
                    length,
                });
            }
            at += stride;
        }
        Ok(())
    }

    fn extents_of(
        &mut self,
        sector: &[u8],
        fe_part: usize,
    ) -> Result<(FileEntryInfo, Vec<Extent>), UdfError> {
        let info = file_entry_info(sector)?;
        let descriptors = &sector[info.base + info.lea..info.base + info.lea + info.lad];
        let kind = match info.flags & 7 {
            0 => AdKind::Short,
            1 => AdKind::Long,
            other => {
                return Err(UdfError::Unsupported(format!(
                    "allocation descriptor type {other} (file entry tag {})",
                    info.tag
                )))
            }
        };
        let target = self.mapper.short_target(fe_part, info.file_type);
        let mut extents = Vec::new();
        self.collect(descriptors, kind, target, &mut extents, 0)?;
        Ok((info, extents))
    }
}

/// One entry of a directory's file-identifier stream.
struct FileId {
    name: String,
    part: usize,
    lbn: u32,
    is_dir: bool,
}

fn parse_file_ids(data: &[u8]) -> Vec<FileId> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 38 <= data.len() {
        if u16le(data, at) != TAG_FILE_IDENTIFIER {
            break;
        }
        let characteristics = data[at + 18];
        let name_length = data[at + 19] as usize;
        let impl_length = u16le(data, at + 36) as usize;
        let name_at = at + 38 + impl_length;
        let end = name_at.saturating_add(name_length);
        if end > data.len() {
            break;
        }
        let name = dstring(&data[name_at..end]);
        let lbn = u32le(data, at + 24);
        let part = u16le(data, at + 28) as usize;
        if !name.is_empty()
            && characteristics & (FID_PARENT | FID_DELETED) == 0
            && u32le(data, at + 20) > 0
        {
            out.push(FileId {
                name: name.to_uppercase(),
                part,
                lbn,
                is_dir: characteristics & FID_DIRECTORY != 0,
            });
        }
        let advance = 38 + impl_length + name_length;
        if advance == 0 {
            break;
        }
        at = (at + advance + 3) & !3;
    }
    out
}

impl UdfImage {
    /// Parse the whole directory tree of a UDF image.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, UdfError> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)?;
        let sectors = file.metadata()?.len() / SECTOR_SIZE;

        // Volume recognition sequence: BEA01 / NSR02|NSR03 / TEA01.
        // Bridge images start with ISO 9660 descriptors, so the sequence may
        // begin a few sectors later than sector 16.
        let mut bea_sector = None;
        for sector in 16..64u64.min(sectors) {
            let bytes = read_sector(&mut file, sector)?;
            if &bytes[1..6] == b"BEA01" {
                bea_sector = Some(sector);
                break;
            }
        }
        let bea_sector = bea_sector.ok_or_else(|| {
            UdfError::NotUdf(format!(
                "{} has no UDF volume recognition sequence",
                path.display()
            ))
        })?;
        let nsr = read_sector(&mut file, bea_sector + 1)?;
        if &nsr[1..6] != b"NSR02" && &nsr[1..6] != b"NSR03" {
            return Err(UdfError::NotUdf(format!(
                "{} has no UDF NSR descriptor",
                path.display()
            )));
        }

        // Anchor volume descriptor pointer: 256, or one of the last sectors.
        let mut anchor = None;
        for candidate in [
            256u64,
            sectors.saturating_sub(1),
            sectors.saturating_sub(256),
        ] {
            if candidate == 0 || candidate >= sectors {
                continue;
            }
            let sector = read_sector(&mut file, candidate)?;
            if u16le(&sector, 0) == TAG_ANCHOR {
                anchor = Some(sector);
                break;
            }
        }
        let anchor = anchor.ok_or_else(|| {
            UdfError::Malformed("no anchor volume descriptor pointer was found".into())
        })?;
        let vds_length = u32le(&anchor, 16);
        let vds_start = u32le(&anchor, 20);

        let mut partition_start = 0u32;
        let mut logical = None;
        let mut label = String::new();
        let blocks = (u64::from(vds_length) / SECTOR_SIZE).min(64);
        for index in 0..blocks {
            let sector = read_sector(&mut file, u64::from(vds_start) + index)?;
            match u16le(&sector, 0) {
                TAG_TERMINATING => break,
                TAG_PARTITION => partition_start = u32le(&sector, 188),
                TAG_LOGICAL_VOLUME => logical = Some(sector),
                TAG_PRIMARY_VOLUME if label.is_empty() => {
                    label = dstring(&sector[24..56]);
                }
                _ => {}
            }
        }
        let logical = logical
            .ok_or_else(|| UdfError::Malformed("no logical volume descriptor was found".into()))?;
        let block_size = u32le(&logical, 212);
        if u64::from(block_size) != SECTOR_SIZE {
            return Err(UdfError::Unsupported(format!(
                "logical block size {block_size} is not 2048"
            )));
        }
        if label.is_empty() {
            label = dstring(&logical[84..212]);
        }

        // Partition map table.
        let map_length = u32le(&logical, 264) as usize;
        let map_end = 440usize.saturating_add(map_length).min(logical.len());
        let raw_maps = &logical[440..map_end];
        let mut maps = Vec::new();
        let mut physical = 0usize;
        let mut metadata_locations = Vec::new();
        let mut at = 0usize;
        while at + 2 <= raw_maps.len() {
            let map_type = raw_maps[at];
            let length = raw_maps[at + 1] as usize;
            if length < 2 || at + length > raw_maps.len() {
                break;
            }
            let raw = &raw_maps[at..at + length];
            match map_type {
                1 => {
                    physical = maps.len();
                    maps.push(PartitionMap::Physical {
                        start: partition_start,
                    });
                }
                2 if length >= 44 => {
                    metadata_locations.push((maps.len(), u32le(raw, 40)));
                    maps.push(PartitionMap::Metadata {
                        extents: Vec::new(),
                    });
                }
                _ => {
                    return Err(UdfError::Unsupported(format!(
                        "UDF partition map type {map_type}"
                    )))
                }
            }
            at += length;
        }
        if maps.is_empty() {
            return Err(UdfError::Malformed(
                "logical volume descriptor has no partition maps".into(),
            ));
        }

        // The metadata file's own file entry lives in the physical partition.
        // Its extents are described with `short_ad`/`long_ad` against partition 0,
        // so a temporary mapper with only the physical map is enough here.
        let bootstrap = Mapper {
            maps: vec![PartitionMap::Physical {
                start: partition_start,
            }],
            physical: 0,
        };
        for (index, lbn) in metadata_locations {
            let sector = read_sector(&mut file, u64::from(partition_start) + u64::from(lbn))?;
            let mut reader = Reader {
                file: &mut file,
                mapper: &bootstrap,
            };
            let (_, extents) = reader.extents_of(&sector, 0)?;
            if let Some(PartitionMap::Metadata { extents: slot }) = maps.get_mut(index) {
                *slot = extents;
            }
        }
        let mapper = Mapper { maps, physical };

        // File set descriptor, then the root directory's file entry.
        let fsd_part = u16le(&logical, 256) as usize;
        let fsd_lbn = u32le(&logical, 252);
        let fsd = read_sector(&mut file, mapper.offset(fsd_part, fsd_lbn)? / SECTOR_SIZE)?;
        if u16le(&fsd, 0) != TAG_FILE_SET {
            return Err(UdfError::Malformed(
                "logical volume does not point at a file set descriptor".into(),
            ));
        }
        // UDF 2.50+ places RootDirectoryIcb at 400; ECMA-167 images use 336.
        let (root_lbn, root_part) = [(400usize, 408usize), (336, 344)]
            .iter()
            .find_map(|&(length_at, part_at)| {
                let length = u32le(&fsd, length_at);
                let lbn = u32le(&fsd, length_at + 4);
                let part = u16le(&fsd, part_at) as usize;
                (length > 0 && part < mapper.maps.len()).then_some((lbn, part))
            })
            .ok_or_else(|| {
                UdfError::Malformed("file set descriptor has no root directory ICB".into())
            })?;

        let image = Self {
            path,
            label,
            files: BTreeMap::new(),
            dirs: BTreeSet::new(),
        };
        image.walk(&mut file, &mapper, root_part, root_lbn, "", 0)
    }

    fn walk(
        mut self,
        file: &mut File,
        mapper: &Mapper,
        part: usize,
        lbn: u32,
        prefix: &str,
        depth: usize,
    ) -> Result<Self, UdfError> {
        if depth > 24 {
            return Err(UdfError::Malformed(
                "UDF directory tree is deeper than 24 levels".into(),
            ));
        }
        self.dirs.insert(prefix.trim_end_matches('/').to_string());

        let sector = read_sector(file, mapper.offset(part, lbn)? / SECTOR_SIZE)?;
        let mut reader = Reader { file, mapper };
        let (info, extents) = reader.extents_of(&sector, part)?;
        if info.file_type != FILE_TYPE_DIRECTORY {
            return Err(UdfError::Malformed(
                "the file set descriptor points at a non-directory".into(),
            ));
        }
        let data = read_extents(reader.file, &extents, info.size)?;
        let entries = parse_file_ids(&data);

        for entry in entries {
            let key = format!("{prefix}{}", entry.name);
            if entry.is_dir {
                let child_prefix = format!("{key}/");
                self = self.walk(
                    file,
                    mapper,
                    entry.part,
                    entry.lbn,
                    &child_prefix,
                    depth + 1,
                )?;
            } else {
                let child_sector =
                    read_sector(file, mapper.offset(entry.part, entry.lbn)? / SECTOR_SIZE)?;
                let mut child_reader = Reader { file, mapper };
                let (child_info, child_extents) =
                    child_reader.extents_of(&child_sector, entry.part)?;
                self.files.insert(
                    key,
                    ImageFile {
                        size: child_info.size,
                        extents: child_extents,
                    },
                );
            }
        }
        Ok(self)
    }
}
