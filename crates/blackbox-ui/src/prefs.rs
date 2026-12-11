//! Browser preferences, stored under one namespaced, versioned key. They hold
//! display choices only: never the API token or anything recorded.
// Native builds compile this module only for its tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use serde::{Deserialize, Serialize};

use crate::route::Page;

pub const STORAGE_KEY: &str = "blackbox.studio.prefs.v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follow the operating system's light or dark setting.
    System,
    #[default]
    Dark,
    Light,
    /// Pure black surfaces for OLED displays.
    Oled,
}

impl Theme {
    pub const ALL: [Theme; 4] = [Theme::System, Theme::Dark, Theme::Light, Theme::Oled];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Oled => "oled",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Oled => "OLED black",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.slug() == slug)
    }
}

/// Saved preferences. Missing or unknown fields fall back to defaults, so an
/// older or damaged entry never stops the dashboard from loading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: Theme,
    pub sidebar_collapsed: bool,
    pub page: Page,
    /// Overview cards and charts the user hid, by ID.
    pub hidden: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            sidebar_collapsed: false,
            page: Page::Overview,
            hidden: Vec::new(),
        }
    }
}

impl Prefs {
    pub fn parse(stored: Option<&str>) -> Self {
        stored
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("preferences always serialize")
    }
}

#[cfg(target_arch = "wasm32")]
pub use browser::Preferences;

#[cfg(target_arch = "wasm32")]
mod browser {
    use super::*;
    use leptos::prelude::*;

    /// Reactive preferences, saved whenever one changes.
    #[derive(Clone, Copy)]
    pub struct Preferences {
        pub theme: RwSignal<Theme>,
        pub sidebar_collapsed: RwSignal<bool>,
        pub page: RwSignal<Page>,
        pub hidden: RwSignal<Vec<String>>,
    }

    fn storage() -> Option<web_sys::Storage> {
        window().local_storage().ok().flatten()
    }

    impl Preferences {
        pub fn load() -> Self {
            let stored = storage().and_then(|s| s.get_item(STORAGE_KEY).ok().flatten());
            let prefs = Prefs::parse(stored.as_deref());
            let this = Self {
                theme: RwSignal::new(prefs.theme),
                sidebar_collapsed: RwSignal::new(prefs.sidebar_collapsed),
                page: RwSignal::new(prefs.page),
                hidden: RwSignal::new(prefs.hidden),
            };
            Effect::new(move |_| {
                let prefs = Prefs {
                    theme: this.theme.get(),
                    sidebar_collapsed: this.sidebar_collapsed.get(),
                    page: this.page.get(),
                    hidden: this.hidden.get(),
                };
                // Private browsing may refuse storage; the dashboard still works.
                if let Some(storage) = storage() {
                    let _ = storage.set_item(STORAGE_KEY, &prefs.encode());
                }
            });
            Effect::new(move |_| {
                let theme = this.theme.get();
                if let Some(root) = document().document_element() {
                    let _ = root.set_attribute("data-theme", theme.slug());
                }
            });
            this
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_survive_damage() {
        let prefs = Prefs {
            theme: Theme::Oled,
            sidebar_collapsed: true,
            page: Page::Timeline,
            hidden: vec!["cost".into()],
        };
        assert_eq!(Prefs::parse(Some(&prefs.encode())), prefs);
        for damaged in [None, Some(""), Some("not json"), Some("[1,2]")] {
            assert_eq!(Prefs::parse(damaged), Prefs::default(), "{damaged:?}");
        }
        // Unknown fields and values fall back field by field where possible.
        let partial = Prefs::parse(Some(r#"{"theme":"light","future":1}"#));
        assert_eq!(partial.theme, Theme::Light);
        assert_eq!(partial.page, Page::Overview);
        assert_eq!(Prefs::parse(Some(r#"{"theme":"neon"}"#)), Prefs::default());
    }

    #[test]
    fn nothing_sensitive_is_stored() {
        let text = Prefs::default().encode();
        for word in ["token", "auth", "key", "body"] {
            assert!(!text.contains(word), "{text}");
        }
        for theme in Theme::ALL {
            assert_eq!(Theme::from_slug(theme.slug()), Some(theme));
        }
    }
}
