use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::common::{OptionButtons, SettingsSheet, SheetHeader};
use crate::utils::{load_json, manga_key, save_json};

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

impl ChapterSettings {
    /// The manga's settings, or the global ones when it has none.
    pub fn load(manga_id: i64) -> Self {
        load_json(&manga_key(KEY, manga_id))
            .or_else(|| load_json(KEY))
            .unwrap_or_default()
    }

    pub fn save(&self, manga_id: i64) {
        save_json(&manga_key(KEY, manga_id), self);
    }
}

#[component]
pub fn ChapterSettingsSheet(
    settings: Signal<ChapterSettings>,
    show: Signal<bool>,
    #[props(default = true)] use_modal: bool,
    #[props(default)] manga_id: ReadSignal<i64>,
    #[props(default)] on_change: Option<EventHandler<ChapterSettings>>,
) -> Element {
    use_effect(move || {
        let settings = settings();
        if !use_modal {
            settings.save(0);
        }
    });

    let s = settings();
    let mut apply = move |next: ChapterSettings| {
        settings.set(next);
        if let Some(cb) = on_change {
            cb.call(next);
        }
    };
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
                onselect: move |by| {
                    let mut next = *settings.peek();
                    next.sort.by = by;
                    apply(next);
                },
            }
            OptionButtons {
                label: "Order",
                options: vec![("Ascending", Order::Asc), ("Descending", Order::Desc)],
                selected: s.sort.order,
                onselect: move |order| {
                    let mut next = *settings.peek();
                    next.sort.order = order;
                    apply(next);
                },
            }
            OptionButtons {
                label: "Filter",
                options: vec![("None", Filter::None), ("Read", Filter::Read), ("Unread", Filter::Unread)],
                selected: s.filter,
                onselect: move |filter| {
                    let mut next = *settings.peek();
                    next.filter = filter;
                    apply(next);
                },
            }
        }
    }
}
