use std::path::Path;

fn main() {
    let dist = Path::new("../blackbox-ui/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    assert!(
        dist.join("index.html").is_file(),
        "Build the Blackbox UI first: cd crates/blackbox-ui && trunk build --release --locked"
    );
}
