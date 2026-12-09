use std::collections::HashSet;

use dioxus::prelude::*;
use dioxus::web::WebEventExt;
use wasm_bindgen::JsCast;
use web_sys::{Element as WebElement, Event as WebEvent, HtmlInputElement};

use crate::common::{Input, SettingsSheet, TriState, icons};
use crate::fast_dom;
use crate::utils::EventListenerGuard;

/// The input at `path`, where each index after the first goes into a group.
fn input_at<'a>(inputs: &'a mut [Input], path: &[usize]) -> Option<&'a mut Input> {
    let (first, rest) = path.split_first()?;
    let mut input = inputs.get_mut(*first)?;
    for index in rest {
        input = match input {
            Input::Group { state, .. } => state.get_mut(*index)?,
            _ => return None,
        };
    }
    Some(input)
}

fn input_ref<'a>(inputs: &'a [Input], path: &[usize]) -> Option<&'a Input> {
    let (first, rest) = path.split_first()?;
    let mut input = inputs.get(*first)?;
    for index in rest {
        input = match input {
            Input::Group { state, .. } => state.get(*index)?,
            _ => return None,
        };
    }
    Some(input)
}

fn update(mut inputs: CopyValue<Vec<Input>>, path: &[usize], f: impl FnOnce(&mut Input)) {
    if let Some(input) = input_at(&mut inputs.write(), path) {
        f(input);
    }
}

fn tristate_code(selected: Option<TriState>) -> u8 {
    match selected {
        None | Some(TriState::Ignored) => 0,
        Some(TriState::Included) => 1,
        Some(TriState::Excluded) => 2,
    }
}

/// Source filters (as a modal with an Apply button) or source preferences
/// (inline, with an Apply button below).
#[component]
pub fn InputListSheet(
    inputs: CopyValue<Vec<Input>>,
    version: Signal<u64>,
    show: Signal<bool>,
    #[props(default = true)] use_modal: bool,
    on_apply: EventHandler,
) -> Element {
    let expanded = use_signal(HashSet::<usize>::new);
    let ver = version();
    let count = inputs.peek().len();
    let style = if use_modal {
        "padding-top: 0 !important; max-height: 80%; overflow: auto;"
    } else {
        "padding-top: 0.5rem !important;"
    };

    rsx! {
        div { width: if !use_modal { "100%" },
            SettingsSheet { show, use_modal, style: style.to_string(),
                if use_modal {
                    div { style: "display: flex; position: sticky; top: 0; padding-top: 0.5rem; justify-content: space-between; margin-bottom: 0.5rem; background-color: var(--modal-background-color) !important;",
                        span { style: "font-size: large", "Filters" }
                        div {
                            button {
                                onclick: move |_| {
                                    on_apply.call(());
                                    show.set(false);
                                },
                                "Apply"
                            }
                        }
                    }
                }
                for index in 0..count {
                    InputField { key: "{ver}-{index}", inputs, version, path: vec![index], expanded }
                }
            }
            if !use_modal {
                button {
                    class: "uninstall-btn",
                    style: "margin-top: 0.5rem; margin-bottom: 0.5rem;",
                    onclick: move |_| on_apply.call(()),
                    span { style: "color: var(--primary-color) !important", "Apply" }
                }
            }
        }
    }
}

