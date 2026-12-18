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

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .ios_path("ios")
        .build();
}
