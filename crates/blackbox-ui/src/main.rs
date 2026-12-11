#[cfg(any(target_arch = "wasm32", test))]
mod analytics;
#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod charts;
#[cfg(target_arch = "wasm32")]
mod command;
#[cfg(any(target_arch = "wasm32", test))]
mod comparison;
#[cfg(target_arch = "wasm32")]
mod event_tabs;
#[cfg(target_arch = "wasm32")]
mod files;
#[cfg(any(target_arch = "wasm32", test))]
mod filter;
#[cfg(any(target_arch = "wasm32", test))]
mod format;
#[cfg(target_arch = "wasm32")]
mod inspector;
#[cfg(any(target_arch = "wasm32", test))]
mod jsonview;
#[cfg(target_arch = "wasm32")]
mod pages;
#[cfg(any(target_arch = "wasm32", test))]
mod palette;
#[cfg(any(target_arch = "wasm32", test))]
mod patch;
#[cfg(any(target_arch = "wasm32", test))]
mod prefs;
#[cfg(target_arch = "wasm32")]
mod recorder;
#[cfg(any(target_arch = "wasm32", test))]
mod recovery;
#[cfg(any(target_arch = "wasm32", test))]
mod route;
#[cfg(any(target_arch = "wasm32", test))]
mod setup;
#[cfg(target_arch = "wasm32")]
mod shell;
#[cfg(target_arch = "wasm32")]
mod timeline;

#[cfg(target_arch = "wasm32")]
fn main() {
    leptos::mount::mount_to_body(app::App);
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("Build the Blackbox browser app with Trunk in crates/blackbox-ui.");
}
