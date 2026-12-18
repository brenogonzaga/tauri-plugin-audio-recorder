package com.audio_recorder

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * Exercises the recorder's decision-making directly. These run on the JVM,
 * so they cover the logic that used to be reachable only on a device.
 */
class AudioQualityPresetTest {
    @Test
    fun maps_each_documented_preset() {
        assertEquals(16000, AudioQualityPreset.sampleRate("low"))
        assertEquals(44100, AudioQualityPreset.sampleRate("medium"))
        assertEquals(48000, AudioQualityPreset.sampleRate("high"))

        assertEquals(1, AudioQualityPreset.channels("low"))
        assertEquals(1, AudioQualityPreset.channels("medium"))
        assertEquals(2, AudioQualityPreset.channels("high"))
    }

    @Test
    fun unknown_or_missing_quality_falls_back_to_medium() {
        assertEquals(44100, AudioQualityPreset.sampleRate(null))
        assertEquals(44100, AudioQualityPreset.sampleRate("studio"))
        assertEquals(1, AudioQualityPreset.channels(null))
    }

    @Test
    fun quality_is_case_insensitive() {
        assertEquals(48000, AudioQualityPreset.sampleRate("HIGH"))
        assertEquals(2, AudioQualityPreset.channels("High"))
    }

    @Test
    fun bit_rate_fits_the_sample_rate() {
        assertEquals(32_000, AudioQualityPreset.bitRate("low"))
        assertEquals(128_000, AudioQualityPreset.bitRate("medium"))
        assertEquals(128_000, AudioQualityPreset.bitRate("high"))
    }
}

class OutputNamingTest {
    @Test
    fun keeps_the_last_segment_and_drops_the_directory() {
        assertEquals("note", OutputNaming.baseName("/sdcard/recordings/note", 7))
        assertEquals("note", OutputNaming.baseName("recordings/note.m4a", 7))
    }

    @Test
    fun strips_only_a_trailing_extension() {
        assertEquals("interview", OutputNaming.baseName("interview.wav", 7))
        assertEquals("interview", OutputNaming.baseName("interview.m4a", 7))
        // The old implementation removed ".wav" wherever it appeared, so
        // "meeting.wave" became "meetinge" and could collide with another file.
        assertEquals("meeting", OutputNaming.baseName("meeting.wave", 7))
        assertEquals("take.wav", OutputNaming.baseName("take.wav.part1", 7))
    }

    @Test
    fun names_without_an_extension_survive_intact() {
        assertEquals("2026-08-24", OutputNaming.baseName("2026-08-24", 7))
    }

    @Test
    fun empty_or_directory_only_paths_get_a_timestamp() {
        assertEquals("recording_1234", OutputNaming.baseName("", 1234))
        assertEquals("recording_1234", OutputNaming.baseName(null, 1234))
        assertEquals("recording_1234", OutputNaming.baseName("/sdcard/recordings/", 1234))
    }

    @Test
    fun two_different_inputs_never_collapse_to_one_file() {
        val first = OutputNaming.baseName("meeting.wave", 7)
        val second = OutputNaming.baseName("meetinge", 7)
        assert(first != second) { "distinct outputPaths must not share a file name" }
    }
}

class RecordingClockTest {
    @Test
    fun a_running_recording_counts_wall_clock_time() {
        assertEquals(5_000, RecordingClock.elapsedMs(1_000, 6_000, 0, null))
    }

    @Test
    fun paused_time_is_excluded() {
        // Started at 0, paused for 10s already, now at 20s.
        assertEquals(10_000, RecordingClock.elapsedMs(0, 20_000, 10_000, null))
    }

    @Test
    fun a_recording_paused_right_now_freezes_at_the_pause() {
        // Paused at 5s, and it is now 30s: the audio is still 5s long.
        assertEquals(5_000, RecordingClock.elapsedMs(0, 30_000, 0, 5_000))
    }

    @Test
    fun never_reports_a_negative_duration() {
        // A backwards clock adjustment must not produce a negative length.
        assertEquals(0, RecordingClock.elapsedMs(10_000, 5_000, 0, null))
    }
}
