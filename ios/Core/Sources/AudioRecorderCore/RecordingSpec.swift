import Foundation

/// Encoder settings behind each documented quality preset.
public enum AudioQualityPreset {
    public static func sampleRate(_ quality: String?) -> Int {
        switch quality?.lowercased() {
        case "low": return 16000
        case "high": return 48000
        default: return 44100
        }
    }

    public static func channels(_ quality: String?) -> Int {
        quality?.lowercased() == "high" ? 2 : 1
    }

    /// The AAC encoder refuses to start when the bit rate does not fit the
    /// sample rate: 16 kHz mono tops out at 48 kbps.
    public static func bitRate(_ quality: String?) -> Int {
        quality?.lowercased() == "low" ? 32_000 : 128_000
    }
}

/// Derives the on-disk file name from the caller's `outputPath`.
public enum OutputNaming {
    /// The base name (no directory, no extension) for a recording.
    ///
    /// Only the last path segment is used: the file always lands in the app's
    /// caches directory, so honoring a caller-supplied directory would be a
    /// lie. The extension is removed from the end only — a name like
    /// `notes.wave` must not lose the `w` in the middle of a word, which is
    /// what a plain substring replacement did.
    public static func baseName(_ outputPath: String?, timestampMs: Int) -> String {
        let trimmed = (outputPath ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return "recording_\(timestampMs)"
        }

        let lastSegment = URL(fileURLWithPath: trimmed).lastPathComponent
        guard !lastSegment.isEmpty, lastSegment != "/" else {
            return "recording_\(timestampMs)"
        }

        let withoutExtension = (lastSegment as NSString).deletingPathExtension
        return withoutExtension.isEmpty ? lastSegment : withoutExtension
    }
}

/// Converts the metering value AVFoundation reports into the `0...1` peak the
/// plugin's `progress` event is documented to carry.
public enum LevelMeter {
    /// AVFoundation reports full silence as -160 dB.
    public static let silenceDecibels: Float = -160

    public static func linearPeak(decibels: Float) -> Double {
        guard decibels.isFinite, decibels > silenceDecibels else { return 0 }
        if decibels >= 0 { return 1 }
        return min(1, max(0, Double(pow(10, decibels / 20))))
    }
}

/// Error codes shared with the desktop implementation, so a single `catch` in
/// the frontend can match on `code` regardless of platform.
public enum ErrorCodes {
    public static let permissionDenied = "PERMISSION_DENIED"
    public static let notRecording = "NOT_RECORDING"
    public static let alreadyRecording = "ALREADY_RECORDING"
    public static let recordingError = "RECORDING_ERROR"
    public static let captureFailed = "CAPTURE_FAILED"
    public static let notSupported = "NOT_SUPPORTED"
}
