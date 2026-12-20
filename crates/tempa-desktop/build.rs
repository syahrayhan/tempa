fn main() {
    println!("cargo:rerun-if-changed=src/preview_view/native/mac.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/preview_view/native/mac.m")
            .flag("-fobjc-arc")
            .compile("tempa_local_preview");
        for framework in [
            "AppKit",
            "AVKit",
            "AVFoundation",
            "CoreGraphics",
            "ImageIO",
            "CoreMedia",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
