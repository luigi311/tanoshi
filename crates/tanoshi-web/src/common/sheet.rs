use dioxus::prelude::*;

/// A settings panel. As a modal it is a bottom sheet over a dimmed backdrop
/// that slides in while `show` is true; otherwise it is an inline panel (the
/// settings pages).
#[component]
pub fn SettingsSheet(
    show: Signal<bool>,
    #[props(default = true)] use_modal: bool,
    /// Extra inline style for the panel.
    #[props(default)]
    style: Option<String>,
    /// Called when the backdrop is clicked, after `show` is cleared.
    #[props(default)]
    on_dismiss: Option<EventHandler>,
    children: Element,
) -> Element {
    // Hidden until first opened, so the slide-out animation does not play
    // when the page loads.
    let mut opened = use_hook(|| CopyValue::new(!use_modal));
    let shown = show();
    if shown {
        opened.set(true);
    }
    let panel_class = match (use_modal, shown) {
        (false, _) => "reader-settings non-modal",
        (true, true) => {
            "reader-settings modal animate__animated animate__faster animate__slideInUp"
        }
        (true, false) => {
            "reader-settings modal animate__animated animate__faster animate__slideOutDown"
        }
    };
    let mut panel_style = String::new();
    if use_modal {
        panel_style.push_str("padding-bottom: calc(env(safe-area-inset-bottom) + 0.5rem);");
    }
    if let Some(style) = style {
        panel_style.push_str(&style);
    }
    rsx! {
        div {
            if use_modal && shown {
                div {
                    class: "reader-settings-background",
                    onclick: move |_| {
                        show.set(false);
                        if let Some(on_dismiss) = on_dismiss {
                            on_dismiss.call(());
                        }
                    },
                }
            }
            div {
                class: panel_class,
                style: panel_style,
                // Per property: a changed `style` string merges with the old
                // one instead of replacing it.
                display: if !*opened.peek() { "none" },
                {children}
            }
        }
    }
}

/// Title row of a modal sheet, with its action buttons.
#[component]
pub fn SheetHeader(title: &'static str, children: Element) -> Element {
    rsx! {
        div { style: "display: flex; justify-content: space-between; margin-bottom: 0.5rem;",
            span { style: "font-size: large", "{title}" }
            {children}
        }
    }
}

/// A labelled row of mutually exclusive buttons.
#[component]
pub fn OptionButtons<T: Clone + PartialEq + 'static>(
    label: &'static str,
    options: Vec<(&'static str, T)>,
    selected: T,
    onselect: EventHandler<T>,
    /// Shown faded out, for settings that do not apply in the current mode.
    #[props(default)]
    dimmed: bool,
) -> Element {
    let width = format!("width: {:.6}%", 100.0 / options.len().max(1) as f64);
    rsx! {
        div {
            style: if dimmed { "opacity: 0.5" } else { "opacity: 1" },
            label { style: "margin: 0.5rem", "{label}" }
            div { class: "reader-settings-row",
                for (name, value) in options {
                    button {
                        style: "{width}",
                        class: if value == selected { "active" },
                        onclick: move |_| onselect.call(value.clone()),
                        "{name}"
                    }
                }
            }
        }
    }
}
