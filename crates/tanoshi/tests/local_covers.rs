//! Local titles without a cover are listed like the others.

use std::{collections::BTreeMap, fs, path::Path};

use async_graphql::Request;
use tanoshi::{
    domain::services::{image::ImageService, manga::MangaService},
    infrastructure::{
        auth::Claims,
        config::Config,
        database::establish_connection,
        domain::repositories::{
            image::ImageRepositoryImpl, image_cache::ImageCacheRepositoryImpl,
            manga::MangaRepositoryImpl,
        },
        local::Local,
    },
    presentation::graphql::schema::SchemaBuilder,
};
use tanoshi_vm::prelude::{ExtensionManager, Source};

#[tokio::test]
async fn titles_without_a_cover_are_listed() {
    let dir = std::env::temp_dir().join(format!("tanoshi-covers-{:016x}", rand::random::<u64>()));
    let manga = dir.join("manga");
    for folder in ["Empty", "Empty chapter/1", "Damaged chapter"] {
        fs::create_dir_all(manga.join(folder)).unwrap();
    }
    fs::write(manga.join("Damaged.cbz"), "not an archive").unwrap();
    fs::write(manga.join("Damaged chapter/1.cbz"), "not an archive").unwrap();
    let archive = Path::new("../../test/data/manga/Space_Adventures_004__c2c__diff_ver.cbz");
    fs::copy(archive, manga.join("Valid.cbz")).unwrap();

    let manager = ExtensionManager::new(&dir);
    let local = Local::new(1, "Local".to_string(), &manga);
    manager.insert(Source::from(Box::new(local))).await.unwrap();
    let pool = establish_connection(dir.join("test.db").to_str().unwrap(), true)
        .await
        .unwrap();
    let mut config = Config::default();
    config.secret = "0123456789abcdef".into();
    let images = ImageService::new(
        ImageRepositoryImpl::new(manager.clone()),
        ImageCacheRepositoryImpl::new(&dir),
    );
    let manga = MangaService::new(MangaRepositoryImpl::new(pool), manager);
    let schema = SchemaBuilder::new()
        .data(manga)
        .data(images.clone())
        .data(config.clone())
        .build();

    let query = "{ browseSource(sourceId: 1, page: 1) { title coverUrl } }";
    let response = schema
        .execute(Request::new(query).data(Claims {
            sub: 1,
            account_id: 1,
            username: "reader".into(),
            is_admin: false,
            exp: usize::MAX,
        }))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    let mut covers: BTreeMap<_, _> = data["browseSource"]
        .as_array()
        .unwrap()
        .iter()
        .map(|manga| {
            let [title, cover] = ["title", "coverUrl"].map(|key| manga[key].as_str().unwrap());
            (title, cover)
        })
        .collect();

    let cover = covers.remove("Valid").unwrap();
    let image = images.fetch_image(&config.secret, cover, 1).await.unwrap();
    assert!(image.data.starts_with(&[0xff, 0xd8]));
    let missing = ["Damaged", "Damaged chapter", "Empty", "Empty chapter"].map(|title| (title, ""));
    assert_eq!(covers, BTreeMap::from(missing));

    // Windows can't delete the database while it is open.
    let _ = fs::remove_dir_all(dir);
}
