//! Hash routes, so a reload or the back button keeps the current page without
//! any server-side routing in the embedded dashboard.
// Native builds compile this module only for its tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Page {
    Overview,
    Sessions,
    Timeline,
    Usage,
    Recorder,
    Checkpoints,
    Privacy,
    Storage,
    Integrations,
    Settings,
    About,
}

/// A titled group of sidebar destinations.
pub struct Section {
    pub title: &'static str,
    pub pages: &'static [Page],
}

/// Every destination that exists. Pages are added here only once they work.
pub const NAVIGATION: &[Section] = &[
    Section {
        title: "Workspace",
        pages: &[Page::Overview, Page::Sessions, Page::Timeline],
    },
    Section {
        title: "Observe",
        pages: &[Page::Usage, Page::Recorder],
    },
    Section {
        title: "Protect",
        pages: &[Page::Checkpoints, Page::Privacy, Page::Storage],
    },
    Section {
        title: "Setup",
        pages: &[Page::Integrations, Page::Settings],
    },
    Section {
        title: "Help",
        pages: &[Page::About],
    },
];

impl Page {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Sessions => "sessions",
            Self::Timeline => "timeline",
            Self::Usage => "usage",
            Self::Recorder => "recorder",
            Self::Checkpoints => "checkpoints",
            Self::Privacy => "privacy",
            Self::Storage => "storage",
            Self::Integrations => "integrations",
            Self::Settings => "settings",
            Self::About => "about",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Sessions => "Sessions",
            Self::Timeline => "Timeline",
            Self::Usage => "Tokens & cost",
            Self::Recorder => "Recorder health",
            Self::Checkpoints => "Checkpoints",
            Self::Privacy => "Privacy",
            Self::Storage => "Storage",
            Self::Integrations => "Integrations",
            Self::Settings => "Settings",
            Self::About => "About Blackbox",
        }
    }

    /// The icon name used in navigation.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Overview => "grid",
            Self::Sessions => "sessions",
            Self::Timeline => "branch",
            Self::Usage => "chart",
            Self::Recorder => "gauge",
            Self::Checkpoints => "rewind",
            Self::Privacy => "shield",
            Self::Storage => "disk",
            Self::Integrations => "plug",
            Self::Settings => "gear",
            Self::About => "info",
        }
    }

    pub fn hash(self) -> String {
        format!("#/{}", self.slug())
    }

    /// The page a location hash names, or `None` for an empty or unknown hash.
    /// Query-style suffixes such as `#/timeline?event=4` are ignored.
    pub fn from_hash(hash: &str) -> Option<Self> {
        let slug = hash.trim_start_matches('#').trim_start_matches('/');
        let slug = slug.split(['?', '/']).next().unwrap_or_default();
        NAVIGATION
            .iter()
            .flat_map(|section| section.pages)
            .copied()
            .find(|page| page.slug().eq_ignore_ascii_case(slug))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_round_trips_through_its_hash() {
        for page in NAVIGATION.iter().flat_map(|s| s.pages) {
            assert_eq!(Page::from_hash(&page.hash()), Some(*page));
        }
    }

    #[test]
    fn unknown_or_empty_hashes_name_no_page() {
        for hash in ["", "#", "#/", "#/nowhere", "#/../etc", "#overviewx"] {
            assert_eq!(Page::from_hash(hash), None, "{hash}");
        }
        assert_eq!(Page::from_hash("#/Timeline?event=4"), Some(Page::Timeline));
        assert_eq!(Page::from_hash("overview"), Some(Page::Overview));
    }
}
