use axum::{
    body::Body,
    extract::{Extension, Path, Query},
    http::{Response, StatusCode, header::CACHE_CONTROL},
    response::IntoResponse,
};

use serde::Deserialize;

use crate::{
    domain::services::image::ImageService,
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
    Path(encrypted_url): Path<String>,
    Query(params): Query<Params>,
    Extension(config): Extension<Config>,
    Extension(svc): Extension<ImageService<ImageCacheRepositoryImpl, ImageRepositoryImpl>>,
) -> Response<Body> {
    let image = match svc
        .fetch_image(&config.secret, &encrypted_url, params.source_id)
        .await
    {
        Ok(image) => image,
        Err(error) => return image_error_response(params.source_id, error),
    };

    Response::builder()
        .header("Content-Type", image.content_type)
        .header("Content-Length", image.data.len())
        .header("Cache-Control", "max-age=864000")
        .body(Body::from(image.data))
        .unwrap_or_else(|error| image_error_response(params.source_id, error))
}

fn image_error_response(source_id: i64, error: impl std::fmt::Display) -> Response<Body> {
    let message = format!("Image request failed for source_id={source_id}: {error}");
    error!("{message}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(CACHE_CONTROL, "no-store")],
        message,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use tanoshi_vm::extension::ExtensionManager;

    #[tokio::test]
    async fn failed_image_requests_return_source_url_and_error_without_caching() {
        let path =
            std::env::temp_dir().join(format!("tanoshi-image-error-test-{}", std::process::id()));
        let config = Config::default();
        let svc = ImageService::new(
            ImageRepositoryImpl::new(ExtensionManager::new(path.join("plugins"))),
            ImageCacheRepositoryImpl::new(path.join("cache")),
        );
        let url = "https://image.example/page.jpg";
        let encrypted_url = svc.encrypt_image_url(&config.secret, url).unwrap();
        let response = fetch_image(
            Path(encrypted_url),
            Query(Params { source_id: 8 }),
            Extension(config),
            Extension(svc),
        )
        .await;

        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), 8192).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(body.contains("source_id=8"), "{body}");
        assert!(body.contains(url), "{body}");
        assert!(body.contains("no such source"), "{body}");
    }
}
