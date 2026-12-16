use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::domain::{
    entities::image::Image,
    repositories::image_cache::{ImageCacheRepository, ImageCacheRepositoryError},
};

const MAX_AGE: Duration = Duration::from_hours(10 * 24);
const FILE_PREFIX: &str = "tanoshi-";
const FILE_SUFFIX: &str = ".cache";
const STAGING_PREFIX: &str = ".tanoshi-image-cache-";
const STAGING_SUFFIX: &str = ".tmp";
const STAGING_ID_LEN: usize = 16;

/// Keys come from requests, so they must not be used as paths. The name also
/// tells cleanup which files in the directory belong to the cache.
fn file_name(key: &str) -> String {
    let hash = Sha256::digest(key)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{FILE_PREFIX}{hash}{FILE_SUFFIX}")
}

fn staging_file(dir: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .rand_bytes(STAGING_ID_LEN)
        .suffix(STAGING_SUFFIX)
        .tempfile_in(dir)
}

fn is_cache_file(name: &str) -> bool {
    if let Some(id) = name
        .strip_prefix(STAGING_PREFIX)
        .and_then(|name| name.strip_suffix(STAGING_SUFFIX))
    {
        return id.len() == STAGING_ID_LEN && id.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    name.strip_prefix(FILE_PREFIX)
        .and_then(|name| name.strip_suffix(FILE_SUFFIX))
        .is_some_and(|hash| {
            hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

#[derive(Clone)]
pub struct ImageCacheRepositoryImpl {
    path: PathBuf,
}

impl ImageCacheRepositoryImpl {
    pub fn new<P: AsRef<Path>>(path: P) -> Self {
        Self {
            path: PathBuf::new().join(path),
        }
    }

    /// Delete expired images and abandoned writes, leaving unrelated files alone.
    pub async fn remove_expired(&self) -> Result<(), ImageCacheRepositoryError> {
        let mut read_dir = tokio::fs::read_dir(&self.path).await?;
        while let Some(entry) = read_dir.next_entry().await? {
            if !entry.file_name().to_str().is_some_and(is_cache_file) {
                continue;
            }
            let path = entry.path();
            let modified = match entry.metadata().await {
                Ok(meta) if meta.is_file() => meta.modified(),
                Ok(_) => continue,
                Err(e) => Err(e),
            };
            match modified {
                Ok(modified) if modified.elapsed().is_ok_and(|age| age >= MAX_AGE) => {
                    info!("removing {}", path.display());
                    if let Err(e) = tokio::fs::remove_file(&path).await {
                        error!("failed to remove {}: {e}", path.display());
                    }
                }
                Ok(_) => {}
                Err(e) => error!("failed to read metadata of {}: {e}", path.display()),
            }
        }

        Ok(())
    }
}

#[async_trait]
impl ImageCacheRepository for ImageCacheRepositoryImpl {
    async fn set(&self, key: &str, image: &Image) -> Result<(), ImageCacheRepositoryError> {
        let encoded = postcard::to_allocvec(image)?;
        let path = self.path.clone();
        let name = file_name(key);
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            let mut tmp = staging_file(&path)?;
            tmp.write_all(&encoded)?;
            // Close the writer and clear the Windows temporary attribute.
            // Unlike tempfile::persist, std::fs::rename can replace a file
            // that another reader still has open on Windows.
            let staged = tmp.into_temp_path().keep()?;
            std::fs::rename(&staged, staged.with_file_name(name)).inspect_err(|_| {
                let _ = std::fs::remove_file(&staged);
            })
        })
        .await
        .map_err(std::io::Error::other)??;

        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Image, ImageCacheRepositoryError> {
        let encoded = tokio::fs::read(self.path.join(file_name(key))).await?;

        Ok(postcard::from_bytes(&encoded)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use std::{
        fs::{self, File},
        time::SystemTime,
    };

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tanoshi-image-cache-test-{tag}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn image() -> Image {
        Image {
            content_type: "image/jpeg".to_string(),
            data: Bytes::from_static(b"not really a jpeg"),
        }
    }

    #[tokio::test]
    async fn test_roundtrip() {
        let dir = temp_cache_dir("roundtrip");
        let repo = ImageCacheRepositoryImpl::new(&dir);

        // A long address doesn't fit in a file name.
        for key in ["key".to_string(), "k".repeat(5000)] {
            repo.set(&key, &image()).await.unwrap();
            let cached = repo.get(&key).await.unwrap();

            assert_eq!(cached.content_type, image().content_type);
            assert_eq!(cached.data, image().data);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn replacing_an_open_image_keeps_the_old_reader_valid() {
        use std::io::Read;

        let dir = tempfile::tempdir().unwrap();
        let repo = ImageCacheRepositoryImpl::new(dir.path());
        let first = image();
        repo.set("key", &first).await.unwrap();
        let mut reader = File::open(dir.path().join(file_name("key"))).unwrap();

        let second = Image {
            data: Bytes::from_static(b"replacement"),
            ..image()
        };
        repo.set("key", &second).await.unwrap();
        assert_eq!(repo.get("key").await.unwrap().data, second.data);

        let mut original = Vec::new();
        reader.read_to_end(&mut original).unwrap();
        assert_eq!(original, postcard::to_allocvec(&first).unwrap());
    }

    #[tokio::test]
    async fn failed_replacement_removes_the_staged_file() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ImageCacheRepositoryImpl::new(dir.path());
        let destination = dir.path().join(file_name("key"));
        fs::create_dir(&destination).unwrap();

        assert!(repo.set("key", &image()).await.is_err());
        assert!(destination.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn concurrent_replacements_only_expose_complete_images() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ImageCacheRepositoryImpl::new(dir.path());
        let first = image();
        let second = Image {
            data: Bytes::from(vec![7; 256 * 1024]),
            ..image()
        };
        repo.set("key", &first).await.unwrap();
        let replace = async |value: &Image| {
            for _ in 0..10 {
                repo.set("key", value).await.unwrap();
            }
        };
        let read = async {
            for _ in 0..20 {
                let cached = repo.get("key").await.unwrap();
                assert!(cached.data == first.data || cached.data == second.data);
            }
        };
        tokio::join!(replace(&first), replace(&second), read);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A write that is still going or was cut short must not be shown.
    #[tokio::test]
    async fn partial_files_are_ignored() {
        let dir = temp_cache_dir("partial");
        let repo = ImageCacheRepositoryImpl::new(&dir);
        repo.set("key", &image()).await.unwrap();
        let path = dir.join(file_name("key"));
        let encoded = fs::read(&path).unwrap();

        for length in 0..encoded.len() {
            fs::write(&path, &encoded[..length]).unwrap();
            assert!(repo.get("key").await.is_err(), "{length}");
        }
        repo.set("key", &image()).await.unwrap();
        assert_eq!(repo.get("key").await.unwrap().data, image().data);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn keys_cannot_reach_other_files() {
        let dir = temp_cache_dir("paths");
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let other = dir.join("other");
        fs::write(&other, "other").unwrap();
        fs::write(cache.join("other"), "other").unwrap();
        let repo = ImageCacheRepositoryImpl::new(&cache);

        for key in [other.to_str().unwrap(), "../other", "other"] {
            assert!(repo.get(key).await.is_err());
            repo.set(key, &image()).await.unwrap();
            assert_eq!(repo.get(key).await.unwrap().data, image().data);
        }
        for path in [&other, &cache.join("other")] {
            assert_eq!(fs::read_to_string(path).unwrap(), "other");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cleanup_removes_only_abandoned_cache_writes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ImageCacheRepositoryImpl::new(dir.path());
        let mut fresh = staging_file(dir.path()).unwrap();
        fresh
            .write_all(&postcard::to_allocvec(&image()).unwrap())
            .unwrap();
        assert!(repo.get("key").await.is_err());

        // Simulate a process exit between keeping the staging file and renaming it.
        let abandoned = staging_file(dir.path())
            .unwrap()
            .into_temp_path()
            .keep()
            .unwrap();
        File::options()
            .write(true)
            .open(&abandoned)
            .unwrap()
            .set_modified(SystemTime::now() - MAX_AGE)
            .unwrap();
        repo.remove_expired().await.unwrap();

        assert!(!abandoned.exists());
        assert!(fresh.path().is_file());
    }

    #[tokio::test]
    async fn only_expired_cache_files_are_removed() {
        let dir = temp_cache_dir("expired");
        let repo = ImageCacheRepositoryImpl::new(&dir);
        repo.set("old", &image()).await.unwrap();
        repo.set("new", &image()).await.unwrap();

        let hash = "0123456789abcdef".repeat(4);
        let mut kept = vec![
            "tanoshi.db".to_string(),
            "tanoshi-notes.cache".to_string(),
            ".tmpABC123".to_string(),
            ".tanoshi-image-cache-notes.tmp".to_string(),
            ".tanoshi-image-cache-0123456789abcde_.tmp".to_string(),
            ".tanoshi-image-cache-0123456789abcdef.tmp.bak".to_string(),
            hash.clone(),
            format!("{hash}.cache"),
            format!("tanoshi-{hash}"),
            format!("tanoshi-{hash}.cache.bak"),
            format!("tanoshi-{}.cache", hash.to_uppercase()),
        ];
        for name in &kept {
            fs::write(dir.join(name), "other").unwrap();
        }
        let expired = SystemTime::now() - MAX_AGE;
        for name in kept.iter().chain([&file_name("old")]) {
            let file = File::options().write(true).open(dir.join(name)).unwrap();
            file.set_modified(expired).unwrap();
        }
        repo.remove_expired().await.unwrap();

        kept.push(file_name("new"));
        kept.sort();
        let mut files = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(files, kept);

        let _ = fs::remove_dir_all(&dir);
    }
}
