use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
};

use anyhow::{Context, Result, bail, ensure};
use sevenz_rust2::{Archive, Block, BlockDecoder, Password};

pub const MAX_PAGE_SIZE: u64 = 64 << 20;
/// The largest dictionary that libarchive accepts in a RAR archive.
const RAR_DICTIONARY_SIZE: u64 = 64 << 20;

/// What all reads may use together.
static READ_MEMORY: Memory = Memory::new(512 << 20);

#[derive(Debug, thiserror::Error)]
#[error("needs too much memory to unpack")]
pub struct TooLarge;

struct Memory {
    limit: u64,
    used: Mutex<u64>,
    freed: Condvar,
}

impl Memory {
    const fn new(limit: u64) -> Self {
        Self {
            limit,
            used: Mutex::new(0),
            freed: Condvar::new(),
        }
    }

    /// Waits until `size` is free. A read must reserve everything at once, as
    /// reads that each wait for more would wait forever.
    fn reserve(&self, size: u64) -> Result<Reserved<'_>> {
        ensure!(size <= self.limit, TooLarge);
        let used = self.used.lock().unwrap();
        let mut used = self
            .freed
            .wait_while(used, |used| *used + size > self.limit)
            .unwrap();
        *used += size;
        Ok(Reserved { memory: self, size })
    }
}

struct Reserved<'a> {
    memory: &'a Memory,
    size: u64,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        *self.memory.used.lock().unwrap() -= self.size;
        self.memory.freed.notify_all();
    }
}

/// Collects a page whose size isn't known beforehand.
struct Page {
    data: Vec<u8>,
    max_size: u64,
    is_too_large: bool,
}

impl Write for Page {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if (self.data.len() + data.len()) as u64 > self.max_size {
            self.is_too_large = true;
            return Err(io::Error::other(TooLarge));
        }
        self.data.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn read_page(reader: impl Read, size: u64) -> io::Result<Vec<u8>> {
    let mut data = Vec::with_capacity(size as usize);
    // Archives can state a wrong size.
    reader.take(size + 1).read_to_end(&mut data)?;
    if data.len() as u64 != size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the page doesn't have the stated {size} bytes"),
        ));
    }
    Ok(data)
}

/// The memory that is needed to unpack a block of a 7z archive, besides the page.
fn block_memory(block: &Block) -> u64 {
    // A dictionary grows with what was unpacked, and doubles its size each time.
    let limit = block.get_unpack_size().saturating_mul(2);
    block
        .coders
        .iter()
        .map(|coder| coder_memory(coder.encoder_method_id(), coder.properties(), limit))
        .sum()
}

fn coder_memory(method: &[u8], properties: &[u8], limit: u64) -> u64 {
    match (method, properties) {
        // LZMA2 and LZMA
        ([0x21], [bits @ 0..40]) => (u64::from(2 | (bits & 1)) << (bits / 2 + 11)).min(limit),
        ([0x21], _) => limit.min(u32::MAX.into()),
        ([3, 1, 1], [_, a, b, c, d, ..]) => limit.min(u32::from_le_bytes([*a, *b, *c, *d]).into()),
        // PPMd uses all of it from the start.
        ([3, 4, 1], [_, a, b, c, d, ..]) => u32::from_le_bytes([*a, *b, *c, *d]).into(),
        _ => 0,
    }
}

/// Unified reader for the comic archive formats supported by the local source.
///
/// Backend-specific APIs are intentionally contained in this module so callers
/// only depend on listing entries and reading one entry into memory.
pub struct ArchiveReader {
    path: PathBuf,
    backend: ArchiveBackend,
}

enum ArchiveBackend {
    Zip(zip::ZipArchive<File>),
    SevenZip(Archive, File),
    Rar,
}

