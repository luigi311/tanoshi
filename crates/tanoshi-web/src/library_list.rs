use dioxus::prelude::*;

use crate::common::{Spinner, icons};
use crate::query;
use crate::route::Route;
use crate::utils::{is_tauri, report};

#[derive(Clone, PartialEq)]
struct CategoryItem {
    id: Option<i64>,
    name: String,
    count: i64,
}

#[component]
pub fn LibraryList() -> Element {
    let categories = use_resource(|| async {
        let res = report(
            query::fetch_categories().await,
            "failed to fetch categories",
        )?;
        if res.len() == 1 {
            navigator().replace(Route::library(None));
            return None;
        }
        Some(
            res.into_iter()
                .map(|c| CategoryItem {
                    id: c.id,
                    name: c.name,
                    count: c.count,
                })
                .collect::<Vec<_>>(),
        )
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
