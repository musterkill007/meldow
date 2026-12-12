fn main() {
    println!("cargo:rerun-if-changed=native/capture.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("native/capture.m")
        .flag("-fobjc-arc")
        .flag("-std=c11")
        .flag("-mmacosx-version-min=14.2")
        .warnings(true)
        .compile("oink_video_capture");
    for framework in [
        "Foundation",
        "AppKit",
        "ApplicationServices",
        "ScreenCaptureKit",
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "CoreGraphics",
        "IOKit",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
