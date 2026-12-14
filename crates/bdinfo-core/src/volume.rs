//! A tiny virtual filesystem over a BDMV directory or a UDF image.
//!
//! [`Disc`] addresses every structure file with a [`PathBuf`]. `Volume` keeps
//! those paths meaningful in both cases: for a directory they are real paths;
//! for an image the image file acts as the root and the remaining components
//! (`BDMV/STREAM/00000.M2TS`) index the UDF tree parsed by [`udf`]. All of the
//! `std::fs` calls in the disc scan go through here, so the two sources behave
//! identically from the report's point of view.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::udf::{Extent, UdfError, UdfImage};

/// Why a source could not be opened.
#[derive(Debug)]
pub enum VolumeError {
    Io(io::Error),
    Image(UdfError),
}

impl fmt::Display for VolumeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Image(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for VolumeError {}

impl From<io::Error> for VolumeError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<UdfError> for VolumeError {
    fn from(err: UdfError) -> Self {
        Self::Image(err)
    }
}

/// One entry in a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// The source of every file a disc scan reads.
#[derive(Debug, Clone, Default)]
pub enum Volume {
    /// A real directory tree.
    #[default]
    Fs,
    /// A UDF image whose path is the virtual root.
    Image { root: PathBuf, image: Arc<UdfImage> },
}

/// A bounded reader over an image file's extents.
struct ImageReader {
    file: File,
    extents: Vec<Extent>,
    index: usize,
    used: u64,
}

impl Read for ImageReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(extent) = self.extents.get(self.index) {
            if self.used >= extent.length {
                self.index += 1;
                self.used = 0;
                continue;
            }
            let take = (buf.len() as u64).min(extent.length - self.used) as usize;
            self.file.seek(SeekFrom::Start(extent.offset + self.used))?;
            let read = self.file.read(&mut buf[..take])?;
            self.used += read as u64;
            return Ok(read);
        }
        Ok(0)
    }
}

impl Volume {
    /// Pick the source for `path`: a file is parsed as a UDF image, anything
    /// else is a directory tree.
    pub fn open(path: &Path) -> Result<Self, VolumeError> {
        if path.is_file() {
            let image = UdfImage::open(path)?;
            return Ok(Self::Image {
                root: path.to_path_buf(),
                image: Arc::new(image),
            });
        }
        Ok(Self::Fs)
    }

    /// True when the source is an image rather than a directory.
    #[must_use]
    pub fn is_image(&self) -> bool {
        matches!(self, Self::Image { .. })
    }

    /// UDF volume label, when the source is an image.
    #[must_use]
    pub fn image_label(&self) -> Option<&str> {
        match self {
            Self::Fs => None,
            Self::Image { image, .. } => Some(&image.label),
        }
    }

