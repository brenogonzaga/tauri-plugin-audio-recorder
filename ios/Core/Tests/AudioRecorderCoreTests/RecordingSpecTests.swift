import XCTest

@testable import AudioRecorderCore

final class AudioQualityPresetTests: XCTestCase {
    func testMapsEachDocumentedPreset() {
        XCTAssertEqual(AudioQualityPreset.sampleRate("low"), 16000)
        XCTAssertEqual(AudioQualityPreset.sampleRate("medium"), 44100)
        XCTAssertEqual(AudioQualityPreset.sampleRate("high"), 48000)

        XCTAssertEqual(AudioQualityPreset.channels("low"), 1)
        XCTAssertEqual(AudioQualityPreset.channels("medium"), 1)
        XCTAssertEqual(AudioQualityPreset.channels("high"), 2)
    }

    func testUnknownOrMissingQualityFallsBackToMedium() {
        XCTAssertEqual(AudioQualityPreset.sampleRate(nil), 44100)
        XCTAssertEqual(AudioQualityPreset.sampleRate("studio"), 44100)
        XCTAssertEqual(AudioQualityPreset.channels(nil), 1)
    }

    func testQualityIsCaseInsensitive() {
        XCTAssertEqual(AudioQualityPreset.sampleRate("HIGH"), 48000)
        XCTAssertEqual(AudioQualityPreset.channels("High"), 2)
    }
}

final class OutputNamingTests: XCTestCase {
    func testKeepsTheLastSegmentAndDropsTheDirectory() {
        XCTAssertEqual(OutputNaming.baseName("/Documents/recordings/note", timestampMs: 7), "note")
        XCTAssertEqual(OutputNaming.baseName("recordings/note.m4a", timestampMs: 7), "note")
    }

    func testStripsOnlyATrailingExtension() {
        XCTAssertEqual(OutputNaming.baseName("interview.wav", timestampMs: 7), "interview")
        XCTAssertEqual(OutputNaming.baseName("interview.m4a", timestampMs: 7), "interview")
        // The old implementation replaced ".wav" wherever it appeared, so
        // "meeting.wave" became "meetinge" and could collide with another file.
        XCTAssertEqual(OutputNaming.baseName("meeting.wave", timestampMs: 7), "meeting")
        XCTAssertEqual(OutputNaming.baseName("take.wav.part1", timestampMs: 7), "take.wav")
    }

    func testNamesWithoutAnExtensionSurviveIntact() {
        XCTAssertEqual(OutputNaming.baseName("2026-08-24", timestampMs: 7), "2026-08-24")
    }

    func testEmptyOrDirectoryOnlyPathsGetATimestamp() {
        XCTAssertEqual(OutputNaming.baseName("", timestampMs: 1234), "recording_1234")
        XCTAssertEqual(OutputNaming.baseName(nil, timestampMs: 1234), "recording_1234")
        XCTAssertEqual(OutputNaming.baseName("   ", timestampMs: 1234), "recording_1234")
    }

    func testTwoDifferentInputsNeverCollapseToOneFile() {
        XCTAssertNotEqual(
            OutputNaming.baseName("meeting.wave", timestampMs: 7),
            OutputNaming.baseName("meetinge", timestampMs: 7)
        )
    }
}

final class RecordingClockTests: XCTestCase {
    private let start = Date(timeIntervalSince1970: 1000)

    func testARunningRecordingCountsWallClockTime() {
        let now = start.addingTimeInterval(5)
        XCTAssertEqual(
            RecordingClock.elapsedMs(startedAt: start, now: now, pausedTotal: 0, pausedAt: nil),
            5000
        )
    }

    func testPausedTimeIsExcluded() {
        let now = start.addingTimeInterval(20)
        XCTAssertEqual(
            RecordingClock.elapsedMs(startedAt: start, now: now, pausedTotal: 10, pausedAt: nil),
            10_000
        )
    }

    func testARecordingPausedRightNowFreezesAtThePause() {
        let pausedAt = start.addingTimeInterval(5)
        let now = start.addingTimeInterval(30)
        XCTAssertEqual(
            RecordingClock.elapsedMs(
                startedAt: start, now: now, pausedTotal: 0, pausedAt: pausedAt),
            5000
        )
    }

    func testNeverReportsANegativeDuration() {
        let now = start.addingTimeInterval(-5)
        XCTAssertEqual(
            RecordingClock.elapsedMs(startedAt: start, now: now, pausedTotal: 0, pausedAt: nil),
            0
        )
    }
}

final class LevelMeterTests: XCTestCase {
    func testSilenceIsZero() {
        XCTAssertEqual(LevelMeter.linearPeak(decibels: -160), 0)
        XCTAssertEqual(LevelMeter.linearPeak(decibels: -200), 0)
    }

    func testFullScaleIsOne() {
        XCTAssertEqual(LevelMeter.linearPeak(decibels: 0), 1)
        // Some devices report slightly above 0 dBFS on a clipped input.
        XCTAssertEqual(LevelMeter.linearPeak(decibels: 1.5), 1)
    }

    func testHalfScaleIsAboutMinusSixDecibels() {
        XCTAssertEqual(LevelMeter.linearPeak(decibels: -6), 0.501, accuracy: 0.005)
    }

    func testNonFiniteReadingsAreTreatedAsSilence() {
        XCTAssertEqual(LevelMeter.linearPeak(decibels: .nan), 0)
        XCTAssertEqual(LevelMeter.linearPeak(decibels: -.infinity), 0)
    }
}
