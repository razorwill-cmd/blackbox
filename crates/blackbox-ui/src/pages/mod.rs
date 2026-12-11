//! One module per sidebar destination.
mod about;
mod checkpoints;
mod health;
mod integrations;
mod overview;
mod privacy;
mod sessions;
mod settings;
mod storage;
mod timeline;
mod usage;

pub use about::About;
pub use checkpoints::Checkpoints;
pub use health::RecorderHealth;
pub use integrations::Integrations;
pub use overview::Overview;
pub use privacy::Privacy;
pub use sessions::Sessions;
pub use settings::Settings;
pub use storage::Storage;
pub use timeline::TimelinePage;
pub use usage::Usage;

use leptos::prelude::*;

/// The heading row every page starts with.
#[component]
pub fn PageHeader(
    title: &'static str,
    #[prop(optional, into)] subtitle: Option<Signal<String>>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <div class="page-header">
            <div class="page-title"><h1>{title}</h1>
                {subtitle.map(|s| view!{<p class="page-subtitle">{move || s.get()}</p>})}</div>
            {children.map(|c| view!{<div class="page-actions">{c()}</div>})}
        </div>
    }
}
