use dioxus::core::spawn_forever;
use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;

use crate::common::icons;

static MESSAGE: GlobalSignal<Option<String>> = Signal::global(|| None);
static GENERATION: GlobalSignal<u64> = Signal::global(|| 0);

/// Shows a message at the bottom of the screen for five seconds.
pub fn show(message: String) {
    *MESSAGE.write() = Some(message);
    let generation = *GENERATION.peek() + 1;
    *GENERATION.write() = generation;
    spawn_forever(async move {
        TimeoutFuture::new(5_000).await;
        // A newer message gets its own five seconds.
        if *GENERATION.peek() == generation {
            *MESSAGE.write() = None;
        }
    });
}

/// Dismisses any visible snackbar immediately.
pub fn clear() {
    let generation = *GENERATION.peek() + 1;
    *GENERATION.write() = generation;
    *MESSAGE.write() = None;
}

#[component]
pub fn Snackbar() -> Element {
    let Some(message) = MESSAGE() else {
        return rsx! {};
    };
    rsx! {
        div { class: "snackbar",
            div {
                span { "{message}" }
                button {
                    onclick: move |_| *MESSAGE.write() = None,
                    svg {
                        xmlns: "http://www.w3.org/2000/svg",
                        view_box: "0 0 24 24",
                        stroke: "currentColor",
                        fill: "none",
                        class: "icon",
                        path {
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            stroke_width: "2",
                            class: "heroicon-ui",
                            d: icons::X,
                        }
                    }
                }
            }
        }
    }
}
