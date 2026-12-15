use crate::domain::{
    entities::image::{Image, ImageUri},
    repositories::{
        image::{ImageRepository, ImageRepositoryError},
        image_cache::{ImageCacheRepository, ImageCacheRepositoryError},
    },
};
use std::convert::TryFrom;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ImageError {
    #[error("error request image")]
    RequestError,
    #[error("repository error: {0}")]
    RepositoryError(#[from] ImageRepositoryError),
    #[error("cache error: {0}")]
    CacheError(#[from] ImageCacheRepositoryError),
    #[error("other error: {0}")]
    Other(#[from] anyhow::Error),
}

#[derive(Clone)]
pub struct ImageService<C, R>
where
    C: ImageCacheRepository,
    R: ImageRepository,
{
    repo: R,
    cache_repo: C,
}

impl<C, R> ImageService<C, R>
where
    C: ImageCacheRepository,
    R: ImageRepository,
{
    pub fn new(repo: R, cache_repo: C) -> Self {
        Self { repo, cache_repo }
    }

    pub async fn fetch_image(
        &self,
        secret: &str,
        encrypted_url: &str,
        source_id: i64,
    ) -> Result<Image, ImageError> {
        // Sources may return different images for the same address.
        let cache_key = format!("{source_id}/{encrypted_url}");
        if let Ok(image) = self.cache_repo.get(&cache_key).await {
            return Ok(image);
        }

        let uri = ImageUri::from_encrypted(secret, encrypted_url)
            .map_err(|e| ImageError::Other(anyhow::anyhow!("{e}")))?;

        let image = match uri {
            ImageUri::Remote(url) => {
                let image = self.repo.fetch_image_from_url(&url, source_id).await?;
                if let Err(e) = self.cache_repo.set(&cache_key, &image).await {
                    error!("error cache image {encrypted_url}: {e}");
                }

                image
            }
            ImageUri::File(path) => self.repo.fetch_image_from_file(&path).await?,
            ImageUri::Archive(archive, filename) => {
                self.repo
                    .fetch_image_from_archive(&archive, &filename)
                    .await?
            }
        };

        Ok(image)
    }

    pub fn encrypt_image_url(&self, secret: &str, url: &str) -> Result<String, ImageError> {
        let image_uri = ImageUri::try_from(url)?;

        Ok(image_uri.into_encrypted(secret)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::repositories::image::ImageRepositoryError,
        infrastructure::domain::repositories::image_cache::ImageCacheRepositoryImpl,
    };
    use async_trait::async_trait;
    use std::{
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    #[derive(Clone, Default)]
    struct Sources(Arc<AtomicUsize>);

    #[async_trait]
    impl ImageRepository for Sources {
        async fn fetch_image_from_url(
            &self,
            url: &str,
            source_id: i64,
        ) -> Result<Image, ImageRepositoryError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Image {
                content_type: "image/jpeg".to_string(),
                data: format!("{source_id} {url}").into(),
            })
        }

        async fn fetch_image_from_file<P>(&self, _: P) -> Result<Image, ImageRepositoryError>
        where
            P: AsRef<Path> + Send,
        {
            unimplemented!()
        }

        async fn fetch_image_from_archive<P>(
            &self,
            _: P,
            _: &str,
        ) -> Result<Image, ImageRepositoryError>
        where
            P: AsRef<Path> + Send,
        {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn images_are_cached_for_each_source() {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-images-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let sources = Sources::default();
        let service = ImageService::new(sources.clone(), ImageCacheRepositoryImpl::new(&dir));
        let secret = "0123456789abcdef";
        let url = format!("https://example.test/{}.jpg", "a".repeat(300));
        let encrypted = service.encrypt_image_url(secret, &url).unwrap();
        for _ in 0..2 {
            for source_id in [1, 2] {
                let image = service.fetch_image(secret, &encrypted, source_id).await;
                assert_eq!(image.unwrap().data, format!("{source_id} {url}"));
            }
        }
        assert_eq!(sources.0.load(Ordering::Relaxed), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