#[component]
fn InputField(
    inputs: CopyValue<Vec<Input>>,
    version: Signal<u64>,
    path: Vec<usize>,
    expanded: Signal<HashSet<usize>>,
) -> Element {
    // Only rerender this single field when its own value changes.
    let mut local_rev = use_signal(|| 0u32);
    let _ = local_rev();
    let _ = version();
    let set = {
        let path = path.clone();
        use_callback(move |f: Box<dyn FnOnce(&mut Input)>| {
            update(inputs, &path, f);
            local_rev += 1;
        })
    };
    let Some(input) = input_ref(&inputs.peek(), &path).cloned() else {
        return rsx! {};
    };
    let top = path[0];
    let is_expanded = expanded.read().contains(&top);

    match input {
        Input::Text { name, state } => rsx! {
            div { style: "margin-top: 0.25rem; margin-bottom: 0.25rem;",
                label { "{name}" }
                div { class: "reader-settings-row", style: "display: flex;",
                    input {
                        r#type: "text",
                        value: state.unwrap_or_default(),
                        oninput: move |e| {
                            let value = e.value();
                            set.call(Box::new(move |input| {
                                if let Input::Text { state, .. } = input {
                                    *state = (!value.is_empty()).then_some(value);
                                }
                            }))
                        },
                    }
                }
            }
        },
        Input::Checkbox { name, state } => rsx! {
            div { style: "margin-top: 0.25rem; margin-bottom: 0.25rem; display: flex; justify-content: space-between;",
                label { r#for: "{name}", "{name}" }
                div { class: "reader-settings-row",
                    input {
                        id: "{name}",
                        r#type: "checkbox",
                        checked: state.unwrap_or(false),
                        onchange: move |e| {
                            let checked = e.checked();
                            set.call(Box::new(move |input| {
                                if let Input::Checkbox { state, .. } = input {
                                    *state = Some(checked);
                                }
                            }))
                        },
                    }
                }
            }
        },
        Input::Select {
            name,
            values,
            state,
        } => {
            let selected = state.unwrap_or_default();
            rsx! {
                div { style: "margin-top: 0.25rem; margin-bottom: 0.25rem; display: flex; justify-content: space-between;",
                    label { "{name}" }
                    div { class: "reader-settings-row",
                        select {
                            onchange: move |e| {
                                let index = e.value().parse::<i64>().ok();
                                set.call(Box::new(move |input| {
                                    if let Input::Select { state, .. } = input {
                                        *state = index;
                                    }
                                }))
                            },
                            for (index, value) in values.iter().enumerate() {
                                option {
                                    value: "{index}",
                                    selected: selected == index as i64,
                                    "{value}"
                                }
                            }
                        }
                    }
                }
            }
        }
        Input::Group { name, state } => {
            let all_tristate = state.iter().all(|item| matches!(item, Input::State { .. }));
            rsx! {
                div { style: "margin-top: 0.25rem; margin-bottom: 0.25rem;",
                    CollapsibleHeader { name, index: top, expanded }
                    if all_tristate {
                        TriStateGroup {
                            inputs,
                            version,
                            path: path.clone(),
                            is_expanded,
                        }
                    } else {
                        div {
                            class: "reader-settings-row",
                            style: "padding: 0.5rem;",
                            display: if !is_expanded { "none" },
                            for index in 0..state.len() {
                                InputField {
                                    key: "{index}",
                                    inputs,
                                    version,
                                    path: path.iter().copied().chain([index]).collect::<Vec<_>>(),
                                    expanded,
                                }
                            }
                        }
                    }
                }
            }
        }
        Input::Sort {
            name,
            values,
            selection,
        } => rsx! {
            div { style: "margin-top: 0.25rem; margin-bottom: 0.25rem;",
                CollapsibleHeader { name: name.clone(), index: top, expanded }
                div {
                    class: "reader-settings-row",
                    style: "padding: 0.5rem;",
                    display: if !is_expanded { "none" },
                    for (index, value) in values.iter().enumerate() {
                        SortOption {
                            key: "{index}",
                            group: name.clone(),
                            label: value.to_string(),
                            index: index as i64,
                            selection,
                            onselect: move |selection| {
                                set.call(Box::new(move |input| {
                                    if let Input::Sort { selection: current, .. } = input {
                                        *current = selection;
                                    }
                                }))
                            },
                        }
                    }
                }
            }
        },
        Input::State { name, selected } => rsx! {
            TriStateField {
                name,
                selected,
                onchange: move |selected| {
                    set.call(Box::new(move |input| {
                        if let Input::State { selected: current, .. } = input {
                            *current = Some(selected);
                        }
                    }))
                },
            }
        },
    }
}

/// Fast DOM container for a group of tri-state checkboxes (e.g. 100+ genres).
/// Uses a native click listener so toggling a checkbox updates synchronously
/// with zero VDOM diffing or synthetic event overhead.
#[component]
fn TriStateGroup(
    mut inputs: CopyValue<Vec<Input>>,
    version: Signal<u64>,
    path: Vec<usize>,
    is_expanded: bool,
) -> Element {
    let mut container = use_signal(|| None::<WebElement>);
    let mut rows = use_hook(|| CopyValue::new(None::<js_sys::Array>));
    let mut listener = use_hook(|| CopyValue::new(None::<EventListenerGuard>));
    let path_mount = path.clone();
    let path_click = path;

    use_effect(move || {
        let _ = version();
        let Some(el) = container.read().clone() else {
            return;
        };
        let guard = inputs.peek();
        let Some(Input::Group { state, .. }) = input_ref(&guard, &path_mount) else {
            return;
        };
        let packed = fast_dom::pack_strs(
            state.len() * 16,
            state.iter().filter_map(|item| match item {
                Input::State { name, .. } => Some(name.as_str()),
                _ => None,
            }),
        );
        let codes: Vec<u8> = state
            .iter()
            .filter_map(|item| match item {
                Input::State { selected, .. } => Some(tristate_code(*selected)),
                _ => None,
            })
            .collect();
        rows.set(Some(fast_dom::tristate_mount(&el, &packed, &codes)));
    });

    use_drop(move || {
        listener.set(None);
        rows.set(None);
    });

    rsx! {
        div {
            class: "reader-settings-row",
            style: "padding: 0.5rem;",
            display: if !is_expanded { "none" },
            onmounted: move |e| {
                let Ok(el) = e.data().as_web_event().dyn_into::<WebElement>() else {
                    return;
                };
                let path_click = path_click.clone();
                let guard = EventListenerGuard::new(
                    el.clone().into(),
                    "click",
                    false,
                    false,
                    Box::new(move |ev: WebEvent| {
                        let Some(target) = ev.target() else {
                            return;
                        };
                        let idx = fast_dom::closest_idx(target.as_ref(), "div");
                        if idx < 0 {
                            return;
                        }
                        let idx = idx as usize;
                        let next_code = {
                            let mut guard = inputs.write();
                            let Some(Input::Group { state, .. }) = input_at(&mut guard, &path_click) else {
                                return;
                            };
                            let Some(Input::State { selected, .. }) = state.get_mut(idx) else {
                                return;
                            };
                            let next = match *selected {
                                Some(TriState::Ignored) | None => TriState::Included,
                                Some(TriState::Included) => TriState::Excluded,
                                Some(TriState::Excluded) => TriState::Ignored,
                            };
                            *selected = Some(next);
                            tristate_code(*selected)
                        };
                        if let Some(r) = &*rows.peek() {
                            fast_dom::tristate_set(r, idx as u32, next_code);
                        }
                    }),
                );
                listener.set(Some(guard));
                container.set(Some(el));
            },
        }
    }
}

#[component]
fn CollapsibleHeader(name: String, index: usize, expanded: Signal<HashSet<usize>>) -> Element {
    let chevron = if expanded.read().contains(&index) {
        icons::S_CHEVRON_UP
    } else {
        icons::S_CHEVRON_DOWN
    };
    rsx! {
        div {
            style: "display: flex; justify-content: space-between;",
            onclick: move |_| {
                let mut expanded = expanded.write();
                if !expanded.remove(&index) {
                    expanded.insert(index);
                }
            },
            label { "{name}" }
            icons::Solid { paths: chevron }
        }
    }
}

#[component]
fn SortOption(
    group: String,
    label: String,
    index: i64,
    selection: Option<(i64, bool)>,
    onselect: EventHandler<Option<(i64, bool)>>,
) -> Element {
    let selected = selection.filter(|(i, _)| *i == index);
    let arrow = match selected {
        Some((_, true)) => icons::S_SORT_ASC,
        _ => icons::S_SORT_DESC,
    };
    rsx! {
        div { style: "margin: 0.5rem; display: flex; align-items: center;",
            label { style: "margin-right: 0.5rem;",
                input {
                    class: "tri-state",
                    r#type: "radio",
                    name: "{group}",
                    id: "{label}",
                    checked: selected.is_some(),
                    onchange: move |e| {
                        let checked = e
                            .try_as_web_event()
                            .and_then(|e| e.target())
                            .and_then(|t| t.dyn_into::<HtmlInputElement>().ok())
                            .is_some_and(|input| input.checked());
                        if checked {
                            onselect.call(Some((index, true)));
                        }
                    },
                }
                if selected.is_some() {
                    icons::Solid { paths: arrow }
                } else {
                    svg {
                        xmlns: "http://www.w3.org/2000/svg",
                        fill: "currentColor",
                        view_box: "0 0 20 20",
                        class: "icon",
                    }
                }
            }
            label {
                r#for: "{label}",
                onclick: move |_| {
                    if let Some((i, asc)) = selected {
                        onselect.call(Some((i, !asc)));
                    }
                },
                "{label}"
            }
        }
    }
}

/// A standalone tri-state checkbox (outside an all-tri-state group).
#[component]
fn TriStateField(
    name: String,
    selected: Option<TriState>,
    onchange: EventHandler<TriState>,
) -> Element {
    let mut checkbox = use_signal(|| None::<HtmlInputElement>);
    let indeterminate = matches!(selected, None | Some(TriState::Ignored));
    let checked = selected == Some(TriState::Included);
    use_effect(use_reactive!(|indeterminate, checked| {
        if let Some(checkbox) = checkbox.read().as_ref() {
            checkbox.set_checked(checked);
            checkbox.set_indeterminate(indeterminate);
        }
    }));

    rsx! {
        div {
            style: "margin-top: 0.25rem; margin-bottom: 0.25rem; display: flex; align-items: center;",
            onclick: move |_| {
                onchange.call(match selected {
                    Some(TriState::Ignored) | None => TriState::Included,
                    Some(TriState::Included) => TriState::Excluded,
                    Some(TriState::Excluded) => TriState::Ignored,
                })
            },
            input {
                class: "tri-state",
                style: "margin-top: 0.25rem; margin-bottom: 0.25rem;",
                r#type: "checkbox",
                checked,
                onmounted: move |e| {
                    checkbox.set(e.data().as_web_event().dyn_into::<HtmlInputElement>().ok());
                },
            }
            label {
                text_decoration: if selected == Some(TriState::Excluded) { "line-through" },
                "{name}"
            }
        }
    }
}
