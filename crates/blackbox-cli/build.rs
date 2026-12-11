use std::{env, path::Path, process::Command};

/// The CLI embeds the dashboard from `crates/blackbox-ui/dist`. A fresh checkout
/// (including `cargo install --git`) has no dist folder, so build it with Trunk.
fn main() {
    let ui = Path::new("../blackbox-ui");
    let dist = ui.join("dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-env-changed=BLACKBOX_TRUNK");
    if dist.join("index.html").is_file() {
        return;
    }
    let trunk = env::var("BLACKBOX_TRUNK").unwrap_or_else(|_| "trunk".into());
    let mut command = Command::new(&trunk);
    command
        .args(["build", "--release", "--locked"])
        .current_dir(ui)
        // The outer Cargo holds a lock on its target directory until this script
        // exits, so the WASM build needs its own.
        .env(
            "CARGO_TARGET_DIR",
            Path::new(&env::var("OUT_DIR").unwrap()).join("ui-target"),
        );
    // Variables Cargo sets for build scripts describe the host build, not the
    // nested wasm32 one. Keep user configuration such as CARGO_HOME.
    for (key, _) in env::vars() {
        let host_build = matches!(
            key.as_str(),
            "TARGET"
                | "HOST"
                | "OUT_DIR"
                | "OPT_LEVEL"
                | "PROFILE"
                | "DEBUG"
                | "NUM_JOBS"
                | "RUSTC"
                | "RUSTDOC"
                | "RUSTC_LINKER"
                | "MAKEFLAGS"
                | "MFLAGS"
        ) || (key.starts_with("CARGO_")
            && ![
                "CARGO_HOME",
                "CARGO_NET_",
                "CARGO_HTTP_",
                "CARGO_REGISTRIES_",
            ]
            .iter()
            .any(|keep| key.starts_with(keep)));
        if host_build {
            command.env_remove(key);
        }
    }
    let status = command.status().unwrap_or_else(|error| {
        panic!(
            "The Blackbox dashboard is not built and `{trunk}` could not run ({error}). \
             Install it with `cargo install trunk --locked` and run \
             `rustup target add wasm32-unknown-unknown`, or set BLACKBOX_TRUNK to its path."
        )
    });
    assert!(
        status.success() && dist.join("index.html").is_file(),
        "Trunk could not build the dashboard. Check that the wasm32-unknown-unknown target \
         is installed: rustup target add wasm32-unknown-unknown"
    );
}
