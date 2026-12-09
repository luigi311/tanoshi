use dioxus::prelude::*;

use crate::query;
use crate::route::Route;
use crate::utils::detach_report;

/// Settings form for an admin to add a user.
#[component]
pub fn CreateUser() -> Element {
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut is_admin = use_signal(|| false);

    rsx! {
        form {
            style: "display: flex; flex-direction: column; max-width: 1024px; margin: auto;",
            onsubmit: move |e| {
                e.prevent_default();
                let (name, pass, admin) = (username(), password(), is_admin());
                async move {
                    let write = query::user_register(name, pass, admin);
                    if detach_report(write, "error register").await.is_some() {
                        username.set(String::new());
                        password.set(String::new());
                        navigator().push(Route::SettingsUsers {});
                    }
                }
            },
            input {
                style: "margin: 0.5rem; padding: 0.5rem; border-radius: 0.5rem;",
                r#type: "username",
                placeholder: "Username",
                value: "{username}",
                oninput: move |e| username.set(e.value()),
            }
            input {
                style: "margin: 0.5rem; padding: 0.5rem; border-radius: 0.5rem;",
                r#type: "password",
                placeholder: "Password",
                value: "{password}",
                oninput: move |e| password.set(e.value()),
            }
            label { style: "display: flex; align-items: center; padding: 0.5rem;",
                input {
                    r#type: "checkbox",
                    checked: is_admin(),
                    onchange: move |e| is_admin.set(e.checked()),
                }
                "Admin"
            }
            div { style: "display: flex; align-items: center; padding: 0.5rem;",
                input { r#type: "submit", value: "Create" }
            }
        }
    }
}
