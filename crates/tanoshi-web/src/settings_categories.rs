use std::error::Error;

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use futures::future::LocalBoxFuture;
use wasm_bindgen::JsCast;

use crate::common::{Category, icons, snackbar};
use crate::query;
use crate::settings::CategoryEditing;

const INPUT_STYLE: &str = "width: 100%; background-color: initial !important; margin: 0 !important; padding-bottom: 0 !important; padding-top: 0 !important;";

#[component]
pub fn SettingsCategory() -> Element {
    let mut editing = use_context::<CategoryEditing>().0;
    let mut categories = use_resource(|| async {
        match query::fetch_categories().await {
            Ok(res) => res
                .into_iter()
                .filter(|c| c.id.is_some())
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
    let mut new_category = use_signal(String::new);

    // Runs a change, then leaves edit mode and refetches.
    let change = move |job: LocalBoxFuture<'static, Result<(), Box<dyn Error>>>,
                       leave_edit: bool| {
        spawn(async move {
            match job.await {
                Ok(()) => {
                    if leave_edit {
                        editing.set(false);
                        new_category.set(String::new());
                    }
                    categories.restart();
                }
                Err(err) => snackbar::show(format!("{err}")),
            }
        });
    };
    let create = move || {
        let name = new_category();
        if !name.is_empty() {
            change(
                Box::pin(async move { query::create_category(&name).await }),
                true,
            );
        }
    };
    let trash: &'static [(&'static str, bool)] = &[(icons::S_TRASH, true)];
    let add: &'static [(&'static str, bool)] = &[(icons::S_VIEW_GRID_ADD, false)];
    let is_edit = editing();

    rsx! {
        div { class: "content",
            div { style: "font-size: smaller; display: flex; justify-content: flex-end;" }
            ul { class: "list",
                for (index, cat) in categories.read().iter().flatten().cloned().enumerate() {
                    li {
                        key: "{cat.id:?}",
                        class: "list-item",
                        style: "display: flex; align-items: center; padding: 0.25rem;",
                        div { style: "width: 100%",
                            if is_edit {
                                input {
                                    style: INPUT_STYLE,
                                    r#type: "text",
                                    initial_value: "{cat.name}",
                                    onmounted: move |e| {
                                        if index == 0 {
                                            let _ = e.data().as_web_event().dyn_into::<web_sys::HtmlElement>().map(|el| el.focus());
                                        }
                                    },
                                    onkeydown: move |e| {
                                        if e.key() == Key::Named(NamedKey::Enter) {
                                            e.prevent_default();
                                            let input = e.data().as_web_event().target().and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok());
                                            if let (Some(id), Some(input)) = (cat.id, input) {
                                                let name = input.value();
                                                change(Box::pin(async move { query::update_category(id, &name).await }), true);
                                            }
                                        }
                                    },
                                }
                            } else {
                                div { style: "padding: 0.25rem",
                                    span { style: "margin: 0.25rem", "{cat.name}" }
                                }
                            }
                        }
                        if is_edit {
                            button {
                                style: "margin-right: 0.5rem; color: darkred;",
                                onclick: move |_| {
                                    if let Some(id) = cat.id {
                                        change(Box::pin(async move { query::delete_category(id).await }), false);
                                    }
                                },
                                icons::Solid { paths: trash, class: "icon-sm" }
                            }
                        }
                    }
                }
                if is_edit {
                    li { class: "list-item", style: "display: flex; align-items: center;",
                        input {
                            style: "width: 100%; background-color: initial !important;",
                            r#type: "text",
                            placeholder: "New Category",
                            value: "{new_category}",
                            oninput: move |e| new_category.set(e.value()),
                            onkeydown: move |e| {
                                if e.key() == Key::Named(NamedKey::Enter) {
                                    e.prevent_default();
                                    create();
                                }
                            },
                        }
                        button {
                            style: "margin-right: 0.5rem",
                            onclick: move |_| create(),
                            icons::Solid { paths: add, class: "icon-sm" }
                        }
                    }
                }
            }
        }
    }
}
