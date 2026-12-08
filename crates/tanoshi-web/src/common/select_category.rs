use dioxus::prelude::*;

use crate::common::{SettingsSheet, SheetHeader, snackbar};
use crate::query;

#[derive(Clone, PartialEq)]
struct CategoryChoice {
    id: i64,
    name: String,
    selected: bool,
}

/// Asks which categories to add a manga to. With only the default category
/// there is nothing to choose, so it selects none right away.
#[component]
pub fn SelectCategoryModal(on_select: EventHandler<Vec<i64>>, on_close: EventHandler) -> Element {
    let mut show = use_signal(|| false);
    let mut categories = use_signal(Vec::<CategoryChoice>::new);
    use_hook(|| {
        spawn(async move {
            match query::fetch_categories().await {
                Ok(res) if res.len() == 1 => on_select.call(vec![]),
                Ok(res) => {
                    categories.set(
                        res.into_iter()
                            .filter_map(|c| {
                                Some(CategoryChoice {
                                    id: c.id?,
                                    name: c.name,
                                    selected: false,
                                })
                            })
                            .collect(),
                    );
                    show.set(true);
                }
                Err(e) => snackbar::show(format!("failed to fetch categories {e}")),
            }
        })
    });
    // Dismissed with the backdrop.
    let mut was_shown = use_hook(|| CopyValue::new(false));
    use_effect(move || {
        if show() {
            was_shown.set(true);
        } else if *was_shown.peek() {
            on_close.call(());
        }
    });

    rsx! {
        div { style: "overflow: initial !important",
            SettingsSheet { show, style: "max-height: 80vh; min-height: 5vh;".to_string(),
                SheetHeader { title: "Select Categories",
                    button {
                        onclick: move |_| {
                            let ids = categories
                                .read()
                                .iter()
                                .filter(|cat| cat.selected)
                                .map(|cat| cat.id)
                                .collect();
                            on_select.call(ids);
                        },
                        "OK"
                    }
                }
                ul { class: "list",
                    for (index, cat) in categories.read().iter().enumerate() {
                        li {
                            key: "{cat.id}",
                            class: "list-item",
                            style: "padding: 0.5rem",
                            onclick: move |_| {
                                let mut categories = categories.write();
                                categories[index].selected = !categories[index].selected;
                            },
                            input {
                                r#type: "checkbox",
                                style: "height: 0.75rem; width: 0.75rem; margin-left: 0.5rem; margin-right: 0.5rem; margin-top: auto; margin-bottom: auto;",
                                checked: cat.selected,
                                // The row's click handler toggles it.
                                onclick: move |e| e.stop_propagation(),
                                onchange: move |e| categories.write()[index].selected = e.checked(),
                            }
                            span { style: "margin-left: 0.5rem", "{cat.name}" }
                        }
                    }
                }
            }
        }
    }
}
