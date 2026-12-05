//! Regenerates include/chat_bridge.h from src/lib.rs with cbindgen, so the C header
//! the iPhone app sees can't drift from the Rust it calls. The header is committed;
//! cbindgen only rewrites it when its contents change.

use std::{env, path::PathBuf};

fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-changed=cbindgen.toml");
    let config = cbindgen::Config::from_file(dir.join("cbindgen.toml")).expect("reading cbindgen.toml");
    cbindgen::Builder::new()
        .with_crate(&dir)
        .with_config(config)
        .generate()
        .expect("generating chat_bridge.h")
        .write_to_file(dir.join("include/chat_bridge.h"));
}