    /// Upper-cased virtual path relative to the image root.
    fn key(&self, path: &Path) -> String {
        match self {
            Self::Fs => String::new(),
            Self::Image { root, .. } => {
                let relative = path.strip_prefix(root).unwrap_or(path);
                relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().to_uppercase())
                    .collect::<Vec<_>>()
                    .join("/")
            }
        }
    }

    /// Find `BDMV`: walk up first, then look at direct children.
    pub fn locate_bdmv(&self, path: &Path) -> Option<PathBuf> {
        match self {
            Self::Fs => {
                let mut current = Some(path);
                while let Some(dir) = current {
                    if dir.file_name().is_some_and(|name| name == "BDMV") {
                        return Some(dir.to_path_buf());
                    }
                    current = dir.parent();
                }
                self.list_dir(path)
                    .into_iter()
                    .find(|entry| entry.is_dir && entry.name == "BDMV")
                    .map(|entry| path.join(entry.name))
            }
            Self::Image { root, image } => {
                if image.dirs.contains("BDMV") {
                    Some(root.join("BDMV"))
                } else {
                    None
                }
            }
        }
    }

    /// Direct child directories / files of `dir`.
    pub fn list_dir(&self, dir: &Path) -> Vec<DirEntry> {
        match self {
            Self::Fs => {
                let Ok(entries) = fs::read_dir(dir) else {
                    return Vec::new();
                };
                let mut out: Vec<DirEntry> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let metadata = entry.metadata().ok()?;
                        Some(DirEntry {
                            name: entry.file_name().to_string_lossy().into_owned(),
                            is_dir: metadata.is_dir(),
                            size: if metadata.is_dir() { 0 } else { metadata.len() },
                        })
                    })
                    .collect();
                out.sort_by(|a, b| a.name.cmp(&b.name));
                out
            }
            Self::Image { image, .. } => {
                let prefix = self.key(dir);
                let mut out = Vec::new();
                for key in &image.dirs {
                    if key.is_empty() {
                        continue;
                    }
                    if let Some((parent, name)) = key.rsplit_once('/') {
                        if parent == prefix {
                            out.push(DirEntry {
                                name: name.to_string(),
                                is_dir: true,
                                size: 0,
                            });
                        }
                    } else if prefix.is_empty() {
                        out.push(DirEntry {
                            name: key.clone(),
                            is_dir: true,
                            size: 0,
                        });
                    }
                }
                for (key, file) in &image.files {
                    if let Some((parent, name)) = key.rsplit_once('/') {
                        if parent == prefix {
                            out.push(DirEntry {
                                name: name.to_string(),
                                is_dir: false,
                                size: file.size,
                            });
                        }
                    } else if prefix.is_empty() {
                        out.push(DirEntry {
                            name: key.clone(),
                            is_dir: false,
                            size: file.size,
                        });
                    }
                }
                out.sort_by(|a, b| a.name.cmp(&b.name));
                out.dedup_by(|a, b| a.name == b.name);
                out
            }
        }
    }

    /// `GetDirectory(name, parent, 0)`: a direct child directory.
    pub fn child_dir(&self, parent: &Path, name: &str) -> Option<PathBuf> {
        self.list_dir(parent)
            .into_iter()
            .find(|entry| entry.is_dir && entry.name.eq_ignore_ascii_case(name))
            .map(|entry| parent.join(entry.name))
    }

    /// True when `dir` holds at least one file.
    pub fn has_any_file(&self, dir: &Path) -> bool {
        self.list_dir(dir).iter().any(|entry| !entry.is_dir)
    }

    /// Files in `dir` whose extension matches `ext`, case insensitively.
    pub fn files_with_ext(&self, dir: &Path, ext: &str) -> Vec<PathBuf> {
        self.list_dir(dir)
            .into_iter()
            .filter(|entry| !entry.is_dir)
            .filter(|entry| {
                Path::new(&entry.name)
                    .extension()
                    .is_some_and(|value| value.eq_ignore_ascii_case(ext))
            })
            .map(|entry| dir.join(entry.name))
            .collect()
    }

    /// Recurse the tree, skipping `.ssif`, and sum the file sizes.
    pub fn directory_size(&self, dir: &Path) -> u64 {
        let mut total = 0;
        for entry in self.list_dir(dir) {
            let path = dir.join(&entry.name);
            if entry.is_dir {
                total += self.directory_size(&path);
            } else if !Path::new(&entry.name)
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("ssif"))
            {
                total += entry.size;
            }
        }
        total
    }

    /// Collect `bdmt_*.xml` files below `dir`.
    pub fn collect_xml(&self, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in self.list_dir(dir) {
            let path = dir.join(&entry.name);
            if entry.is_dir {
                self.collect_xml(&path, out);
            } else if entry.name.to_ascii_lowercase().starts_with("bdmt_")
                && Path::new(&entry.name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
            {
                out.push(path);
            }
        }
    }

    /// `GetVolumeLabel`: the drive/dir name, or the UDF volume identifier.
    pub fn volume_label(&self, root: &Path) -> String {
        match self {
            Self::Fs => root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Self::Image { image, .. } => {
                if image.label.is_empty() {
                    root.file_stem()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    image.label.clone()
                }
            }
        }
    }

    /// True when `path` is a regular file in this volume.
    pub fn is_file(&self, path: &Path) -> bool {
        match self {
            Self::Fs => path.is_file(),
            Self::Image { image, .. } => image.files.contains_key(&self.key(path)),
        }
    }

    /// Size of a regular file.
    pub fn file_size(&self, path: &Path) -> Option<u64> {
        match self {
            Self::Fs => fs::metadata(path).ok().map(|meta| meta.len()),
            Self::Image { image, .. } => image.files.get(&self.key(path)).map(|file| file.size),
        }
    }

    /// Read a structure file in full.
    pub fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self {
            Self::Fs => fs::read(path),
            Self::Image { image, .. } => image
                .files
                .get(&self.key(path))
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, path.display().to_string()))?
                .read_all(&image.path),
        }
    }

    /// Read a structure file as text.
    pub fn read_to_string(&self, path: &Path) -> io::Result<String> {
        String::from_utf8(self.read(path)?)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Open a (possibly very large) stream file for sequential reading.
    pub fn open_reader(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        match self {
            Self::Fs => Ok(Box::new(File::open(path)?)),
            Self::Image { image, .. } => {
                let file = image.files.get(&self.key(path)).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
                })?;
                Ok(Box::new(ImageReader {
                    file: File::open(&image.path)?,
                    extents: file.extents.clone(),
                    index: 0,
                    used: 0,
                }))
            }
        }
    }
}
