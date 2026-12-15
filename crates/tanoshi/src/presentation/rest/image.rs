use axum::{
    body::Body,
    extract::{Extension, Path, Query},
    http::{Response, StatusCode},
    response::IntoResponse,
};

use serde::Deserialize;

use crate::{
    domain::services::image::{ImageError, ImageService},
    infrastructure::{
        config::Config,
        domain::repositories::{image::ImageRepositoryImpl, image_cache::ImageCacheRepositoryImpl},
    },
};

#[derive(Debug, Deserialize)]
pub struct Params {
    source_id: i64,
}

pub async fn fetch_image(
    Path(link): Path<String>,
    Query(params): Query<Params>,
    Extension(config): Extension<Config>,
    Extension(svc): Extension<ImageService<ImageCacheRepositoryImpl, ImageRepositoryImpl>>,
) -> Result<impl IntoResponse, StatusCode> {
    let image = svc
        .fetch_image(&config.secret, &link, params.source_id)
        .await
        .map_err(|error| {
            debug!(
                "cannot open an image of source {}: {error}",
                params.source_id
            );
            match error {
                ImageError::InvalidLink(_) => StatusCode::NOT_FOUND,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            }
        })?;

    Response::builder()
        .header("Content-Type", image.content_type)
        .header("Content-Length", image.data.len())
        .header("Cache-Control", "max-age=864000")
        // An SVG opened on its own must not run scripts with access to the app.
        .header("Content-Security-Policy", "sandbox")
        .body(Body::from(image.data))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
