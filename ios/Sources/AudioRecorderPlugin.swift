import AVFoundation
import AudioRecorderCore
import SwiftRs
import Tauri
import UIKit
import WebKit

class RecordingConfig: Decodable {
    let outputPath: String
    let quality: String?
    let maxDuration: Int?
    let progressInterval: Int?
}

/// All state lives on the main queue.
///
/// `AVAudioRecorder` delivers its delegate callbacks on the thread that started
/// it, and Tauri dispatches commands on a GCD queue with no run loop. Hopping to
/// the main queue gets those callbacks delivered and keeps commands, callbacks
/// and session interruptions from racing each other.
class AudioRecorderPlugin: Plugin, AVAudioRecorderDelegate {
    private var audioRecorder: AVAudioRecorder?
    private var isPaused = false
    private var currentSampleRate: Int = 44100
    private var currentChannels: Int = 1
    private var maxDuration: TimeInterval = 0
    private var maxDurationTimer: DispatchSourceTimer?
    private var progressTimer: DispatchSourceTimer?
    private var pausedByInterruption = false

    /// Outcome of a recording that ended on its own, still owed to the next
    /// `stopRecording()`.
    private var uncollected: ((Invoke) -> Void)?

    private static let minProgressInterval = 50

    private var isRecording: Bool { audioRecorder != nil }

