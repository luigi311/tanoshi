use dioxus::prelude::*;

use crate::app::AppState;
use crate::common::{
    AppearanceSettingsPanel, ChapterSettings, ChapterSettingsSheet, CreateUser, LibrarySettings,
    LibrarySettingsSheet, Profile, ReaderSettings, ReaderSettingsSheet, Spinner, icons, snackbar,
};
use crate::query;
use crate::route::Route;
use crate::utils::{go_back, is_tauri, use_loader};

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
        query::fetch_me()
            .await
            .map(|me| Me {
                id: me.id,
                username: me.username,
                is_admin: me.is_admin,
            })
            .map_err(|err| snackbar::show(format!("{err}")))
            .ok()
    });
    let me = me.read().clone().flatten();
    let is_admin = me.as_ref().is_some_and(|me| me.is_admin);
    let version = app
        .server_status
        .read()
        .as_ref()
        .map(|status| status.version.clone())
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
pub fn SettingsAppearance() -> Element {
    rsx! { AppearanceSettingsPanel {} }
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

#[component]
pub fn SettingsUser() -> Element {
    rsx! { Profile {} }
}

#[component]
pub fn SettingsCreateUser() -> Element {
    rsx! { CreateUser {} }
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
    match query::fetch_all_sources().await {
        Ok(result) => Some(Sources {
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
        }),
        Err(err) => {
            snackbar::show(format!("{err}"));
            None
        }
    }
}

#[component]
pub fn SettingsSources() -> Element {
    let loader = use_loader();
    let mut sources = use_signal(Sources::default);
    use_hook(move || {
        loader.load(async move {
            if let Some(result) = fetch_all_sources().await {
                sources.set(result);
            }
        })
    });
    let install = move |id: i64, update: bool| {
        loader.load(async move {
            let result = if update {
                query::update_source(id).await
            } else {
                query::install_source(id).await
            };
            if let Err(err) = result {
                snackbar::show(format!("{err}"));
                return;
            }
            if let Some(result) = fetch_all_sources().await {
                sources.set(result);
            }
        })
    };

    rsx! {
        div { class: "content",
            for (title, list) in [("Installed", sources.read().installed.clone()), ("Available", sources.read().available.clone())] {
                div {
                    h1 { "{title}" }
                    ul { class: "list group",
                        for source in list {
                            SourceRow {
                                key: "{source.id}",
                                source,
                                oninstall: move |(id, update)| install(id, update),
                            }
                        }
                    }
                }
            }
        }
        if loader.is_loading() {
            Spinner { fullscreen: true }
        }
    }
}

#[component]
fn SourceRow(source: Source, oninstall: EventHandler<(i64, bool)>) -> Element {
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
                button { onclick: move |_| oninstall.call((id, true)), "Update" }
            } else if !source.installed {
                button { onclick: move |_| oninstall.call((id, false)), "Install" }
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
    let loader = use_loader();
    let mut me_id = use_signal(|| None::<i64>);
    let mut users = use_signal(Vec::<User>::new);
    let mut confirm_delete = use_signal(|| None::<i64>);

    let fetch_users = move || async move {
        match query::fetch_users().await {
            Ok((me, list)) => {
                me_id.set(Some(me.id));
                users.set(
                    list.into_iter()
                        .map(|u| User {
                            id: u.id,
                            username: u.username,
                            is_admin: u.is_admin,
                        })
                        .collect(),
                );
            }
            Err(err) => snackbar::show(format!("{err}")),
        }
    };
    use_hook(move || loader.load(fetch_users()));
    let cog: &'static [(&'static str, bool)] = &[(icons::S_COG, true)];
    let user_icon: &'static [(&'static str, bool)] = &[(icons::S_USER, true)];
    let trash: &'static [(&'static str, bool)] = &[(icons::S_TRASH, true)];

    rsx! {
        ul { class: "list group",
            for user in users.read().iter().cloned() {
                li {
                    key: "{user.id}",
                    class: "list-item",
                    style: "display: flex; justify-content: space-between;",
                    div { style: "display: flex; align-items: center; margin-right: 0.5rem;",
                        span { style: "margin: 0.5rem", "{user.username}" }
                        div { style: "display: flex; align-items: center; margin-right: 0.5rem;",
                            if user.is_admin {
                                icons::Solid { paths: cog, class: "icon-sm" }
                            } else {
                                icons::Solid { paths: user_icon, class: "icon-sm" }
                            }
                        }
                    }
                    if confirm_delete() == Some(user.id) {
                        div { style: "display: flex; align-items: center;",
                            button {
                                onclick: move |_| {
                                    loader.load(async move {
                                        match query::delete_user(user.id).await {
                                            Ok(()) => fetch_users().await,
                                            Err(err) => snackbar::show(format!("{err}")),
                                        }
                                        confirm_delete.set(None);
                                    })
                                },
                                "Confirm"
                            }
                            span { "/" }
                            button { onclick: move |_| confirm_delete.set(None), "Cancel" }
                        }
                    } else if me_id() != Some(user.id) {
                        button {
                            id: "remove-user",
                            onclick: move |_| confirm_delete.set(Some(user.id)),
                            icons::Solid { paths: trash, class: "icon-sm" }
                        }
                    }
                }
            }
        }
        if loader.is_loading() {
            Spinner { fullscreen: true }
        }
    }
}