impl ArchiveReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);

        let backend = match extension.as_deref() {
            Some("cbz") => {
                let file = File::open(&path)
                    .with_context(|| format!("failed to open ZIP archive {}", path.display()))?;
                ArchiveBackend::Zip(
                    zip::ZipArchive::new(file).with_context(|| {
                        format!("failed to read ZIP archive {}", path.display())
                    })?,
                )
            }
            Some("cb7") => {
                let mut file = File::open(&path)
                    .with_context(|| format!("failed to open 7z archive {}", path.display()))?;
                let archive = Archive::read(&mut file, &Password::empty())
                    .with_context(|| format!("failed to read 7z archive {}", path.display()))?;
                ArchiveBackend::SevenZip(archive, file)
            }
            Some("cbr") => ArchiveBackend::Rar,
            _ => bail!("unsupported archive format: {}", path.display()),
        };

        Ok(Self { path, backend })
    }

    pub fn list_files(&mut self) -> Result<Vec<String>> {
        match &mut self.backend {
            ArchiveBackend::Zip(archive) => (0..archive.len())
                .filter_map(|index| {
                    let result = archive.by_index(index).with_context(|| {
                        format!(
                            "failed to read entry {index} from ZIP archive {}",
                            self.path.display()
                        )
                    });
                    match result {
                        Ok(file) if file.is_dir() => None,
                        Ok(file) => {
                            Some(file.name().map(|name| name.into_owned()).with_context(|| {
                                format!(
                                    "failed to decode entry {index} name in ZIP archive {}",
                                    self.path.display()
                                )
                            }))
                        }
                        Err(err) => Some(Err(err)),
                    }
                })
                .collect(),
            ArchiveBackend::SevenZip(archive, _) => Ok(archive
                .files
                .iter()
                .map(|file| file.name().to_owned())
                .collect()),
            ArchiveBackend::Rar => {
                // Some archives have to be unpacked to find all names.
                let _memory = READ_MEMORY.reserve(RAR_DICTIONARY_SIZE)?;
                let source = File::open(&self.path).with_context(|| {
                    format!("failed to reopen RAR archive {}", self.path.display())
                })?;
                compress_tools::list_archive_files(source).map_err(Into::into)
            }
        }
    }

    pub fn read_file(&mut self, filename: &str) -> Result<Vec<u8>> {
        self.read_file_up_to(filename, MAX_PAGE_SIZE)
    }

    fn read_file_up_to(&mut self, filename: &str, max_size: u64) -> Result<Vec<u8>> {
        match &mut self.backend {
            ArchiveBackend::Zip(archive) => read_from_zip(archive, filename, max_size),
            ArchiveBackend::SevenZip(archive, file) => {
                read_from_7z(archive, file, filename, max_size)
            }
            ArchiveBackend::Rar => read_from_rar(&self.path, filename, max_size),
        }
        .with_context(|| format!("failed to read {filename} from {}", self.path.display()))
    }
}

fn read_from_zip(
    archive: &mut zip::ZipArchive<File>,
    filename: &str,
    max_size: u64,
) -> Result<Vec<u8>> {
    let file = archive.by_name(filename)?;
    let size = file.size();
    ensure!(size <= max_size, TooLarge);
    let _memory = READ_MEMORY.reserve(size)?;

    Ok(read_page(file, size)?)
}

fn read_from_7z(
    archive: &Archive,
    file: &mut File,
    filename: &str,
    max_size: u64,
) -> Result<Vec<u8>> {
    let index = archive
        .files
        .iter()
        .rposition(|file| file.name == filename)
        .context("not found")?;
    let Some(block) = archive.stream_map.file_block_index[index] else {
        return Ok(Vec::new());
    };
    let page = &archive.files[index];
    ensure!(page.size <= max_size, TooLarge);
    let _memory = READ_MEMORY.reserve(page.size + block_memory(&archive.blocks[block]))?;

    let mut data = None;
    // More threads unpack far more than the page and keep all of it in memory.
    BlockDecoder::new(1, block, archive, &Password::empty(), file).for_each_entries(
        &mut |entry, reader| {
            if std::ptr::eq(entry, page) {
                data = Some(read_page(reader, page.size)?);
                return Ok(false);
            }
            // A page can refer to the ones before it.
            io::copy(reader, &mut io::sink())?;
            Ok(true)
        },
    )?;

    data.context("not found")
}

