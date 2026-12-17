use axum::{
    extract::{Extension, Path, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
};

use serde::Deserialize;

use crate::{
    domain::{
        repositories::image::ImageRepositoryError,
        services::image::{ImageError, ImageService},
    },
    infrastructure::{
        config::Config,
        domain::repositories::{image::ImageRepositoryImpl, image_cache::ImageCacheRepositoryImpl},
    },
};

#[derive(Debug, Deserialize)]
pub struct Params {
    source_id: i64,
}

/// Sent as a page, as Firefox shows no image if the response has an error status.
const TOO_LARGE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="800" height="1200" viewBox="0 0 800 1200">
<rect width="800" height="1200" fill="#333"/>
<g fill="#eee" font-family="sans-serif" font-size="40" text-anchor="middle">
<text x="400" y="560">This page is too large to unpack.</text>
<text x="400" y="640">To read it, replace the archive</text>
<text x="400" y="690">with a folder of its images.</text>
</g>
</svg>"##;

pub async fn fetch_image(
    Path(link): Path<String>,
    Query(params): Query<Params>,
    Extension(config): Extension<Config>,
    Extension(svc): Extension<ImageService<ImageCacheRepositoryImpl, ImageRepositoryImpl>>,
) -> Response {
    let image = svc
        .fetch_image(&config.secret, &link, params.source_id)
        .await;

    match image {
        Ok(image) => (
            [
                ("Content-Type", image.content_type.as_str()),
                ("Cache-Control", "max-age=864000"),
                // An SVG opened on its own must not run scripts with access to the app.
                ("Content-Security-Policy", "sandbox"),
            ],
            image.data,
        )
            .into_response(),
        Err(error) => {
            debug!(
                "cannot open an image of source {}: {error}",
                params.source_id
            );
            match error {
                ImageError::InvalidLink(_) => StatusCode::NOT_FOUND.into_response(),
                ImageError::RepositoryError(ImageRepositoryError::TooLarge) => (
                    [
                        ("Content-Type", "image/svg+xml"),
                        ("Cache-Control", "no-store"),
                    ],
                    TOO_LARGE,
                )
                    .into_response(),
                _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
    }
}
