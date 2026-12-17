use async_trait::async_trait;

use tanoshi_vm::extension::ExtensionManager;

use crate::domain::{
    entities::image::Image,
    repositories::image::{ImageRepository, ImageRepositoryError},
};
use crate::infrastructure::{archive::TooLarge, local};

#[derive(Clone)]
pub struct ImageRepositoryImpl {
    extension: ExtensionManager,
}

impl ImageRepositoryImpl {
    pub fn new(extension: ExtensionManager) -> Self {
        Self { extension }
    }
}

#[async_trait]
impl ImageRepository for ImageRepositoryImpl {
    async fn fetch_image_from_source(
        &self,
        url: &str,
        source_id: i64,
    ) -> Result<Image, ImageRepositoryError> {
        if url.is_empty() {
            return Err(ImageRepositoryError::Other(
                "url cannot be empty".to_string(),
            ));
        }

        let content_type = if url.starts_with("http") {
            extract_image_type_from_url(url)
        } else {
            image_type_from_path(url)
        };

        let bytes = self
            .extension
            .get_image_bytes(source_id, url.to_string())
            .await
            .map_err(read_error)?;

        // url.get avoids panicking when byte 80 is not a char boundary
        debug!(
            "fetched image from extension source_id={source_id}, url='{}...', content_type={content_type}, size={} bytes",
            url.get(..80).unwrap_or(url),
            bytes.len()
        );
        Ok(Image {
            content_type,
            data: bytes,
        })
    }

    async fn fetch_downloaded_image(&self, path: &str) -> Result<Image, ImageRepositoryError> {
        let content_type = image_type_from_path(path);
        let path = path.to_string();
        let data = tokio::task::spawn_blocking(move || local::read_from_archive(&path))
            .await
            .map_err(|e| ImageRepositoryError::Other(format!("{e}")))?
            .map_err(read_error)?;

        Ok(Image {
            content_type,
            data: data.into(),
        })
    }
}

fn read_error(error: anyhow::Error) -> ImageRepositoryError {
    if error.is::<TooLarge>() {
        return ImageRepositoryError::TooLarge;
    }
    ImageRepositoryError::Other(format!("{error}"))
}

/// Files can have any name, so leave out types that a browser would open as a
/// page.
fn image_type_from_path(path: &str) -> String {
    mime_guess::from_path(path)
        .first()
        .filter(|mime| mime.type_() == mime_guess::mime::IMAGE)
        .unwrap_or(mime_guess::mime::APPLICATION_OCTET_STREAM)
        .to_string()
}

fn extract_image_type_from_url(url: &str) -> String {
    let extension = url.split('.').next_back();

    match extension {
        Some(ext) => match ext.to_lowercase().as_str() {
            "jpg" | "jpeg" => "image/jpeg".to_string(),
            "png" => "image/png".to_string(),
            "gif" => "image/gif".to_string(),
            "bmp" => "image/bmp".to_string(),
            "webp" => "image/webp".to_string(),
            _ => "application/octet-stream".to_string(),
        },
        None => "application/octet-stream".to_string(),
    }
}
