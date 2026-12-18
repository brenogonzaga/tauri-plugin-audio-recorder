package com.audio_recorder

/** Encoder settings behind each documented quality preset. */
object AudioQualityPreset {
    fun sampleRate(quality: String?): Int = when (quality?.lowercase()) {
        "low" -> 16000
        "high" -> 48000
        else -> 44100
    }

    fun channels(quality: String?): Int = when (quality?.lowercase()) {
        "high" -> 2
        else -> 1
    }

    /** Kept within what AAC allows at each sample rate: 16 kHz mono tops out at 48 kbps. */
    fun bitRate(quality: String?): Int = when (quality?.lowercase()) {
        "low" -> 32_000
        else -> 128_000
    }
}

/** Derives the on-disk file name from the caller's `outputPath`. */
object OutputNaming {
    /**
     * The base name (no directory, no extension) for a recording.
     *
     * Only the last path segment is used: the file always lands in the app's
     * cache directory, so a caller-supplied directory would be a lie. The
     * extension is stripped from the end only — a name like `notes.wave` must
     * not lose the `w` in the middle of a word.
     */
    fun baseName(outputPath: String?, timestampMs: Long): String {
        val lastSegment = outputPath
            ?.substringAfterLast('/')
            ?.substringAfterLast('\\')
            ?.trim()
            .orEmpty()

        if (lastSegment.isEmpty()) {
            return "recording_$timestampMs"
        }

        // `substringBeforeLast` keeps dotfiles and names with no extension
        // intact, and only ever removes a real trailing extension.
        val withoutExtension = lastSegment.substringBeforeLast('.', lastSegment)
        return withoutExtension.ifEmpty { lastSegment }
    }
}

/** Elapsed audio time, which excludes however long the recording was paused. */
object RecordingClock {
    /**
     * @param startedAt when `start()` was called
     * @param now current time, or the moment recording stopped
     * @param pausedTotal time already accumulated across completed pauses
     * @param pausedAt when the current pause started, or null if running
     */
    fun elapsedMs(startedAt: Long, now: Long, pausedTotal: Long, pausedAt: Long?): Long {
        val end = pausedAt ?: now
        return (end - startedAt - pausedTotal).coerceAtLeast(0L)
    }
}

/**
 * Error codes shared with the desktop implementation, so a single `catch`
 * in the frontend can match on `code` regardless of platform.
 */
object ErrorCodes {
    const val PERMISSION_DENIED = "PERMISSION_DENIED"
    const val NOT_RECORDING = "NOT_RECORDING"
    const val ALREADY_RECORDING = "ALREADY_RECORDING"
    const val RECORDING_ERROR = "RECORDING_ERROR"
    const val CAPTURE_FAILED = "CAPTURE_FAILED"
    const val NOT_SUPPORTED = "NOT_SUPPORTED"
}
