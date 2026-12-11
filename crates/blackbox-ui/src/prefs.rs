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

/// A setting with a fixed set of values, each with a stable slug for storage
/// and the page root's `data-*` attribute, and a label for the settings page.
macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = ($slug:literal, $label:literal)),+ $(,)? } default $default:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }
        impl $name {
            pub const ALL: &[$name] = &[$($name::$variant),+];
            pub const fn slug(self) -> &'static str {
                match self { $(Self::$variant => $slug),+ }
            }
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }
        }
        const _: () = { let _ = $name::$default; };
    };
}

choice!(
    /// The highlight colour for links, selection and the main series.
    Accent { #[default] Cyan = ("cyan", "Cyan"), Blue = ("blue", "Blue"), Violet = ("violet", "Violet"),
        Green = ("green", "Green"), Amber = ("amber", "Amber") } default Cyan
);
choice!(
    /// Spacing and control height.
    Density { #[default] Comfortable = ("comfortable", "Comfortable"), Compact = ("compact", "Compact") } default Comfortable
);
choice!(
    TextSize { Small = ("small", "Small"), #[default] Default = ("default", "Default"), Large = ("large", "Large") } default Default
);
choice!(
    /// Animations follow the operating system's setting unless reduced here.
    Motion { #[default] System = ("system", "Follow the system"), Reduce = ("reduce", "Reduce") } default System
);
choice!(
    TimelineView { #[default] Graph = ("graph", "Graph"), List = ("list", "List") } default Graph
);
choice!(
    /// How times are shown. Stored times are always UTC milliseconds.
    Clock { #[default] Utc = ("utc", "UTC"), Local = ("local", "This computer's time zone") } default Utc
);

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
    pub accent: Accent,
    pub density: Density,
    pub text_size: TextSize,
    pub motion: Motion,
    /// The page Studio opens on; `None` reopens the last page.
    pub landing: Option<Page>,
    pub timeline_view: TimelineView,
    /// Whether the timeline starts by following the newest event.
    pub follow_latest: bool,
    pub clock: Clock,
    /// Whether the first-run welcome was dismissed.
    pub welcomed: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            sidebar_collapsed: false,
            page: Page::Overview,
            hidden: Vec::new(),
            accent: Accent::default(),
            density: Density::default(),
            text_size: TextSize::default(),
            motion: Motion::default(),
            landing: None,
            timeline_view: TimelineView::default(),
            follow_latest: true,
            clock: Clock::default(),
            welcomed: false,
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
        pub accent: RwSignal<Accent>,
        pub density: RwSignal<Density>,
        pub text_size: RwSignal<TextSize>,
        pub motion: RwSignal<Motion>,
        pub landing: RwSignal<Option<Page>>,
        pub timeline_view: RwSignal<TimelineView>,
        pub follow_latest: RwSignal<bool>,
        pub clock: RwSignal<Clock>,
        pub welcomed: RwSignal<bool>,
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
                accent: RwSignal::new(prefs.accent),
                density: RwSignal::new(prefs.density),
                text_size: RwSignal::new(prefs.text_size),
                motion: RwSignal::new(prefs.motion),
                landing: RwSignal::new(prefs.landing),
                timeline_view: RwSignal::new(prefs.timeline_view),
                follow_latest: RwSignal::new(prefs.follow_latest),
                clock: RwSignal::new(prefs.clock),
                welcomed: RwSignal::new(prefs.welcomed),
            };
            crate::format::use_local_time(prefs.clock == Clock::Local);
            Effect::new(move |_| {
                let prefs = Prefs {
                    theme: this.theme.get(),
                    sidebar_collapsed: this.sidebar_collapsed.get(),
                    page: this.page.get(),
                    hidden: this.hidden.get(),
                    accent: this.accent.get(),
                    density: this.density.get(),
                    text_size: this.text_size.get(),
                    motion: this.motion.get(),
                    landing: this.landing.get(),
                    timeline_view: this.timeline_view.get(),
                    follow_latest: this.follow_latest.get(),
                    clock: this.clock.get(),
                    welcomed: this.welcomed.get(),
                };
                // Private browsing may refuse storage; the dashboard still works.
                if let Some(storage) = storage() {
                    let _ = storage.set_item(STORAGE_KEY, &prefs.encode());
                }
            });
            Effect::new(move |_| {
                let attributes = [
                    ("data-theme", this.theme.get().slug()),
                    ("data-accent", this.accent.get().slug()),
                    ("data-density", this.density.get().slug()),
                    ("data-text", this.text_size.get().slug()),
                    ("data-motion", this.motion.get().slug()),
                ];
                if let Some(root) = document().document_element() {
                    for (name, value) in attributes {
                        let _ = root.set_attribute(name, value);
                    }
                }
            });
            Effect::new(move |_| crate::format::use_local_time(this.clock.get() == Clock::Local));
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
            accent: Accent::Violet,
            density: Density::Compact,
            text_size: TextSize::Large,
            motion: Motion::Reduce,
            landing: Some(Page::Checkpoints),
            timeline_view: TimelineView::List,
            follow_latest: false,
            clock: Clock::Local,
            welcomed: true,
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
        // Slugs are distinct, so each stored value reads back as itself.
        let slugs: std::collections::HashSet<_> = Accent::ALL.iter().map(|a| a.slug()).collect();
        assert_eq!(slugs.len(), Accent::ALL.len());
        assert_eq!(serde_json::to_string(&Clock::Local).unwrap(), "\"local\"");
        assert_eq!(Clock::Local.slug(), "local");
        assert_eq!(TextSize::default(), TextSize::Default);
    }

    #[test]
    fn preferences_saved_before_these_settings_still_load() {
        let old = Prefs::parse(Some(
            r#"{"theme":"light","sidebar_collapsed":true,"page":"usage","hidden":[]}"#,
        ));
        assert_eq!(old.theme, Theme::Light);
        assert!(old.follow_latest);
        assert_eq!(old.clock, Clock::Utc);
        assert_eq!(old.landing, None);
    }
}
