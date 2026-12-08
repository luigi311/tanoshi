use dioxus::prelude::*;

/// Loading indicator. The fullscreen variant covers the page and, given
/// `on_cancel`, offers a Cancel button.
#[component]
pub fn Spinner(
    #[props(default)] fullscreen: bool,
    #[props(default)] on_cancel: Option<EventHandler>,
) -> Element {
    rsx! {
        div { class: "spinner", class: if fullscreen { "fullscreen" },
            div { class: "loader" }
            if let Some(on_cancel) = on_cancel {
                button { onclick: move |_| on_cancel.call(()), "Cancel" }
            }
        }
    }
}
