use std::fmt::Write as _;

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use wasm_bindgen::JsCast;
use web_sys::Element as WebElement;

use crate::app::AppState;
use crate::common::{
    ChapterSettings, ChapterSettingsSheet, LibrarySettings, LibrarySettingsSheet, ReaderSettings,
    ReaderSettingsSheet, Spinner, icons,
};
use crate::fast_dom;
use crate::query;
use crate::route::Route;
use crate::utils::{detach_report, go_back, is_pending, is_tauri, report};

pub use crate::settings_categories::SettingsCategory;
pub use crate::settings_download_queue::SettingsDownloadQueue;
pub use crate::settings_migrate::SettingsMigrate;
pub use crate::settings_source::SettingsSource;

/// Whether the category page is in edit mode; its Edit button is in the
/// layout's topbar.
#[derive(Clone, Copy)]
pub struct CategoryEditing(pub Signal<bool>);

fn title(route: &Route) -> &'static str {
    match route {
        Route::Settings {} => "Settings",
        Route::SettingsAppearance {} => "Appearance",
        Route::SettingsChapters {} => "Chapters",
        Route::SettingsLibrary {} => "Library",
        Route::SettingsCategory {} => "Category",
        Route::SettingsReader {} => "Reader",
        Route::SettingsSources {} | Route::SettingsSource { .. } => "Sources",
        Route::SettingsUsers {} => "Users",
        Route::SettingsCreateUser {} => "Create User",
        Route::SettingsUser {} => "User",
        Route::SettingsDownloadQueue {} => "Downloads Queue",
        Route::SettingsMigrate {} => "Migrate Manga",
        _ => "",
    }
}

#[component]
pub fn SettingsLayout() -> Element {
    let route = use_route::<Route>();
    let mut editing = use_context_provider(|| CategoryEditing(Signal::new(false))).0;
    let is_home = route == Route::Settings {};
    // This layout outlives the category page, so leaving it ends editing.
    let on_category = route == Route::SettingsCategory {};
    use_effect(use_reactive!(|on_category| {
        if !on_category && *editing.peek() {
            editing.set(false);
        }
    }));

    rsx! {
        div { class: if is_home { "main" }, style: "padding: 0.5rem",
            div { class: if is_home && is_tauri() { "topbar tauri" } else { "topbar" },
                button {
                    style: "justify-self: start; min-width: 5.5rem;",
                    visibility: if is_home { "hidden" } else { "visible" },
                    onclick: move |_| go_back(),
                    if !is_home {
                        div { style: "display: flex; align-items: center;",
                            icons::Outline { d: icons::CHEVRON_LEFT }
                            span { "Settings" }
                        }
                    }
                }
                span { class: "title", style: "overflow: hidden; text-overflow: ellipsis;",
                    {title(&route)}
                }
                match route {
                    Route::SettingsUsers {} => rsx! {
                        button {
                            onclick: move |_| {
                                navigator().push(Route::SettingsCreateUser {});
                            },
                            icons::Outline { d: icons::USER_ADD }
                        }
                    },
                    Route::SettingsCategory {} => rsx! {
                        div { style: "display: flex; justify-content: flex-end;",
                            button {
                                onclick: move |_| editing.toggle(),
                                if editing() { "Cancel" } else { "Edit" }
                            }
                        }
                    },
                    _ => rsx! { div {} },
                }
            }
            div { class: "topbar-spacing" }
            Outlet::<Route> {}
        }
    }
}

#[derive(Clone, PartialEq)]
struct Me {
    id: i64,
    username: String,
    is_admin: bool,
}

