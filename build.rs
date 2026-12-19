const COMMANDS: &[&str] = &[
    "start_recording",
    "stop_recording",
    "pause_recording",
    "resume_recording",
    "get_status",
    "get_devices",
    "get_channels",
    "check_permission",
    "request_permission",
    "register_listener",
    "remove_listener",
];

fn main() {
    // `AVCaptureDevice`, used to read and request microphone permission.
    // A system framework, always present, and only linked where it exists.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=framework=AVFoundation");
    }

    // Tauri uses version 6 of the Windows common controls, which an app asks for in
    // the manifest that tauri-build gives it. Without one, the tests do not start.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .ios_path("ios")
        .build();
}
