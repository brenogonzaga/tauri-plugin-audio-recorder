import AVFoundation
import AudioRecorderCore
import SwiftRs
import Tauri
import UIKit
import WebKit

class RecordingConfig: Decodable {
    let outputPath: String
    let format: String?
    let quality: String?
    let maxDuration: Int?
    let progressInterval: Int?
}

class AudioRecorderPlugin: Plugin, AVAudioRecorderDelegate {
    private let lock = NSRecursiveLock()

    private var audioRecorder: AVAudioRecorder?
    private var recordingStartTime: Date?
    private var pausedDuration: TimeInterval = 0
    private var pauseStartTime: Date?
    private var isRecording: Bool = false
    private var currentFilePath: String?
    private var currentSampleRate: Int = 44100
    private var currentChannels: Int = 1
    private var maxDuration: TimeInterval = 0
    private var progressTimer: DispatchSourceTimer?
    private var wasRecordingBeforeInterruption: Bool = false

    /// Result of a recording that stopped on its own (`maxDuration`), kept for
    /// the next `stopRecording()` so the file is never orphaned.
    private var pendingResult: JSObject?

    private static let minProgressInterval = 50

    override init() {
        super.init()
        setupInterruptionHandling()
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    // MARK: - Threading

    /// Runs AVFoundation work on the main queue.
    ///
    /// `AVAudioRecorder` delivers its delegate callbacks — including the one
    /// that ends a `maxDuration` recording — on the thread that started it.
    /// Tauri dispatches commands on a GCD queue with no run loop, so anything
    /// started there would never be called back. The main thread always has
    /// one.
    private func onMain(_ body: @escaping () -> Void) {
        if Thread.isMainThread {
            body()
        } else {
            DispatchQueue.main.async(execute: body)
        }
    }

    private func withLock<T>(_ body: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body()
    }

    // MARK: - Interruptions

    private func setupInterruptionHandling() {
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleAudioSessionInterruption),
            name: AVAudioSession.interruptionNotification,
            object: AVAudioSession.sharedInstance()
        )

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(handleAudioRouteChange),
            name: AVAudioSession.routeChangeNotification,
            object: AVAudioSession.sharedInstance()
        )
    }

    /// Handles audio interruptions such as phone calls, Siri activation, etc.
    @objc private func handleAudioSessionInterruption(notification: Notification) {
        guard let userInfo = notification.userInfo,
            let typeValue = userInfo[AVAudioSessionInterruptionTypeKey] as? UInt,
            let type = AVAudioSession.InterruptionType(rawValue: typeValue)
        else {
            return
        }

        switch type {
        case .began:
            withLock {
                guard isRecording, pauseStartTime == nil else { return }
                wasRecordingBeforeInterruption = true
                audioRecorder?.pause()
                pauseStartTime = Date()
                NSLog("[AudioRecorder] Recording paused by an interruption")
            }
            emitStateChange()

        case .ended:
            guard let optionsValue = userInfo[AVAudioSessionInterruptionOptionKey] as? UInt else {
                return
            }
            let options = AVAudioSession.InterruptionOptions(rawValue: optionsValue)
            guard options.contains(.shouldResume) else {
                withLock { wasRecordingBeforeInterruption = false }
                return
            }

            var resumed = false
            withLock {
                guard wasRecordingBeforeInterruption, isRecording else { return }
                do {
                    try AVAudioSession.sharedInstance().setActive(
                        true, options: .notifyOthersOnDeactivation)
                    resumed = resumeLocked()
                } catch {
                    NSLog(
                        "[AudioRecorder] Failed to resume after interruption: \(error.localizedDescription)"
                    )
                }
                wasRecordingBeforeInterruption = false
            }
            if resumed {
                emitStateChange()
            } else {
                emitError(
                    ErrorCodes.captureFailed,
                    "Recording could not resume after an interruption")
            }

        @unknown default:
            break
        }
    }

    /// Handles audio route changes (headphones plugged/unplugged, Bluetooth, etc.)
    @objc private func handleAudioRouteChange(notification: Notification) {
        guard let userInfo = notification.userInfo,
            let reasonValue = userInfo[AVAudioSessionRouteChangeReasonKey] as? UInt,
            let reason = AVAudioSession.RouteChangeReason(rawValue: reasonValue)
        else {
            return
        }

        if reason == .oldDeviceUnavailable {
            NSLog("[AudioRecorder] Input device disconnected mid-recording")
        }
    }

    // MARK: - Events

    /// Caller must hold the lock.
    private func statusLocked() -> JSObject {
        let state: String
        if !isRecording {
            state = "idle"
        } else if pauseStartTime != nil {
            state = "paused"
        } else {
            state = "recording"
        }

        return [
            "state": state,
            "durationMs": isRecording ? elapsedMsLocked() : 0,
            "outputPath": currentFilePath ?? NSNull(),
        ]
    }

    private func emitStateChange() {
        let status = withLock { statusLocked() }
        trigger("stateChange", data: status)
    }

    private func emitError(_ code: String, _ message: String) {
        NSLog("[AudioRecorder] \(code): \(message)")
        trigger("error", data: ["code": code, "message": message] as JSObject)
    }

    /// Caller must hold the lock.
    private func elapsedMsLocked() -> Int {
        guard let startedAt = recordingStartTime else { return 0 }
        return RecordingClock.elapsedMs(
            startedAt: startedAt,
            now: Date(),
            pausedTotal: pausedDuration,
            pausedAt: pauseStartTime
        )
    }

    // MARK: - startRecording

    @objc public func startRecording(_ invoke: Invoke) throws {
        let config = try invoke.parseArgs(RecordingConfig.self)

        if withLock({ isRecording }) {
            invoke.reject("Already recording", code: ErrorCodes.alreadyRecording)
            return
        }

        let permission = AVAudioSession.sharedInstance().recordPermission
        switch permission {
        case .granted:
            startRecordingWithConfig(config, invoke: invoke)

        case .denied:
            invoke.reject(
                "Microphone permission denied. Please enable it in Settings.",
                code: ErrorCodes.permissionDenied)

        case .undetermined:
            AVAudioSession.sharedInstance().requestRecordPermission { [weak self] granted in
                guard let self = self else { return }
                if granted {
                    self.startRecordingWithConfig(config, invoke: invoke)
                } else {
                    invoke.reject(
                        "Microphone permission not granted", code: ErrorCodes.permissionDenied)
                }
            }

        @unknown default:
            invoke.reject("Unknown microphone permission status", code: ErrorCodes.permissionDenied)
        }
    }

    private func startRecordingWithConfig(_ config: RecordingConfig, invoke: Invoke) {
        onMain { [weak self] in
            guard let self = self else { return }

            let sampleRate = AudioQualityPreset.sampleRate(config.quality)
            let channels = AudioQualityPreset.channels(config.quality)
            let timestamp = Int(Date().timeIntervalSince1970 * 1000)
            let baseName = OutputNaming.baseName(config.outputPath, timestampMs: timestamp)

            // Always the caches directory: an app-supplied directory is not
            // necessarily writable from the sandbox, and the real path is
            // reported back in the result either way.
            guard
                let cacheDir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)
                    .first
            else {
                invoke.reject(
                    "No caches directory available", code: ErrorCodes.recordingError)
                return
            }
            let fileUrl = cacheDir.appendingPathComponent("\(baseName).m4a")

            do {
                let session = AVAudioSession.sharedInstance()
                try session.setCategory(
                    .playAndRecord, mode: .default,
                    options: [.defaultToSpeaker, .allowBluetooth])
                try session.setActive(true, options: .notifyOthersOnDeactivation)

                let settings: [String: Any] = [
                    AVFormatIDKey: Int(kAudioFormatMPEG4AAC),
                    AVSampleRateKey: sampleRate,
                    AVNumberOfChannelsKey: channels,
                    AVEncoderAudioQualityKey: AVAudioQuality.high.rawValue,
                    AVEncoderBitRateKey: 128000,
                ]

                let recorder = try AVAudioRecorder(url: fileUrl, settings: settings)
                recorder.delegate = self
                recorder.isMeteringEnabled = true

                let limit = TimeInterval(max(0, config.maxDuration ?? 0))
                // `record()` returns false when the session is unavailable —
                // ignoring it used to leave the plugin "recording" nothing.
                let started = limit > 0 ? recorder.record(forDuration: limit) : recorder.record()
                guard started else {
                    self.deactivateSession()
                    invoke.reject(
                        "Failed to start recording: the audio session is unavailable",
                        code: ErrorCodes.recordingError)
                    return
                }

                self.withLock {
                    self.audioRecorder = recorder
                    self.currentFilePath = fileUrl.path
                    self.currentSampleRate = sampleRate
                    self.currentChannels = channels
                    self.maxDuration = limit
                    self.isRecording = true
                    self.pauseStartTime = nil
                    self.recordingStartTime = Date()
                    self.pausedDuration = 0
                    self.pendingResult = nil
                }

                self.startProgressTimer(config.progressInterval ?? 0)
                NSLog(
                    "[AudioRecorder] Recording to \(fileUrl.path) (\(sampleRate)Hz, \(channels) ch)"
                )
                self.emitStateChange()
                invoke.resolve()
            } catch {
                self.cleanup()
                invoke.reject(
                    "Failed to start recording: \(error.localizedDescription)",
                    code: ErrorCodes.recordingError)
            }
        }
    }

    // MARK: - Progress

    private func startProgressTimer(_ requestedInterval: Int) {
        guard requestedInterval > 0 else { return }
        let interval = max(requestedInterval, Self.minProgressInterval)

        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.main)
        timer.schedule(
            deadline: .now() + .milliseconds(interval),
            repeating: .milliseconds(interval)
        )
        timer.setEventHandler { [weak self] in self?.emitProgress() }
        withLock {
            progressTimer?.cancel()
            progressTimer = timer
        }
        timer.resume()
    }

    private func emitProgress() {
        let payload: JSObject? = withLock {
            guard isRecording, let recorder = audioRecorder else { return nil }
            let peak: Double
            if pauseStartTime != nil {
                peak = 0
            } else {
                recorder.updateMeters()
                peak = LevelMeter.linearPeak(decibels: recorder.peakPower(forChannel: 0))
            }
            return ["durationMs": elapsedMsLocked(), "peak": peak]
        }
        guard let payload = payload else { return }
        trigger("progress", data: payload)
    }

    // MARK: - stopRecording

    @objc public func stopRecording(_ invoke: Invoke) throws {
        onMain { [weak self] in
            guard let self = self else { return }

            let pending: JSObject? = self.withLock {
                guard !self.isRecording else { return nil }
                let result = self.pendingResult
                self.pendingResult = nil
                return result
            }

            if let pending = pending {
                // A `maxDuration` limit ended this recording already; its
                // result is still owed to the caller.
                invoke.resolve(pending.mapValues { $0 as Any? })
                return
            }

            guard self.withLock({ self.isRecording }) else {
                invoke.reject("Not recording", code: ErrorCodes.notRecording)
                return
            }

            self.audioRecorder?.stop()
            guard let result = self.finalize() else {
                invoke.reject("Failed to stop recording", code: ErrorCodes.captureFailed)
                return
            }

            self.trigger("finished", data: result)
            self.emitStateChange()
            invoke.resolve(result.mapValues { $0 as Any? })
        }
    }

    /// Collects the result of a stopped recording and resets state.
    /// Returns nil when there was nothing to finalize.
    private func finalize() -> JSObject? {
        let result: JSObject? = withLock {
            guard isRecording, let filePath = currentFilePath else { return nil }

            let durationMs = elapsedMsLocked()
            let attributes = try? FileManager.default.attributesOfItem(atPath: filePath)
            let fileSize = (attributes?[.size] as? Int) ?? 0
            if fileSize == 0 {
                NSLog("[AudioRecorder] Recording file is empty: \(filePath)")
            }

            let result: JSObject = [
                "filePath": filePath,
                "durationMs": durationMs,
                "fileSize": fileSize,
                "sampleRate": currentSampleRate,
                "channels": currentChannels,
            ]
            NSLog("[AudioRecorder] Stopped recording: \(filePath) (\(durationMs)ms)")
            return result
        }

        cleanup()
        return result
    }

    /// `record(forDuration:)` reached its limit, or the recorder stopped on
    /// its own. A manual stop finalizes first, so this becomes a no-op there.
    func audioRecorderDidFinishRecording(_ recorder: AVAudioRecorder, successfully flag: Bool) {
        guard withLock({ isRecording }) else { return }

        guard flag, let result = finalize() else {
            cleanup()
            emitStateChange()
            emitError(ErrorCodes.captureFailed, "The recording ended before it could be written")
            return
        }

        withLock { pendingResult = result }
        trigger("finished", data: result)
        emitStateChange()
    }

    func audioRecorderEncodeErrorDidOccur(_ recorder: AVAudioRecorder, error: Error?) {
        let message = error?.localizedDescription ?? "unknown encoder failure"
        cleanup()
        emitStateChange()
        emitError(ErrorCodes.captureFailed, "Recording failed: \(message)")
    }

    // MARK: - pause / resume

    @objc public func pauseRecording(_ invoke: Invoke) throws {
        onMain { [weak self] in
            guard let self = self else { return }

            var outcome: String? = nil
            self.withLock {
                guard self.isRecording else {
                    outcome = ErrorCodes.notRecording
                    return
                }
                // Idempotent, like the desktop implementation.
                guard self.pauseStartTime == nil else { return }
                self.audioRecorder?.pause()
                self.pauseStartTime = Date()
            }

            if let code = outcome {
                invoke.reject("Not recording", code: code)
                return
            }
            self.emitStateChange()
            invoke.resolve()
        }
    }

    @objc public func resumeRecording(_ invoke: Invoke) throws {
        onMain { [weak self] in
            guard let self = self else { return }

            var notRecording = false
            var resumed = true
            self.withLock {
                guard self.isRecording else {
                    notRecording = true
                    return
                }
                guard self.pauseStartTime != nil else { return }
                resumed = self.resumeLocked()
            }

            if notRecording {
                invoke.reject("Not recording", code: ErrorCodes.notRecording)
                return
            }
            guard resumed else {
                invoke.reject(
                    "Failed to resume: the audio session is unavailable",
                    code: ErrorCodes.recordingError)
                return
            }
            self.emitStateChange()
            invoke.resolve()
        }
    }

    /// Resumes a paused recording. Caller must hold the lock.
    ///
    /// Re-arms the remaining `maxDuration`: a plain `record()` would drop the
    /// limit set when the recording started.
    private func resumeLocked() -> Bool {
        guard let recorder = audioRecorder, let pausedAt = pauseStartTime else { return true }

        let started: Bool
        if maxDuration > 0 {
            let alreadyRecorded = TimeInterval(elapsedMsLocked()) / 1000
            let remaining = max(0.1, maxDuration - alreadyRecorded)
            started = recorder.record(forDuration: remaining)
        } else {
            started = recorder.record()
        }

        guard started else { return false }
        pausedDuration += Date().timeIntervalSince(pausedAt)
        pauseStartTime = nil
        return true
    }

    // MARK: - status / devices / permissions

    @objc public func getStatus(_ invoke: Invoke) throws {
        let status = withLock { statusLocked() }
        invoke.resolve(status.mapValues { $0 as Any? })
    }

    @objc public func getDevices(_ invoke: Invoke) throws {
        let session = AVAudioSession.sharedInstance()
        let activeUid = session.currentRoute.inputs.first?.uid
        var devices: [JSValue] = []

        // `availableInputs` is the real list — every microphone the session
        // could switch to, not just the one currently routed.
        for input in session.availableInputs ?? [] {
            devices.append([
                "id": input.uid,
                "name": input.portName,
                "isDefault": input.uid == activeUid,
            ] as JSObject)
        }

        if devices.isEmpty {
            if let current = session.currentRoute.inputs.first {
                devices.append([
                    "id": current.uid,
                    "name": current.portName,
                    "isDefault": true,
                ] as JSObject)
            } else {
                devices.append([
                    "id": "default",
                    "name": "Default Microphone",
                    "isDefault": true,
                ] as JSObject)
            }
        }

        invoke.resolve(["devices": devices])
    }

    @objc public func checkPermission(_ invoke: Invoke) throws {
        let permission = AVAudioSession.sharedInstance().recordPermission
        invoke.resolve([
            "granted": permission == .granted,
            // iOS never lets you re-prompt after an explicit denial (no rationale API
            // like Android's), so "can request" is simply "not permanently denied".
            "canRequest": permission != .denied,
        ])
    }

    @objc public func requestPermission(_ invoke: Invoke) throws {
        let session = AVAudioSession.sharedInstance()

        if session.recordPermission == .granted {
            invoke.resolve(["granted": true, "canRequest": false])
            return
        }

        session.requestRecordPermission { granted in
            // Apple doesn't guarantee this completion runs on the main thread,
            // and invoke.resolve() touches the WKWebView, so hop back.
            DispatchQueue.main.async {
                invoke.resolve(["granted": granted, "canRequest": granted])
            }
        }
    }

    // MARK: - Teardown

    private func deactivateSession() {
        do {
            try AVAudioSession.sharedInstance().setActive(
                false, options: .notifyOthersOnDeactivation)
        } catch {
            NSLog(
                "[AudioRecorder] Failed to deactivate audio session: \(error.localizedDescription)")
        }
    }

    private func cleanup() {
        withLock {
            progressTimer?.cancel()
            progressTimer = nil
            audioRecorder = nil
            isRecording = false
            currentFilePath = nil
            recordingStartTime = nil
            pausedDuration = 0
            pauseStartTime = nil
            maxDuration = 0
            wasRecordingBeforeInterruption = false
        }
        deactivateSession()
    }
}

@_cdecl("init_plugin_audio_recorder")
func initPlugin() -> Plugin {
    return AudioRecorderPlugin()
}
