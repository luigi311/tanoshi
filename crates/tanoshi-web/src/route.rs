use std::fmt::{self, Display};
use std::str::FromStr;

use base64::{Engine, engine::general_purpose};
use dioxus::prelude::*;

use crate::{
    app::{AppShell, Home},
    catalogue::{Catalogue, CatalogueLatest},
    catalogue_list::CatalogueList,
    histories::Histories,
    library::{CategoryLibrary, Library},
    library_list::LibraryList,
    login::Login,
    manga::{Manga, MangaBySourcePath},
    reader::Reader,
    settings::{
        SettingsAppearance, SettingsCategory, SettingsChapters, SettingsCreateUser,
        SettingsDownloadQueue, SettingsHome, SettingsLayout, SettingsLibrary, SettingsMigrate,
        SettingsReader, SettingsSource, SettingsSources, SettingsUser, SettingsUsers,
    },
    tracker_login::TrackerLogin,
    tracker_redirect::TrackerRedirect,
    updates::Updates,
};

#[derive(Routable, Clone, PartialEq, Debug)]
#[rustfmt::skip]
pub enum Route {
    #[layout(AppShell)]
        #[route("/", Home)]
        Root {},
        #[route("/login")]
        Login {},
        #[route("/libraries")]
        LibraryList {},
        #[route("/library", Library)]
        DefaultLibrary {},
        #[route("/library/:category_id", CategoryLibrary)]
        Library { category_id: i64 },
        #[route("/updates")]
        Updates {},
        #[route("/histories")]
        Histories {},
        #[route("/catalogue")]
        CatalogueList {},
        #[route("/catalogue/:source_id?:query&:keyword")]
        Catalogue { source_id: i64, query: Option<String>, keyword: Option<String> },
        #[route("/catalogue/:source_id/latest", CatalogueLatest)]
        CatalogueLatest { source_id: i64 },
        #[route("/manga/:manga_id")]
        Manga { manga_id: i64 },
        #[route("/manga/:source_id/:path", MangaBySourcePath)]
        MangaBySourcePath { source_id: i64, path: SourcePath },
        // The page is 1-based and lives in the hash so the reader can update
        // it without a navigation.
        #[route("/chapter/:chapter_id#:page", Reader)]
        Chapter { chapter_id: i64, page: i64 },
        #[layout(SettingsLayout)]
            #[route("/settings", SettingsHome)]
            Settings {},
            #[route("/settings/appearance")]
            SettingsAppearance {},
            #[route("/settings/chapters")]
            SettingsChapters {},
            #[route("/settings/library")]
            SettingsLibrary {},
            #[route("/settings/category")]
            SettingsCategory {},
            #[route("/settings/reader")]
            SettingsReader {},
            #[route("/settings/sources")]
            SettingsSources {},
            #[route("/settings/sources/:source_id")]
            SettingsSource { source_id: i64 },
            #[route("/settings/users")]
            SettingsUsers {},
            #[route("/settings/users/create")]
            SettingsCreateUser {},
            #[route("/settings/user")]
            SettingsUser {},
            #[route("/settings/downloads-queue")]
            SettingsDownloadQueue {},
            #[route("/settings/migrate")]
            SettingsMigrate {},
        #[end_layout]
        #[route("/tracker/:tracker/login")]
        TrackerLogin { tracker: String },
        #[route("/tracker/:tracker/redirect?:code&:state")]
        TrackerRedirect { tracker: String, code: String, state: Option<String> },
        #[route("/:..segments")]
        NotFound { segments: Vec<String> },
}

impl Route {
    /// Bottom navigation is shown on the top level pages only.
    pub fn has_bottombar(&self) -> bool {
        matches!(
            self,
            Route::LibraryList {}
                | Route::DefaultLibrary {}
                | Route::Library { .. }
                | Route::CatalogueList {}
                | Route::Updates {}
                | Route::Histories {}
                | Route::Settings {}
        )
    }

    pub fn is_settings(&self) -> bool {
        matches!(
            self,
            Route::Settings {}
                | Route::SettingsAppearance {}
                | Route::SettingsChapters {}
                | Route::SettingsLibrary {}
                | Route::SettingsCategory {}
                | Route::SettingsReader {}
                | Route::SettingsSources {}
                | Route::SettingsSource { .. }
                | Route::SettingsUsers {}
                | Route::SettingsCreateUser {}
                | Route::SettingsUser {}
                | Route::SettingsDownloadQueue {}
                | Route::SettingsMigrate {}
        )
    }

    pub fn library(category_id: Option<i64>) -> Self {
        match category_id {
            Some(category_id) => Route::Library { category_id },
            None => Route::DefaultLibrary {},
        }
    }

    pub fn catalogue(source_id: i64, query: Option<String>) -> Self {
        Route::Catalogue {
            source_id,
            query,
            keyword: None,
        }
    }

    pub fn chapter(chapter_id: i64, page: i64) -> Self {
        Route::Chapter {
            chapter_id,
            page: page.max(0) + 1,
        }
    }

    pub fn tracker_login(tracker: &str) -> Self {
        Route::TrackerLogin {
            tracker: tracker.to_string(),
        }
    }
}

/// A manga's path on its source, base64 encoded in the URL.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct SourcePath(pub String);

impl FromStr for SourcePath {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let decoded = general_purpose::URL_SAFE_NO_PAD
            .decode(s)
            .map_err(|e| e.to_string())?;
        String::from_utf8(decoded)
            .map(SourcePath)
            .map_err(|e| e.to_string())
    }
}

impl Display for SourcePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&general_purpose::URL_SAFE_NO_PAD.encode(&self.0))
    }
}

/// Unknown URLs.
#[component]
fn NotFound(segments: Vec<String>) -> Element {
    let _ = segments;
    rsx! { div { "not found" } }
}
