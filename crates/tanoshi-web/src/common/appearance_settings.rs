use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use crate::common::OptionButtons;
use crate::utils::{apply_theme, local_storage};

#[derive(PartialEq, Copy, Clone, Serialize, Deserialize, Default)]
pub enum Theme {
    Light,
    Dark,
    #[default]
    Auto,
}

impl std::fmt::Display for Theme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Theme::Light => write!(f, "light"),
            Theme::Dark => write!(f, "dark"),
            Theme::Auto => write!(f, ""),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    pub theme: Theme,
}

impl AppearanceSettings {
    pub fn load() -> Self {
        local_storage()
            .get_item("settings:appearance")
            .ok()
            .flatten()
            .and_then(|settings| serde_json::from_str(&settings).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = local_storage().set_item(
            "settings:appearance",
            &serde_json::to_string(self).unwrap_or_default(),
        );
        let _ = local_storage().set_item("theme", &self.theme.to_string());
    }
}

/// The appearance settings page; changes apply and save immediately.
#[component]
pub fn AppearanceSettingsPanel() -> Element {
    let mut settings = use_signal(AppearanceSettings::load);
    use_effect(move || {
        let settings = settings();
        settings.save();
        apply_theme(Some(settings.theme.to_string()));
    });

    rsx! {
        div { class: "reader-settings non-modal",
            OptionButtons {
                label: "Theme",
                options: vec![("Light", Theme::Light), ("Dark", Theme::Dark), ("Auto", Theme::Auto)],
                selected: settings().theme,
                onselect: move |theme| settings.write().theme = theme,
            }
        }
    }
}
