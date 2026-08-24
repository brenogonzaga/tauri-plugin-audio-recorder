import Foundation

/// Sample rate and channel count behind each documented quality preset.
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

/// Elapsed audio time, which excludes however long the recording was paused.
public enum RecordingClock {
    /// - Parameters:
    ///   - startedAt: when `record()` was called
    ///   - now: the current time, or the moment recording stopped
    ///   - pausedTotal: time already accumulated across completed pauses
    ///   - pausedAt: when the current pause started, or nil while running
    public static func elapsed(
        startedAt: Date,
        now: Date,
        pausedTotal: TimeInterval,
        pausedAt: Date?
    ) -> TimeInterval {
        let end = pausedAt ?? now
        return max(0, end.timeIntervalSince(startedAt) - pausedTotal)
    }

    public static func elapsedMs(
        startedAt: Date,
        now: Date,
        pausedTotal: TimeInterval,
        pausedAt: Date?
    ) -> Int {
        Int(
            (elapsed(startedAt: startedAt, now: now, pausedTotal: pausedTotal, pausedAt: pausedAt)
                * 1000).rounded()
        )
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
