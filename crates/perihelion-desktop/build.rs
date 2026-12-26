mod build_source;
use std::{env, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_source.rs");
    for var in ["GITHUB_ACTIONS", "GITHUB_WORKFLOW", "GITHUB_REF_TYPE"] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("Cargo manifest directory");
    let root = Path::new(&manifest).join("../..");
    let (revision, watch) = build_source::metadata(&root);
    for path in watch {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!(
        "cargo:rustc-env=PERIHELION_SOURCE_REV={}",
        revision.as_deref().unwrap_or("Unknown")
    );
    println!(
        "cargo:rustc-env=PERIHELION_CHANNEL={}",
        build_source::channel(
            env::var("GITHUB_ACTIONS").as_deref() == Ok("true"),
            env::var("GITHUB_WORKFLOW").ok().as_deref(),
            env::var("GITHUB_REF_TYPE").ok().as_deref(),
        )
    );
    println!("cargo:rerun-if-changed=src/preview_view/native/mac.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/preview_view/native/mac.m")
            .flag("-fobjc-arc")
            .compile("perihelion_local_preview");
        println!("cargo:rerun-if-changed=src/voice/mac.m");
        cc::Build::new()
            .file("src/voice/mac.m")
            .flag("-fobjc-arc")
            .compile("perihelion_voice");
        for framework in [
            "AppKit",
            "AVKit",
            "AVFoundation",
            "AVFAudio",
            "CoreGraphics",
            "ImageIO",
            "CoreMedia",
            "PDFKit",
            "Speech",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
