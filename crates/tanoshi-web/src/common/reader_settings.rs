use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::common::{OptionButtons, SettingsSheet, SheetHeader};
use crate::utils::{document, load_json, local_storage, manga_key, save_json};

const KEY: &str = "settings:reader";

#[derive(PartialEq, Copy, Clone, Serialize, Deserialize, Default)]
pub enum ReaderMode {
    Continous,
    #[default]
    Paged,
}

#[derive(PartialEq, Copy, Clone, Serialize, Deserialize, Default)]
pub enum DisplayMode {
    #[default]
    Single,
    Double,
    Auto,
}

impl DisplayMode {
    fn is_landscape() -> bool {
        document()
            .document_element()
            .is_some_and(|el| el.client_width() > el.client_height())
    }

    /// Resolves `Auto` to single or double for the current window shape.
    pub fn get(&self) -> Self {
        match self {
            DisplayMode::Single => DisplayMode::Single,
            DisplayMode::Double => DisplayMode::Double,
            DisplayMode::Auto => {
                if Self::is_landscape() {
                    DisplayMode::Double
                } else {
                    DisplayMode::Single
                }
            }
        }
    }
}

#[derive(PartialEq, Copy, Clone, Serialize, Deserialize, Default)]
pub enum Direction {
    #[default]
    LeftToRight,
    RightToLeft,
}

#[derive(PartialEq, Copy, Clone, Serialize, Deserialize, Default)]
pub enum Background {
    #[default]
    White,
    Black,
}

#[derive(PartialEq, Copy, Clone, Serialize, Deserialize, Default)]
pub enum Fit {
    Height,
    Width,
    #[default]
    All,
}

/// Reader settings, saved globally and optionally overridden per manga.
#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderSettings {
    pub reader_mode: ReaderMode,
    pub padding: bool,
    pub display_mode: DisplayMode,
    pub direction: Direction,
    pub background: Background,
    pub fit: Fit,
}

impl ReaderSettings {
    /// The manga's settings, or the global ones when it has none.
    pub fn load(manga_id: i64) -> Self {
        load_json(&manga_key(KEY, manga_id))
            .or_else(|| load_json(KEY))
            .unwrap_or_default()
    }

    pub fn save(&self, manga_id: i64) {
        save_json(&manga_key(KEY, manga_id), self);
    }

    /// Drops the manga's override and makes these settings the global default.
    fn save_as_default(&self, manga_id: i64) {
        if manga_id > 0 {
            let _ = local_storage().delete(&manga_key(KEY, manga_id));
        }
        self.save(0);
    }
}

/// Reader settings, as the reader's bottom sheet (saved with Save or Default)
/// or as the settings page (saved on every change).
#[component]
pub fn ReaderSettingsSheet(
    settings: Signal<ReaderSettings>,
    show: Signal<bool>,
    #[props(default = true)] use_modal: bool,
    /// The manga whose settings the Save button stores, 0 for the global ones.
    #[props(default)]
    manga_id: ReadSignal<i64>,
    #[props(default)]
    on_change: Option<EventHandler<ReaderSettings>>,
) -> Element {
    use_effect(move || {
        let settings = settings();
        if !use_modal {
            settings.save(0);
        }
    });

    let s = settings();
    let continuous = s.reader_mode == ReaderMode::Continous;
    let mut apply = move |next: ReaderSettings| {
        settings.set(next);
        if let Some(cb) = on_change {
            cb.call(next);
        }
    };
    rsx! {
        SettingsSheet { show, use_modal,
            if use_modal {
                SheetHeader { title: "Settings",
                    div {
                        button {
                            onclick: move |_| {
                                settings.peek().save_as_default(*manga_id.peek());
                                show.set(false);
                            },
                            "Default"
                        }
                        button {
                            onclick: move |_| {
                                settings.peek().save(*manga_id.peek());
                                show.set(false);
                            },
                            "Save"
                        }
                    }
                }
            }
            OptionButtons {
                label: "Reader Mode",
                options: vec![("Continous", ReaderMode::Continous), ("Paged", ReaderMode::Paged)],
                selected: s.reader_mode,
                onselect: move |mode| {
                    let mut next = *settings.peek();
                    next.reader_mode = mode;
                    apply(next);
                },
            }
            OptionButtons {
                label: "Padding",
                options: vec![("Enable", true), ("Disable", false)],
                selected: s.padding,
                onselect: move |padding| {
                    let mut next = *settings.peek();
                    next.padding = padding;
                    apply(next);
                },
                dimmed: !continuous,
            }
            OptionButtons {
                label: "Display Mode",
                options: vec![
                    ("Single", DisplayMode::Single),
                    ("Double", DisplayMode::Double),
                    ("Auto", DisplayMode::Auto),
                ],
                selected: s.display_mode,
                onselect: move |mode| {
                    let mut next = *settings.peek();
                    next.display_mode = mode;
                    apply(next);
                },
                dimmed: continuous,
            }
            OptionButtons {
                label: "Direction",
                options: vec![
                    ("Left to Right", Direction::LeftToRight),
                    ("Right to Left", Direction::RightToLeft),
                ],
                selected: s.direction,
                onselect: move |direction| {
                    let mut next = *settings.peek();
                    next.direction = direction;
                    apply(next);
                },
                dimmed: continuous,
            }
            OptionButtons {
                label: "Background",
                options: vec![("Black", Background::Black), ("White", Background::White)],
                selected: s.background,
                onselect: move |background| {
                    let mut next = *settings.peek();
                    next.background = background;
                    apply(next);
                },
            }
            OptionButtons {
                label: "Fit",
                options: vec![("Height", Fit::Height), ("Width", Fit::Width), ("All", Fit::All)],
                selected: s.fit,
                onselect: move |fit| {
                    let mut next = *settings.peek();
                    next.fit = fit;
                    apply(next);
                },
            }
        }
    }
}
