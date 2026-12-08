use dioxus::prelude::*;

use crate::common::{Spinner, icons, snackbar};
use crate::query;
use crate::route::Route;
use crate::utils::is_tauri;

#[derive(Clone, PartialEq)]
struct CategoryItem {
    id: Option<i64>,
    name: String,
    count: i64,
}

#[component]
pub fn LibraryList() -> Element {
    let categories = use_resource(|| async {
        match query::fetch_categories().await {
            Ok(res) if res.len() == 1 => {
                navigator().replace(Route::library(None));
                None
            }
            Ok(res) => Some(
                res.into_iter()
                    .map(|c| CategoryItem {
                        id: c.id,
                        name: c.name,
                        count: c.count,
                    })
                    .collect::<Vec<_>>(),
            ),
            Err(e) => {
                snackbar::show(format!("failed to fetch categories {e}"));
                None
            }
        }
    });

    rsx! {
        div { class: "main",
            div { class: if is_tauri() { "topbar tauri" } else { "topbar" },
                span { class: "title", "Library" }
            }
            div { class: "topbar-spacing" }
            match &*categories.read() {
                None => rsx! { Spinner { fullscreen: true } },
                Some(None) => rsx! {},
                Some(Some(categories)) => rsx! {
                    ul { class: "content list",
                        for cat in categories.iter() {
                            li { key: "{cat.id:?}", class: "list-item",
                                Link { class: "source-item", to: Route::library(cat.id),
                                    div { visibility: if cat.id.is_none() { "hidden" },
                                        icons::Outline { d: icons::VIEW_GRID }
                                    }
                                    span { "{cat.name} ({cat.count})" }
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}
