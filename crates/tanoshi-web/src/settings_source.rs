use dioxus::prelude::*;

use crate::common::{Input, InputListSheet, snackbar};
use crate::query;
use crate::route::Route;
use crate::utils::use_loader;

#[derive(Clone, PartialEq)]
struct SourceInfo {
    name: String,
    version: String,
    icon: String,
}

#[component]
pub fn SettingsSource(source_id: i64) -> Element {
    let loader = use_loader();
    let mut source = use_signal(|| None::<SourceInfo>);
    let mut preferences = use_signal(Vec::<Input>::new);
    let show = use_signal(|| true);
    use_hook(move || {
        loader.load(async move {
            match query::fetch_source(source_id).await {
                Ok(s) => {
                    source.set(Some(SourceInfo {
                        name: s.name,
                        version: s.version,
                        icon: s.icon,
                    }));
                    preferences.set(s.preferences);
                }
                Err(err) => snackbar::show(format!("{err}")),
            }
        })
    });

    rsx! {
        div {
            class: "content",
            style: "display: flex; flex-direction: column; align-items: center;",
            if let Some(source) = source() {
                div { style: "display: flex; flex-direction: column; align-items: center;",
                    img { style: "width: 3rem; height: 3rem;", src: "{source.icon}" }
                    span { "{source.name}" }
                    span { "{source.version}" }
                }
            }
            InputListSheet {
                inputs: preferences,
                show,
                use_modal: false,
                on_apply: move |_| {
                    let preferences = preferences();
                    loader.load(async move {
                        if let Err(err) = query::set_preferences(source_id, preferences).await {
                            snackbar::show(format!("{err}"));
                        }
                    });
                },
            }
            if source_id > 1 {
                button {
                    class: "uninstall-btn",
                    onclick: move |_| {
                        loader.load(async move {
                            match query::uninstall_source(source_id).await {
                                Ok(_) => {
                                    navigator().push(Route::SettingsSources {});
                                }
                                Err(err) => snackbar::show(format!("{err}")),
                            }
                        })
                    },
                    span { "Uninstall" }
                }
            }
        }
    }
}