fn read_from_rar(path: &Path, filename: &str, max_size: u64) -> Result<Vec<u8>> {
    let _memory = READ_MEMORY.reserve(max_size + RAR_DICTIONARY_SIZE)?;
    let mut page = Page {
        // Growing could take twice the size.
        data: Vec::with_capacity(max_size as usize),
        max_size,
        is_too_large: false,
    };
    let result = compress_tools::uncompress_archive_file(File::open(path)?, &mut page, filename);
    ensure!(!page.is_too_large, TooLarge);
    result?;

    Ok(page.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cbz_fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz")
    }

    fn archive_fixture(filename: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test/data/archive")
            .join(filename)
    }

    fn page_fixture(filename: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test/data/manga/Space Adventures/Space_Adventures_004__c2c__diff_ver")
            .join(filename)
    }

    #[test]
    fn lists_and_reads_cbz_entries() {
        let mut archive = ArchiveReader::open(cbz_fixture()).unwrap();
        let files = archive.list_files().unwrap();

        assert_eq!(files.len(), 36);
        assert!(files.iter().any(|file| file == "SPA00401.JPG"));
        assert_eq!(
            archive.read_file("SPA00401.JPG").unwrap(),
            std::fs::read(page_fixture("SPA00401.JPG")).unwrap()
        );
    }

    #[test]
    fn lists_and_reads_cb7_entries() {
        let mut archive =
            ArchiveReader::open(archive_fixture("Space_Adventures_004__c2c__diff_ver.cb7"))
                .unwrap();
        let files = archive.list_files().unwrap();

        assert_eq!(files.len(), 36);
        assert!(files.iter().any(|file| file == "SPA00401.JPG"));
        assert_eq!(
            archive.read_file("SPA00401.JPG").unwrap(),
            std::fs::read(page_fixture("SPA00401.JPG")).unwrap()
        );
    }

    #[test]
    fn lists_and_reads_cbr_entries() {
        let mut archive =
            ArchiveReader::open(archive_fixture("Space_Adventures_004__c2c__diff_ver.cbr"))
                .unwrap();
        let files = archive.list_files().unwrap();

        assert_eq!(files.len(), 36);
        assert!(files.iter().any(|file| file == "SPA00401.JPG"));
        assert_eq!(
            archive.read_file("SPA00401.JPG").unwrap(),
            std::fs::read(page_fixture("SPA00401.JPG")).unwrap()
        );
    }

    #[test]
    fn pages_above_the_limit_are_refused() {
        for path in [
            cbz_fixture(),
            archive_fixture("Space_Adventures_004__c2c__diff_ver.cb7"),
            archive_fixture("Space_Adventures_004__c2c__diff_ver.cbr"),
        ] {
            let page = std::fs::read(page_fixture("SPA00401.JPG")).unwrap();
            let size = page.len() as u64;
            let mut archive = ArchiveReader::open(path).unwrap();
            let mut read = |limit| archive.read_file_up_to("SPA00401.JPG", limit);

            assert!(read(size - 1).unwrap_err().is::<TooLarge>());
            assert_eq!(read(size).unwrap(), page);
        }
    }

    #[test]
    fn pages_must_have_the_stated_size() {
        assert_eq!(read_page(&b"page"[..], 4).unwrap(), b"page");
        for size in [3, 5] {
            let error = read_page(&b"page"[..], size).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn reads_wait_until_there_is_enough_memory() {
        let memory = Memory::new(100);
        assert!(memory.reserve(101).err().unwrap().is::<TooLarge>());

        let whole = memory.reserve(100).unwrap();
        std::thread::scope(|scope| {
            let reads = [30, 100, 60, 10, 100].map(|size| {
                let memory = &memory;
                scope.spawn(move || {
                    let _reserved = memory.reserve(size).unwrap();
                    *memory.used.lock().unwrap()
                })
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(reads.iter().all(|read| !read.is_finished()));

            drop(whole);
            for read in reads {
                assert!(read.join().unwrap() <= 100);
            }
        });
        assert_eq!(*memory.used.lock().unwrap(), 0);
    }

    #[test]
    fn dictionaries_count_as_memory() {
        for (method, properties, size) in [
            (&[0x21][..], &[26][..], 32 << 20),
            (&[0x21], &[29], 96 << 20),
            (&[0x21], &[40], 200 << 20),
            (&[3, 1, 1], &[0x5d, 0, 0, 0, 2], 32 << 20),
            (&[3, 1, 1], &[0x5d, 0, 0, 0, 16], 200 << 20),
            (&[3, 4, 1], &[6, 0, 0, 0, 16], 256 << 20),
            (&[0], &[], 0),
        ] {
            assert_eq!(coder_memory(method, properties, 200 << 20), size);
        }
    }
}
