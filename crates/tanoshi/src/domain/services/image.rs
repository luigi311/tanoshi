use crate::domain::{
    entities::image::{Image, ImageLocation},
    repositories::{
        image::{ImageRepository, ImageRepositoryError},
        image_cache::ImageCacheRepository,
    },
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ImageError {
    #[error("invalid image link: {0}")]
    InvalidLink(anyhow::Error),
    #[error("repository error: {0}")]
    RepositoryError(#[from] ImageRepositoryError),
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

    /// Opens a link made by [`Self::link`] for the same source.
    pub async fn fetch_image(
        &self,
        secret: &str,
        link: &str,
        source_id: i64,
    ) -> Result<Image, ImageError> {
        let location =
            ImageLocation::from_link(secret, source_id, link).map_err(ImageError::InvalidLink)?;
        let url = match location {
            ImageLocation::Source(url) => url,
            ImageLocation::Downloaded(path) => {
                return Ok(self.repo.fetch_downloaded_image(&path).await?);
            }
        };
        // Local files can change, and reading them again is cheap.
        if !url.starts_with("http") {
            return Ok(self.repo.fetch_image_from_source(&url, source_id).await?);
        }

        // Sources may return different images for the same address.
        let cache_key = format!("{source_id}/{url}");
        if let Ok(image) = self.cache_repo.get(&cache_key).await {
            return Ok(image);
        }
        let image = self.repo.fetch_image_from_source(&url, source_id).await?;
        if let Err(e) = self.cache_repo.set(&cache_key, &image).await {
            error!("cannot cache an image of source {source_id}: {e}");
        }

        Ok(image)
    }

    /// A link to an image of a source. Whether the source can open it is only
    /// checked by [`Self::fetch_image`], so that one bad address doesn't fail a
    /// whole list. A missing image has an empty address and an empty link.
    pub fn link(&self, secret: &str, source_id: i64, url: &str) -> Result<String, ImageError> {
        if url.is_empty() {
            return Ok(String::new());
        }
        Ok(ImageLocation::Source(url.to_string()).to_link(secret, source_id)?)
    }

    /// A link to a page of a downloaded chapter.
    pub fn downloaded_link(
        &self,
        secret: &str,
        source_id: i64,
        path: &str,
    ) -> Result<String, ImageError> {
        Ok(ImageLocation::Downloaded(path.to_string()).to_link(secret, source_id)?)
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
        async fn fetch_image_from_source(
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

        async fn fetch_downloaded_image(&self, path: &str) -> Result<Image, ImageRepositoryError> {
            Ok(Image {
                content_type: "image/jpeg".to_string(),
                data: format!("downloaded {path}").into(),
            })
        }
    }

    fn service(dir: &Path) -> (Sources, ImageService<ImageCacheRepositoryImpl, Sources>) {
        std::fs::create_dir_all(dir).unwrap();
        let sources = Sources::default();
        let cache = ImageCacheRepositoryImpl::new(dir);
        (sources.clone(), ImageService::new(sources, cache))
    }

    const SECRET: &str = "0123456789abcdef";

    #[tokio::test]
    async fn images_are_cached_for_each_source() {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-images-{:016x}", rand::random::<u64>()));
        let (sources, service) = service(&dir);
        let url = format!("https://example.test/{}.jpg", "a".repeat(300));
        for _ in 0..2 {
            for source_id in [1, 2] {
                let link = service.link(SECRET, source_id, &url).unwrap();
                let image = service.fetch_image(SECRET, &link, source_id).await.unwrap();
                assert_eq!(image.data, format!("{source_id} {url}"));
            }
        }
        assert_eq!(sources.0.load(Ordering::Relaxed), 2);

        // A link is for one source, even if the image is cached.
        let link = service.link(SECRET, 1, &url).unwrap();
        let error = service.fetch_image(SECRET, &link, 2).await.err().unwrap();
        assert!(matches!(error, ImageError::InvalidLink(_)), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn files_are_not_cached() {
        let dir =
            std::env::temp_dir().join(format!("tanoshi-images-{:016x}", rand::random::<u64>()));
        let (sources, service) = service(&dir);
        let path = "/manga/1.jpg";
        let link = service.link(SECRET, 1, path).unwrap();
        for _ in 0..2 {
            let image = service.fetch_image(SECRET, &link, 1).await.unwrap();
            assert_eq!(image.data, format!("1 {path}"));
        }
        assert_eq!(sources.0.load(Ordering::Relaxed), 2);

        let link = service.downloaded_link(SECRET, 1, path).unwrap();
        let image = service.fetch_image(SECRET, &link, 1).await.unwrap();
        assert_eq!(image.data, format!("downloaded {path}"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
