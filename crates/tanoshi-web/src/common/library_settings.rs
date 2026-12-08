use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    common::{Category, OptionButtons, SettingsSheet, SheetHeader, snackbar},
    query,
    utils::local_storage,
};

const KEY: &str = "settings:library";

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
pub enum LibrarySortBy {
    Alphabetical,
    RecentlyRead,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
pub enum LibraryOrder {
    Asc,
    Desc,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct LibrarySort {
    pub by: LibrarySortBy,
    pub order: LibraryOrder,
}

impl Default for LibrarySort {
    fn default() -> Self {
        Self {
            by: LibrarySortBy::Alphabetical,
            order: LibraryOrder::Asc,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize, Default)]
pub enum LibraryFilter {
    #[default]
    None,
    Read,
    Unread,
}

#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct LibrarySettings {
    pub default_category: Option<Category>,
    pub sort: LibrarySort,
    pub filter: LibraryFilter,
}

impl LibrarySettings {
    pub fn load() -> Self {
        local_storage()
            .get_item(KEY)
            .ok()
            .flatten()
            .map(|settings| serde_json::from_str(&settings).unwrap_or_default())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = local_storage().set_item(KEY, &serde_json::to_string(self).unwrap_or_default());
    }
}

#[component]
pub fn LibrarySettingsSheet(
    settings: Signal<LibrarySettings>,
    show: Signal<bool>,
    #[props(default = true)] use_modal: bool,
) -> Element {
    use_effect(move || {
        let settings = settings.read();
        if !use_modal {
            settings.save();
        }
    });

    let (sort, filter) = {
        let s = settings.read();
        (s.sort, s.filter)
    };
    rsx! {
        SettingsSheet { show, use_modal,
            if use_modal {
                SheetHeader { title: "Library",
                    button {
                        onclick: move |_| {
                            settings.peek().save();
                            show.set(false);
                        },
                        "Save"
                    }
                }
            } else {
                DefaultCategorySelect { settings }
            }
            OptionButtons {
                label: "Sort",
                options: vec![("Alphabetical", LibrarySortBy::Alphabetical), ("Recently Read", LibrarySortBy::RecentlyRead)],
                selected: sort.by,
                onselect: move |by| settings.write().sort.by = by,
            }
            OptionButtons {
                label: "Order",
                options: vec![("Ascending", LibraryOrder::Asc), ("Descending", LibraryOrder::Desc)],
                selected: sort.order,
                onselect: move |order| settings.write().sort.order = order,
            }
            OptionButtons {
                label: "Filter",
                options: vec![("None", LibraryFilter::None), ("Read", LibraryFilter::Read), ("Unread", LibraryFilter::Unread)],
                selected: filter,
                onselect: move |filter| settings.write().filter = filter,
            }
        }
    }
}

/// Which category `/` opens.
#[component]
fn DefaultCategorySelect(settings: Signal<LibrarySettings>) -> Element {
    let categories = use_resource(|| async {
        match query::fetch_categories().await {
            Ok(res) => res
                .into_iter()
                .map(|c| Category {
                    id: c.id,
                    name: c.name,
                    count: c.count,
                })
                .collect(),
            Err(e) => {
                snackbar::show(format!("failed to fetch categories {e}"));
                Vec::new()
            }
        }
    });
    let selected = settings
        .read()
        .default_category
        .as_ref()
        .map(|c| c.name.clone());

    rsx! {
        div {
            label { style: "margin: 0.5rem", "Default Library" }
            div { class: "reader-settings-row",
                select {
                    onchange: move |e| {
                        let value = e.value();
                        let category = categories
                            .read()
                            .as_ref()
                            .and_then(|categories: &Vec<Category>| {
                                categories.iter().find(|cat| cat.name == value).cloned()
                            });
                        debug!("change {category:?}");
                        settings.write().default_category = category;
                    },
                    option { value: "", selected: selected.is_none(), "" }
                    for cat in categories.read().iter().flatten() {
                        option {
                            key: "{cat.name}",
                            value: "{cat.name}",
                            selected: selected.as_deref() == Some(cat.name.as_str()),
                            "{cat.name}"
                        }
                    }
                }
            }
        }
    }
}
