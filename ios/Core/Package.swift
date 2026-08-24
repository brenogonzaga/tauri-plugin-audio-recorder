// swift-tools-version:5.3
import PackageDescription

/// Framework-free half of the plugin: the decisions that do not need
/// AVFoundation, split out so they can be unit-tested with `swift test`
/// instead of only on a device.
let package = Package(
    name: "AudioRecorderCore",
    platforms: [
        .macOS(.v10_13),
        .iOS(.v13),
    ],
    products: [
        .library(name: "AudioRecorderCore", targets: ["AudioRecorderCore"])
    ],
    targets: [
        .target(name: "AudioRecorderCore", path: "Sources/AudioRecorderCore"),
        .testTarget(
            name: "AudioRecorderCoreTests",
            dependencies: ["AudioRecorderCore"],
            path: "Tests/AudioRecorderCoreTests"
        ),
    ]
)
