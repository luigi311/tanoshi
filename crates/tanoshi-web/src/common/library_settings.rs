use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    account,
    common::{Category, OptionButtons, SettingsSheet, SheetHeader},
    query,
    utils::{load_json, report, save_json},
};

const KEY: &str = "settings:library";

/// Categories belong to an account, so each keeps its own default. The other
/// settings are the browser's, like the reader's.
fn default_category_key() -> Option<String> {
    account::user_id().map(|user_id| format!("{KEY}:category:{user_id}"))
}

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
    #[serde(skip)]
    pub default_category: Option<Category>,
    pub sort: LibrarySort,
    pub filter: LibraryFilter,
}

impl LibrarySettings {
    pub fn load() -> Self {
        Self {
            default_category: default_category_key().and_then(|key| load_json(&key)),
            ..load_json(KEY).unwrap_or_default()
        }
    }

    pub fn save(&self) {
        save_json(KEY, self);
        if let Some(key) = default_category_key() {
            save_json(&key, &self.default_category);
        }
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

/// A category's option value: its id, since names can repeat (a custom
/// category can be named Default too). The built-in category has no id, and
/// the blank option is "".
fn option_value(id: Option<i64>) -> String {
    id.map_or_else(|| "default".to_string(), |id| id.to_string())
}

/// Which category `/` opens.
#[component]
fn DefaultCategorySelect(settings: Signal<LibrarySettings>) -> Element {
    let categories = use_resource(|| async {
        report(
            query::fetch_categories().await,
            "failed to fetch categories",
        )
        .unwrap_or_default()
        .into_iter()
        .map(|c| Category {
            id: c.id,
            name: c.name,
            count: c.count,
        })
        .collect::<Vec<_>>()
    });
    let selected = settings
        .read()
        .default_category
        .as_ref()
        .map(|c| option_value(c.id));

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
                                categories.iter().find(|cat| option_value(cat.id) == value).cloned()
                            });
                        debug!("change {category:?}");
                        settings.write().default_category = category;
                    },
                    option { value: "", selected: selected.is_none(), "" }
                    for cat in categories.read().iter().flatten() {
                        option {
                            key: "{option_value(cat.id)}",
                            value: "{option_value(cat.id)}",
                            selected: selected == Some(option_value(cat.id)),
                            "{cat.name}"
                        }
                    }
                }
            }
        }
    }
}
