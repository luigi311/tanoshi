use dioxus::prelude::*;

use crate::common::{Input, InputListSheet};
use crate::query;
use crate::route::Route;
use crate::utils::{detach_report, report};

#[derive(Clone, PartialEq)]
struct SourceInfo {
    name: String,
    version: String,
    icon: String,
    preferences: Vec<Input>,
}

/// Keyed by the source, so going to another source starts a new fetch and
/// draft, and shows no actions for the old source while it loads.
#[component]
pub fn SettingsSource(source_id: i64) -> Element {
    rsx! {
        SourcePage { key: "{source_id}", source_id }
    }
}

#[component]
fn SourcePage(source_id: i64) -> Element {
    let source = use_resource(move || async move {
        let s = report(query::fetch_source(source_id).await, "")?;
        Some(SourceInfo {
            name: s.name,
            version: s.version,
            icon: s.icon,
            preferences: s.preferences,
        })
    });

    rsx! {
        div {
            class: "content",
            style: "display: flex; flex-direction: column; align-items: center;",
            if let Some(Some(source)) = source.read().clone() {
                SourceDetail { source_id, source }
            }
        }
    }
}

/// The loaded source; its preferences are edited locally until applied.
#[component]
fn SourceDetail(source_id: i64, source: SourceInfo) -> Element {
    let preferences = use_hook(|| CopyValue::new(source.preferences.clone()));
    let version = use_signal(|| 0u64);
    let show = use_signal(|| true);

    rsx! {
        div { style: "display: flex; flex-direction: column; align-items: center;",
            img { style: "width: 3rem; height: 3rem;", src: "{source.icon}" }
            span { "{source.name}" }
            span { "{source.version}" }
        }
        InputListSheet {
            inputs: preferences,
            version,
            show,
            use_modal: false,
            on_apply: move |_| async move {
                let prefs = preferences.peek().clone();
                detach_report(query::set_preferences(source_id, prefs), "").await;
            },
        }
        if source_id > 1 {
            button {
                class: "uninstall-btn",
                onclick: move |_| async move {
                    if detach_report(query::uninstall_source(source_id), "").await.is_some() {
                        navigator().push(Route::SettingsSources {});
                    }
                },
                span { "Uninstall" }
            }
        }
    }
}