#[component]
pub fn SettingsHome() -> Element {
    let me = use_resource(|| async {
        report(query::fetch_me().await, "").map(|me| Me {
            id: me.id,
            username: me.username,
            is_admin: me.is_admin,
        })
    });
    let me = me.read().clone().flatten();
    let is_admin = me.as_ref().is_some_and(|me| me.is_admin);

    rsx! {
        div { class: "content",
            Link { class: "me", to: Route::SettingsUser {},
                icons::Outline { d: icons::USER_CIRCLE, class: "me-icon", path_class: "heroicon-ui" }
                if let Some(me) = &me {
                    div { class: "me-detail",
                        span { class: "me-name", "{me.username}" }
                        span { class: "me-role", if me.is_admin { "Admin" } }
                    }
                }
                icons::Outline { d: icons::CHEVRON_RIGHT }
            }
            ul { class: "list group", style: "margin-bottom: 0.5rem",
                Link { class: "list-item", to: Route::SettingsAppearance {}, "Appearance" }
                Link { class: "list-item", to: Route::SettingsChapters {}, "Chapters" }
                Link { class: "list-item", to: Route::SettingsLibrary {}, "Library" }
                Link { class: "list-item", to: Route::SettingsCategory {}, "Categories" }
                Link { class: "list-item", to: Route::SettingsReader {}, "Reader" }
            }
            ul { class: "list group", style: "margin-bottom: 0.5rem",
                Link { class: "list-item", to: Route::SettingsMigrate {}, "Migrate Manga" }
                if is_admin {
                    Link { class: "list-item", to: Route::SettingsSources {}, "Sources" }
                    Link { class: "list-item", to: Route::SettingsUsers {}, "Users" }
                    Link { class: "list-item", to: Route::SettingsDownloadQueue {}, "Download Queue" }
                }
            }
            ul { class: "list group",
                for (href, label) in [
                    ("https://github.com/luigi311/tanoshi/blob/main/CHANGELOG.md", "Changelog"),
                    ("https://github.com/luigi311/tanoshi", "Github"),
                    ("https://luigi311.github.io/tanoshi", "Website"),
                    ("https://discord.gg/wPSEftdDqB", "Discord"),
                ] {
                    a { class: "list-item", href, target: "_blank", "{label}" }
                }
            }
            ServerVersion {}
        }
    }
}

#[component]
fn ServerVersion() -> Element {
    let app = use_context::<AppState>();
    let version = app
        .server_status()
        .map(|status| status.version)
        .unwrap_or_default();
    rsx! { span { style: "font-size: small", "v{version}" } }
}

#[component]
pub fn SettingsChapters() -> Element {
    let settings = use_signal(|| ChapterSettings::load(0));
    let show = use_signal(|| true);
    rsx! { ChapterSettingsSheet { settings, show, use_modal: false } }
}

#[component]
pub fn SettingsLibrary() -> Element {
    let settings = use_signal(LibrarySettings::load);
    let show = use_signal(|| true);
    rsx! { LibrarySettingsSheet { settings, show, use_modal: false } }
}

#[component]
pub fn SettingsReader() -> Element {
    let settings = use_signal(|| ReaderSettings::load(0));
    let show = use_signal(|| true);
    rsx! { ReaderSettingsSheet { settings, show, use_modal: false } }
}

#[derive(Clone, PartialEq)]
struct Source {
    id: i64,
    name: String,
    version: String,
    icon: String,
    has_update: bool,
    installed: bool,
}

#[derive(Clone, Default, PartialEq)]
struct Sources {
    installed: Vec<Source>,
    available: Vec<Source>,
}

async fn fetch_all_sources() -> Option<Sources> {
    let result = report(query::fetch_all_sources().await, "")?;
    Some(Sources {
        installed: result
            .installed_sources
            .into_iter()
            .map(|s| Source {
                id: s.id,
                name: s.name,
                version: s.version,
                icon: s.icon,
                has_update: s.has_update,
                installed: true,
            })
            .collect(),
        available: result
            .available_sources
            .into_iter()
            .map(|s| Source {
                id: s.id,
                name: s.name,
                version: s.version,
                icon: s.icon,
                has_update: false,
                installed: false,
            })
            .collect(),
    })
}

#[component]
pub fn SettingsSources() -> Element {
    let mut sources = use_resource(fetch_all_sources);
    let mut install = use_action(move |id: i64, update: bool| async move {
        let installed = if update {
            detach_report(query::update_source(id), "").await
        } else {
            detach_report(query::install_source(id), "").await
        };
        if installed.is_some() {
            sources.restart();
        }
        dioxus::Ok(())
    });
    let mut installed_ul = use_signal(|| None::<WebElement>);
    let mut available_ul = use_signal(|| None::<WebElement>);
    let mut is_busy = use_hook(|| CopyValue::new(false));

    use_effect(move || {
        let Some(inst_ul) = installed_ul.read().clone() else {
            return;
        };
        let Some(avail_ul) = available_ul.read().clone() else {
            return;
        };
        let guard = sources.read();
        let Some(data) = guard.as_ref().and_then(Option::as_ref) else {
            if guard.is_some() {
                inst_ul.set_inner_html("");
                avail_ul.set_inner_html("");
            }
            return;
        };
        let busy = *is_busy.peek();
        render_source_list(&inst_ul, &data.installed, true, busy);
        render_source_list(&avail_ul, &data.available, false, busy);
    });

    use_effect(move || {
        let busy = install.pending();
        is_busy.set(busy);
        if let Some(ul) = installed_ul.read().as_ref() {
            fast_dom::sources_set_busy(ul, busy);
        }
        if let Some(ul) = available_ul.read().as_ref() {
            fast_dom::sources_set_busy(ul, busy);
        }
    });

    let handle_click = move |e: Event<MouseData>| {
        let raw = e.data().as_web_event();
        if let Some(target) = raw.target()
            && let Some(sid_str) =
                fast_dom::closest_attr(target.as_ref(), "button[data-sid]", "data-sid")
            && let Ok(id) = sid_str.parse::<i64>()
        {
            let update =
                fast_dom::closest_attr(target.as_ref(), "button[data-sid]", "data-upd")
                    .as_deref()
                    == Some("1");
            if !install.pending() {
                install.call(id, update);
            }
            return;
        }
        fast_dom::handle_delegated_link_click(&e);
    };

    rsx! {
        div { class: "content",
            div {
                h1 { "Installed" }
                ul {
                    class: "list group",
                    onmounted: move |e| {
                        if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                            installed_ul.set(Some(el));
                        }
                    },
                    onclick: handle_click,
                }
            }
            div {
                h1 { "Available" }
                ul {
                    class: "list group",
                    onmounted: move |e| {
                        if let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() {
                            available_ul.set(Some(el));
                        }
                    },
                    onclick: handle_click,
                }
            }
        }
        if is_pending(&sources) || install.pending() {
            Spinner { fullscreen: true }
        }
    }
}

