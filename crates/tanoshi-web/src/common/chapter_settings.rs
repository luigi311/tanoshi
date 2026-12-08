use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::common::{OptionButtons, SettingsSheet, SheetHeader};
use crate::utils::local_storage;

const KEY: &str = "settings:chapter";

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
pub enum Sort {
    Number,
    ReadAt,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
pub enum Order {
    Asc,
    Desc,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
pub struct ChapterSort {
    pub by: Sort,
    pub order: Order,
}

impl Default for ChapterSort {
    fn default() -> Self {
        Self {
            by: Sort::Number,
            order: Order::Desc,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize, Default)]
pub enum Filter {
    #[default]
    None,
    Read,
    Unread,
}

/// How a manga's chapter list is sorted and filtered, saved globally and
/// optionally per manga.
#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ChapterSettings {
    pub sort: ChapterSort,
    pub filter: Filter,
}

fn key(manga_id: i64) -> String {
    if manga_id > 0 {
        format!("{KEY}:{manga_id}")
    } else {
        KEY.to_string()
    }
}

impl ChapterSettings {
    fn read(key: &str) -> Option<Self> {
        local_storage()
            .get_item(key)
            .ok()
            .flatten()
            .map(|settings| serde_json::from_str(&settings).unwrap_or_default())
    }

    /// The manga's settings, or the global ones when it has none.
    pub fn load(manga_id: i64) -> Self {
        Self::read(&key(manga_id))
            .or_else(|| Self::read(KEY))
            .unwrap_or_default()
    }

    pub fn save(&self, manga_id: i64) {
        let _ = local_storage().set_item(
            &key(manga_id),
            &serde_json::to_string(self).unwrap_or_default(),
        );
    }
}

#[component]
pub fn ChapterSettingsSheet(
    settings: Signal<ChapterSettings>,
    show: Signal<bool>,
    #[props(default = true)] use_modal: bool,
    #[props(default)] manga_id: ReadSignal<i64>,
) -> Element {
    use_effect(move || {
        let settings = settings();
        if !use_modal {
            settings.save(0);
        }
    });

    let s = settings();
    rsx! {
        SettingsSheet { show, use_modal,
            if use_modal {
                SheetHeader { title: "Chapter",
                    button {
                        onclick: move |_| {
                            settings.peek().save(*manga_id.peek());
                            show.set(false);
                        },
                        "Save"
                    }
                }
            }
            OptionButtons {
                label: "Sort",
                options: vec![("Number", Sort::Number), ("Recently Read", Sort::ReadAt)],
                selected: s.sort.by,
                onselect: move |by| settings.write().sort.by = by,
            }
            OptionButtons {
                label: "Order",
                options: vec![("Ascending", Order::Asc), ("Descending", Order::Desc)],
                selected: s.sort.order,
                onselect: move |order| settings.write().sort.order = order,
            }
            OptionButtons {
                label: "Filter",
                options: vec![("None", Filter::None), ("Read", Filter::Read), ("Unread", Filter::Unread)],
                selected: s.filter,
                onselect: move |filter| settings.write().filter = filter,
            }
        }
    }
}