    override init() {
        super.init()
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleAudioSessionInterruption),
            name: AVAudioSession.interruptionNotification,
            object: AVAudioSession.sharedInstance()
        )
    }

    private func onMain(_ body: @escaping () -> Void) {
        DispatchQueue.main.async(execute: body)
    }

    // MARK: - Events

    private func statusObject() -> JSObject {
        let state: String
        if !isRecording {
            state = "idle"
        } else if isPaused {
            state = "paused"
        } else {
            state = "recording"
        }
        return [
            "state": state,
            "durationMs": elapsedMs(),
            "outputPath": audioRecorder?.url.path ?? NSNull(),
        ]
    }

    private func emitStateChange() {
        trigger("stateChange", data: statusObject())
    }

    /// `currentTime` already leaves out the time spent paused.
    private func elapsedMs() -> Int {
        Int(((audioRecorder?.currentTime ?? 0) * 1000).rounded())
    }

    // MARK: - Start

    @objc public func startRecording(_ invoke: Invoke) throws {
        let config = try invoke.parseArgs(RecordingConfig.self)

        // Prompts if the user was never asked, and answers right away if not.
        AVAudioSession.sharedInstance().requestRecordPermission { [weak self] granted in
            self?.onMain {
                guard granted else {
                    invoke.reject(
                        "Microphone permission denied. Please enable it in Settings.",
                        code: ErrorCodes.permissionDenied)
                    return
                }
                self?.start(config, invoke)
            }
        }
    }

    private func start(_ config: RecordingConfig, _ invoke: Invoke) {
        guard !isRecording else {
            invoke.reject("Already recording", code: ErrorCodes.alreadyRecording)
            return
        }

        let sampleRate = AudioQualityPreset.sampleRate(config.quality)
        let channels = AudioQualityPreset.channels(config.quality)

        do {
            let fileUrl = try outputUrl(for: config.outputPath)
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(
                .playAndRecord, mode: .default, options: [.defaultToSpeaker, .allowBluetooth])
            try session.setActive(true)

            let recorder = try AVAudioRecorder(
                url: fileUrl,
                settings: [
                    AVFormatIDKey: Int(kAudioFormatMPEG4AAC),
                    AVSampleRateKey: sampleRate,
                    AVNumberOfChannelsKey: channels,
                    AVEncoderAudioQualityKey: AVAudioQuality.high.rawValue,
                    AVEncoderBitRateKey: AudioQualityPreset.bitRate(config.quality),
                ])
            recorder.delegate = self
            recorder.isMeteringEnabled = true

            // Returns false, without throwing, when the session is unavailable.
            guard recorder.record() else {
                recorder.deleteRecording()
                throw RecorderFailure("the audio session is unavailable")
            }

            audioRecorder = recorder
            currentSampleRate = sampleRate
            currentChannels = channels
            maxDuration = TimeInterval(config.maxDuration ?? 0)
            uncollected = nil
            armMaxDuration()
            startProgressTimer(config.progressInterval ?? 0)

            NSLog("[AudioRecorder] Recording to \(fileUrl.path) (\(sampleRate)Hz, \(channels) ch)")
            emitStateChange()
            invoke.resolve()
        } catch {
            cleanup()
            invoke.reject(
                "Failed to start recording: \(error.localizedDescription)",
                code: ErrorCodes.recordingError)
        }
    }

    /// Always the caches directory: an app-supplied directory is not
    /// necessarily writable from the sandbox, and the real path is reported
    /// back in the result either way.
    private func outputUrl(for outputPath: String) throws -> URL {
        let cacheDir = try FileManager.default.url(
            for: .cachesDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let timestamp = Int(Date().timeIntervalSince1970 * 1000)
        let baseName = OutputNaming.baseName(outputPath, timestampMs: timestamp)
        return cacheDir.appendingPathComponent("\(baseName).m4a")
    }

    // MARK: - Timers

    /// Schedules the auto-stop for whatever is left of `maxDuration`.
    ///
    /// Not `record(forDuration:)`: its limit counts from the start of the file,
    /// and a pause in between makes it cut the recording short.
    private func armMaxDuration() {
        guard maxDuration > 0 else { return }
        let remaining = max(0, maxDuration - (audioRecorder?.currentTime ?? 0))
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now() + remaining)
        timer.setEventHandler { [weak self] in self?.endOnItsOwn() }
        timer.resume()
        maxDurationTimer = timer
    }

    private func startProgressTimer(_ requestedInterval: Int) {
        guard requestedInterval > 0 else { return }
        let interval = DispatchTimeInterval.milliseconds(
            max(requestedInterval, Self.minProgressInterval))
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now() + interval, repeating: interval)
        timer.setEventHandler { [weak self] in self?.emitProgress() }
        timer.resume()
        progressTimer = timer
    }

    private func emitProgress() {
        guard let recorder = audioRecorder else { return }
        var peak = 0.0
        if !isPaused {
            recorder.updateMeters()
            peak = LevelMeter.linearPeak(decibels: recorder.peakPower(forChannel: 0))
        }
        trigger("progress", data: ["durationMs": elapsedMs(), "peak": peak])
    }

    // MARK: - Stop

    @objc public func stopRecording(_ invoke: Invoke) throws {
        onMain { [self] in
            guard isRecording else {
                if let settle = uncollected {
                    uncollected = nil
                    settle(invoke)
                } else {
                    invoke.reject("Not recording", code: ErrorCodes.notRecording)
                }
                return
            }

            let result = finishFile()
            trigger("finished", data: result)
            invoke.resolve(result.mapValues { $0 as Any? })
        }
    }

    /// Stops the recorder, returns to idle and describes the finished file.
    private func finishFile() -> JSObject {
        let elapsed = elapsedMs()
        let url = audioRecorder?.url
        audioRecorder?.stop()
        cleanup()
        emitStateChange()

        let attributes = url.flatMap { try? FileManager.default.attributesOfItem(atPath: $0.path) }
        // The file is the authority: the clock also counts the moments the
        // hardware takes to start again after a pause.
        let durationMs = url.flatMap(Self.durationMs) ?? elapsed
        NSLog("[AudioRecorder] Stopped recording: \(url?.path ?? "") (\(durationMs)ms)")
        return [
            "filePath": url?.path ?? "",
            "durationMs": durationMs,
            "fileSize": (attributes?[.size] as? Int) ?? 0,
            "sampleRate": currentSampleRate,
            "channels": currentChannels,
        ]
    }

    private static func durationMs(of url: URL) -> Int? {
        guard let file = try? AVAudioFile(forReading: url) else { return nil }
        return Int((Double(file.length) / file.fileFormat.sampleRate * 1000).rounded())
    }

    /// Ends a recording nobody called `stopRecording()` on: `maxDuration` was
    /// reached, or capture broke down with `failure`.
    private func endOnItsOwn(failure: String? = nil) {
        let result = finishFile()
        guard let failure = failure else {
            uncollected = { $0.resolve(result.mapValues { $0 as Any? }) }
            trigger("finished", data: result)
            return
        }

        let message = "Recording incomplete: \(failure)"
        NSLog("[AudioRecorder] \(message)")
        uncollected = { $0.reject(message, code: ErrorCodes.captureFailed) }
        trigger("error", data: ["code": ErrorCodes.captureFailed, "message": message])
    }

    /// Also called for a manual stop, but by then the recorder has been let go.
    func audioRecorderDidFinishRecording(_ recorder: AVAudioRecorder, successfully flag: Bool) {
        onMain { [self] in
            guard recorder === audioRecorder else { return }
            endOnItsOwn(failure: flag ? nil : "the file could not be written")
        }
    }

    func audioRecorderEncodeErrorDidOccur(_ recorder: AVAudioRecorder, error: Error?) {
        onMain { [self] in
            guard recorder === audioRecorder else { return }
            endOnItsOwn(failure: error?.localizedDescription ?? "unknown encoder failure")
        }
    }

    // MARK: - Pause / resume

    /// Idempotent, like the desktop implementation.
    @objc public func pauseRecording(_ invoke: Invoke) throws {
        onMain { [self] in
            guard isRecording else {
                invoke.reject("Not recording", code: ErrorCodes.notRecording)
                return
            }
            // The user's own pause outranks the one an interruption made.
            pausedByInterruption = false
            pause()
            invoke.resolve()
        }
    }

    @objc public func resumeRecording(_ invoke: Invoke) throws {
        onMain { [self] in
            guard isRecording else {
                invoke.reject("Not recording", code: ErrorCodes.notRecording)
                return
            }
            guard resume() else {
                invoke.reject(
                    "Failed to resume: the audio session is unavailable",
                    code: ErrorCodes.recordingError)
                return
            }
            invoke.resolve()
        }
    }

    private func pause() {
        guard !isPaused else { return }
        audioRecorder?.pause()
        isPaused = true
        maxDurationTimer?.cancel()
        emitStateChange()
    }

    private func resume() -> Bool {
        guard let recorder = audioRecorder, isPaused else { return true }

        // An interruption leaves the session inactive.
        try? AVAudioSession.sharedInstance().setActive(true)
        guard recorder.record() else { return false }
        isPaused = false
        pausedByInterruption = false
        armMaxDuration()
        emitStateChange()
        return true
    }

    /// Phone calls, Siri, alarms: pauses the recording, and resumes it once
    /// the system says that is appropriate.
    @objc private func handleAudioSessionInterruption(notification: Notification) {
        guard let typeValue = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
            let type = AVAudioSession.InterruptionType(rawValue: typeValue)
        else { return }
        let optionsValue = notification.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt
        let options = AVAudioSession.InterruptionOptions(rawValue: optionsValue ?? 0)

        onMain { [self] in
            guard isRecording else { return }
            if type == .began, !isPaused {
                pausedByInterruption = true
                pause()
            } else if type == .ended, pausedByInterruption, options.contains(.shouldResume),
                !resume()
            {
                // Still paused, so the app can retry with `resumeRecording()`.
                trigger(
                    "error",
                    data: [
                        "code": ErrorCodes.recordingError,
                        "message": "Recording could not resume after an interruption",
                    ])
            }
        }
    }

    // MARK: - Status / devices / permission

    @objc public func getStatus(_ invoke: Invoke) throws {
        onMain { [self] in
            invoke.resolve(statusObject().mapValues { $0 as Any? })
        }
    }

    @objc public func getDevices(_ invoke: Invoke) throws {
        let session = AVAudioSession.sharedInstance()
        let active = session.currentRoute.inputs.first
        // Every microphone the session could switch to, not just the routed one.
        let inputs = session.availableInputs ?? active.map { [$0] } ?? []

        var devices: [JSObject] = inputs.map { input in
            [
                "id": input.uid,
                "name": input.portName,
                "isDefault": input.uid == (active ?? inputs.first)?.uid,
            ]
        }
        if devices.isEmpty {
            devices = [["id": "default", "name": "Default Microphone", "isDefault": true]]
        }
        invoke.resolve(["devices": devices])
    }

    @objc public func checkPermission(_ invoke: Invoke) throws {
        resolvePermission(invoke)
    }

    @objc public func requestPermission(_ invoke: Invoke) throws {
        AVAudioSession.sharedInstance().requestRecordPermission { [weak self] _ in
            self?.onMain { self?.resolvePermission(invoke) }
        }
    }

    private func resolvePermission(_ invoke: Invoke) {
        let permission = AVAudioSession.sharedInstance().recordPermission
        invoke.resolve([
            "granted": permission == .granted,
            // iOS shows its prompt only once.
            "canRequest": permission == .undetermined,
        ])
    }

    // MARK: - Teardown

    private func cleanup() {
        maxDurationTimer?.cancel()
        maxDurationTimer = nil
        progressTimer?.cancel()
        progressTimer = nil
        audioRecorder = nil
        isPaused = false
        pausedByInterruption = false
        do {
            try AVAudioSession.sharedInstance().setActive(
                false, options: .notifyOthersOnDeactivation)
        } catch {
            NSLog(
                "[AudioRecorder] Failed to deactivate audio session: \(error.localizedDescription)")
        }
    }
}

private struct RecorderFailure: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

@_cdecl("init_plugin_audio_recorder")
public func initPlugin() -> Plugin {
    return AudioRecorderPlugin()
}
