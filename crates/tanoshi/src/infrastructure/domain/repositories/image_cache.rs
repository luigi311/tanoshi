use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::{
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

/// Keys come from requests, so they must not be used as paths. The name also
/// tells cleanup which files in the directory belong to the cache.
fn file_name(key: &str) -> String {
    let hash = Sha256::digest(key)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{FILE_PREFIX}{hash}{FILE_SUFFIX}")
}

fn is_cache_file(name: &str) -> bool {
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

    /// Delete cached images that are too old. The directory may hold other
    /// files, which are left alone.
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
        tokio::fs::write(self.path.join(file_name(key)), encoded).await?;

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
    async fn only_expired_cache_files_are_removed() {
        let dir = temp_cache_dir("expired");
        let repo = ImageCacheRepositoryImpl::new(&dir);
        repo.set("old", &image()).await.unwrap();
        repo.set("new", &image()).await.unwrap();

        let hash = "0123456789abcdef".repeat(4);
        let mut kept = vec![
            "tanoshi.db".to_string(),
            "tanoshi-notes.cache".to_string(),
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