fn render_source_list(ul: &WebElement, list: &[Source], installed: bool, busy: bool) {
    let mut packed = String::with_capacity(list.len() * 48);
    let mut has_updates = Vec::with_capacity(list.len());
    for (i, s) in list.iter().enumerate() {
        if i > 0 {
            packed.push('\0');
        }
        // As text, since a JS number cannot hold every i64.
        let _ = write!(&mut packed, "{}", s.id);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &s.name);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &s.version);
        packed.push('\0');
        fast_dom::push_packed(&mut packed, &s.icon);
        has_updates.push(u8::from(s.has_update));
    }
    fast_dom::sources_render(ul, &packed, &has_updates, installed, busy);
}

#[derive(Clone, PartialEq)]
struct User {
    id: i64,
    username: String,
    is_admin: bool,
}

#[component]
pub fn SettingsUsers() -> Element {
    let mut users = use_resource(|| async {
        let (me, list) = report(query::fetch_users().await, "")?;
        let users: Vec<User> = list
            .into_iter()
            .map(|u| User {
                id: u.id,
                username: u.username,
                is_admin: u.is_admin,
            })
            .collect();
        Some((me.id, users))
    });
    let mut confirm_delete = use_signal(|| None::<i64>);
    let mut delete = use_action(move |id: i64| async move {
        detach_report(query::delete_user(id), "").await;
        // After a failure too, as someone else may have deleted the user.
        users.restart();
        confirm_delete.set(None);
        dioxus::Ok(())
    });
    let (me_id, list) = match &*users.read() {
        Some(Some((me_id, list))) => (Some(*me_id), list.clone()),
        _ => (None, Vec::new()),
    };

    rsx! {
        ul { class: "list group",
            for user in list {
                li {
                    key: "{user.id}",
                    class: "list-item",
                    style: "display: flex; justify-content: space-between;",
                    div { style: "display: flex; align-items: center; margin-right: 0.5rem;",
                        span { style: "margin: 0.5rem", "{user.username}" }
                        div { style: "display: flex; align-items: center; margin-right: 0.5rem;",
                            if user.is_admin {
                                icons::Solid { paths: icons::S_COG, class: "icon-sm" }
                            } else {
                                icons::Solid { paths: icons::S_USER, class: "icon-sm" }
                            }
                        }
                    }
                    if confirm_delete() == Some(user.id) {
                        div { style: "display: flex; align-items: center;",
                            // One deletion at a time: a new call would cancel
                            // the refresh after the running one.
                            button {
                                disabled: delete.pending(),
                                onclick: move |_| {
                                    if !delete.pending() {
                                        delete.call(user.id);
                                    }
                                },
                                "Confirm"
                            }
                            span { "/" }
                            button { onclick: move |_| confirm_delete.set(None), "Cancel" }
                        }
                    } else if me_id != Some(user.id) {
                        button {
                            id: "remove-user",
                            disabled: delete.pending(),
                            onclick: move |_| confirm_delete.set(Some(user.id)),
                            icons::Solid { paths: icons::S_TRASH, class: "icon-sm" }
                        }
                    }
                }
            }
        }
        if is_pending(&users) || delete.pending() {
            Spinner { fullscreen: true }
        }
    }
}
