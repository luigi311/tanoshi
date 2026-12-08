use dioxus::prelude::*;
use wasm_bindgen::UnwrapThrowExt;

use crate::{
    catalogue_list,
    common::icons,
    route::Route,
    utils::{is_tauri, local_storage},
};

#[component]
pub fn Bottombar() -> Element {
    let route = use_route::<Route>();
    let active = |is_active: bool| if is_active { "active" } else { "" };
    rsx! {
        div { class: "bottombar", class: if is_tauri() { "tauri" },
            Link {
                to: Route::Root {},
                class: active(matches!(route, Route::LibraryList {} | Route::DefaultLibrary {} | Route::Library { .. })),
                BarIcon { d: icons::LIBRARY }
                span { "Library" }
            }
            Link {
                to: Route::CatalogueList {},
                class: active(matches!(route, Route::CatalogueList {})),
                onclick: |_| local_storage().delete(catalogue_list::STORAGE_KEY).unwrap_throw(),
                BarIcon { d: icons::COLLECTION }
                span { "Catalogue" }
            }
            Link {
                to: Route::Updates {},
                class: active(matches!(route, Route::Updates {})),
                BarIcon { d: icons::BELL }
                span { "Updates" }
            }
            Link {
                to: Route::Histories {},
                class: active(matches!(route, Route::Histories {})),
                BarIcon { d: icons::CLOCK }
                span { "History" }
            }
            Link {
                to: Route::Settings {},
                class: active(route.is_settings()),
                BarIcon { d: icons::COG, d2: icons::COG_CENTER }
                span { "Settings" }
            }
        }
    }
}

#[component]
fn BarIcon(d: &'static str, #[props(default)] d2: Option<&'static str>) -> Element {
    rsx! {
        icons::Outline { d, d2, class: "", width: "1", path_class: "heroicon-ui" }
    }
}
