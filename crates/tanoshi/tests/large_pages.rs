//! Pages that are too large to unpack are replaced by an explanation.

use std::{
    fs::{self, File},
    io::{self, Read},
};

use axum::{
    Extension,
    body::to_bytes,
    extract::{Path, Query},
    http::{StatusCode, Uri},
    response::IntoResponse,
};
use tanoshi::{
    domain::services::image::ImageService,
    infrastructure::{
        config::Config,
        domain::repositories::{image::ImageRepositoryImpl, image_cache::ImageCacheRepositoryImpl},
        local::Local,
    },
    presentation::rest::image::fetch_image,
};
use tanoshi_vm::prelude::{ExtensionManager, Source};
use zip::{ZipWriter, write::SimpleFileOptions};

#[tokio::test]
async fn a_page_that_is_too_large_says_so() {
    let dir = std::env::temp_dir().join(format!("tanoshi-large-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&dir).unwrap();
    let chapter = dir.join("1.cbz");
    let mut archive = ZipWriter::new(File::create(&chapter).unwrap());
    for (name, size) in [("1.jpg", 64 << 20), ("2.jpg", (64 << 20) + 1)] {
        archive
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        io::copy(&mut io::repeat(0).take(size), &mut archive).unwrap();
    }
    archive.finish().unwrap();

    let manager = ExtensionManager::new(&dir);
    let local = Local::new(1, "Local".to_string(), &dir);
    manager.insert(Source::from(Box::new(local))).await.unwrap();
    let images = ImageService::new(
        ImageRepositoryImpl::new(manager),
        ImageCacheRepositoryImpl::new(&dir),
    );
    let mut config = Config::default();
    config.secret = "0123456789abcdef".into();

    for (page, status, content_type) in [
        ("1.jpg", StatusCode::OK, "image/jpeg"),
        ("2.jpg", StatusCode::OK, "image/svg+xml"),
        ("3.jpg", StatusCode::INTERNAL_SERVER_ERROR, ""),
    ] {
        let path = chapter.join(page).display().to_string();
        // A chapter is either from a local folder or downloaded.
        for link in [
            images.link(&config.secret, 1, &path).unwrap(),
            images.downloaded_link(&config.secret, 1, &path).unwrap(),
        ] {
            let response = fetch_image(
                Path(link),
                Query::try_from_uri(&Uri::from_static("/?source_id=1")).unwrap(),
                Extension(config.clone()),
                Extension(images.clone()),
            )
            .await
            .into_response();
            assert_eq!(response.status(), status);
            let found = response.headers().get("Content-Type");
            assert_eq!(
                found.map_or("", |found| found.to_str().unwrap()),
                content_type
            );
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            match page {
                "1.jpg" => assert_eq!(body.len(), 64 << 20),
                "2.jpg" => {
                    let svg = std::str::from_utf8(&body).unwrap();
                    roxmltree::Document::parse(svg).unwrap();
                    assert!(svg.contains("too large"));
                }
                _ => assert!(body.is_empty()),
            }
        }
    }

    fs::remove_dir_all(dir).unwrap();
}
