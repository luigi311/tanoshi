use async_trait::async_trait;

use thiserror::Error;

use crate::domain::entities::image::Image;

#[derive(Debug, Error)]
pub enum ImageRepositoryError {
    #[error("error request image: {0}")]
    RequestError(#[from] reqwest::Error),
    #[error("image is too large")]
    TooLarge,
    #[error("other error: {0}")]
    Other(String),
}

#[async_trait]
pub trait ImageRepository: Send + Sync {
    /// Gets an image from the source. Only a local source reads files, and
    /// only those in its folder.
    async fn fetch_image_from_source(
        &self,
        url: &str,
        source_id: i64,
    ) -> Result<Image, ImageRepositoryError>;

    /// Reads a page from the archive of a downloaded chapter.
    async fn fetch_downloaded_image(&self, path: &str) -> Result<Image, ImageRepositoryError>;
}
