use dioxus::prelude::*;

use crate::app::AppState;
use crate::common::{
    ChapterSettings, ChapterSettingsSheet, LibrarySettings, LibrarySettingsSheet, ReaderSettings,
    ReaderSettingsSheet, Spinner, icons,
};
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
    let app = use_context::<AppState>();
    let me = use_resource(|| async {
        report(query::fetch_me().await, "").map(|me| Me {
            id: me.id,
            username: me.username,
            is_admin: me.is_admin,
        })
    });
    let me = me.read().clone().flatten();
    let is_admin = me.as_ref().is_some_and(|me| me.is_admin);
    let version = app
        .server_status()
        .map(|status| status.version)
        .unwrap_or_default();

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
                Link { class: "list-item", to: Route::SettingsSources {}, "Sources" }
                Link { class: "list-item", to: Route::SettingsMigrate {}, "Migrate Manga" }
                if is_admin {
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
            span { style: "font-size: small", "v{version}" }
        }
    }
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
    let (installed, available) = match &*sources.read() {
        Some(Some(sources)) => (sources.installed.clone(), sources.available.clone()),
        _ => Default::default(),
    };

    rsx! {
        div { class: "content",
            for (title, list) in [("Installed", installed), ("Available", available)] {
                div {
                    h1 { "{title}" }
                    ul { class: "list group",
                        for source in list {
                            SourceRow {
                                key: "{source.id}",
                                source,
                                busy: install.pending(),
                                // One write at a time: a new call would
                                // cancel the refresh after the running one.
                                oninstall: move |(id, update)| {
                                    if !install.pending() {
                                        install.call(id, update);
                                    }
                                },
                            }
                        }
                    }
                }
            }
        }
        if is_pending(&sources) || install.pending() {
            Spinner { fullscreen: true }
        }
    }
}

#[component]
fn SourceRow(source: Source, busy: bool, oninstall: EventHandler<(i64, bool)>) -> Element {
    let id = source.id;
    let detail = rsx! {
        img {
            style: "width: 2.5rem; height: 2.5rem; margin-right: 0.5rem;",
            src: "{source.icon}",
        }
        div { style: "display: flex; flex-direction: column;",
            span { "{source.name}" }
            span { "{source.version}" }
        }
    };
    rsx! {
        li { class: "list-item",
            if source.installed {
                Link {
                    style: "display: flex; width: 100%;",
                    to: Route::SettingsSource { source_id: id },
                    {detail}
                }
            } else {
                div { style: "display: flex; width: 100%;", {detail} }
            }
            if source.installed && source.has_update {
                button { disabled: busy, onclick: move |_| oninstall.call((id, true)), "Update" }
            } else if !source.installed {
                button { disabled: busy, onclick: move |_| oninstall.call((id, false)), "Install" }
            } else {
                div {}
            }
        }
    }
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
        if detach_report(query::delete_user(id), "").await.is_some() {
            users.restart();
        }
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
