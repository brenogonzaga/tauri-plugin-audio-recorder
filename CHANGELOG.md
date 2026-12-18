# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0] - 2026-12-18

### Added

- **Events.** `onStateChange`, `onProgress`, `onFinished` and `onError` replace polling `getStatus()` in a loop. `onProgress` carries both the current duration and the input level (`peak`, `0..1`), gated behind the new `RecordingConfig.progressInterval` (milliseconds, `0` = off).
- **Structured errors.** Rejected commands now resolve to `{ code, message }` instead of a bare string, with the same code vocabulary on desktop, iOS and Android. New `isAudioRecorderError()` type guard.
- **macOS microphone permission.** `checkPermission()` / `requestPermission()` now query and request the real TCC status instead of always answering "granted". `startRecording()` rejects with `PERMISSION_DENIED` when access was refused, rather than recording a file of pure silence. Requesting without `NSMicrophoneUsageDescription` in the bundle is refused with an explanation — asking for it without the key makes the system terminate the app.
- `getChannels(deviceId?)` and `channelId` field in `RecordingConfig` to record a single channel of a multi-channel input instead of the whole stream ([#4](https://github.com/brenogonzaga/tauri-plugin-audio-recorder/pull/4))

### Changed

- **Desktop: WAV encoding moved off the audio callback.** The realtime callback used to take a mutex and write to the file directly; it now hands recycled buffers to a writer thread, so disk stalls cause no dropouts and buffers stop being allocated per callback.
- The `max_duration` watcher is cancellable: a stopped recording no longer leaves a thread parked for the full limit.
- Mobile logging trimmed from roughly sixty statements per command to the events that matter.
- Test suites replaced. The Android and iOS suites asserted properties of literals declared inside the tests themselves and never touched the plugin — and the iOS target was not even declared in `Package.swift`, so it never ran. Recording logic now lives in `AudioRecorderSpec.kt` and the new `ios/Core` SwiftPM package, where JVM and Swift tests cover it, and `tests/microphone.rs` records from every real input device on demand.

### Removed

- **Breaking (Rust API only, not the TypeScript API):** `get_recordings_dir`, `get_plugin_subdir`, `get_cache_dir`, and `resolve_output_path` (previously exported from the crate root). None of these were ever exposed as Tauri commands, so no TypeScript/JS consumer had access to them — only a Rust crate directly depending on this one as a library could have called them. They were never called anywhere in the plugin's own recording flow, never used by the example app, and never documented in the README — unused scaffolding since the initial commit. `validate_path` is unaffected and is now actually used internally (see Fixed).

### Fixed

- **`maxDuration` silently threw the recording away.** When the limit fired, the `RecordingResult` was discarded and `outputPath` cleared on all three platforms: `stopRecording()` then rejected with "not recording" and the app had no way to find the file, since the plugin rewrites the path (temp directory on desktop, cache directory on mobile, extension appended). The result is now delivered on `onFinished` and held for the next `stopRecording()` call.
- **iOS: `maxDuration` never fired at all.** The auto-stop used `Timer.scheduledTimer`, which attaches to the current thread's run loop — and Tauri dispatches plugin commands on a GCD queue that has none. The recording ran forever. Replaced with a dispatch timer that a pause suspends and a resume re-arms with whatever is left.
- **Desktop: `durationMs` counted paused time.** Duration came from wall-clock elapsed time since the stream opened, so recording 5s, pausing 10s and recording 5s more reported ~20s for a 10s file — and disagreed with mobile, which subtracted the pause. Duration is now derived from the samples that actually reached the file.
- **Desktop: write and device failures were ignored.** `write_sample` errors were discarded (`let _ = …`) and stream errors only logged, so a full disk, a recording past the 4 GB a WAV can describe (its header silently wraps around), or a microphone unplugged mid-take produced a truncated file and a successful-looking `stopRecording()`. Each of them now ends the recording by itself, emits `onError` and rejects the next `stopRecording()` with `CAPTURE_FAILED`, naming the partial file, which stays readable.
- **Blocking commands.** All nine commands were `async fn` bodies running synchronous audio and filesystem work directly on the async runtime, and waited on the recording thread with an unbounded `recv()`. They now run on `spawn_blocking` with a timeout. On Android, `MediaRecorder.prepare()/start()/stop()` ran on the UI thread (an ANR risk) and now run on a dedicated worker.
- **Desktop: `unwrap()` on poisoned mutexes and the system clock.** A single panic elsewhere would make every later command panic inside the IPC handler; a pre-1970 clock could panic in path resolution. Both are ordinary errors now.
- **iOS: mangled file names.** `outputPath` was cleaned with `replacingOccurrences(of: ".wav", …)`, which strips the substring anywhere — `meeting.wave` became `meetinge`, and two different `outputPath`s could collide on one file. Only a real trailing extension is removed now.
- **iOS: `record()` failures ignored.** The boolean result of `record()` was discarded in both `startRecording` and `resumeRecording`, so a session taken by another app left the plugin reporting an active recording that produced nothing.
- **iOS: interruption handler raced the commands.** Audio-session notifications mutated pause state from an arbitrary thread while commands mutated it from Tauri's queue. All state and every AVFoundation call now live on the main queue, which is also what gets delegate callbacks delivered.
- **Android: `startRecording()` prompted for permission and threw the answer away.** It called `ActivityCompat.requestPermissions` directly, which routes the result to `Activity.onRequestPermissionsResult` — somewhere Tauri never forwards — so granting the dialog did nothing and the call had already rejected. It now rejects with `PERMISSION_DENIED` and leaves prompting to `requestPermission()`.
- **`getDevices()` returned mock data on mobile.** Android answered with a hardcoded "Default Microphone" and iOS with the single current route. They now enumerate `AudioManager.getDevices(GET_DEVICES_INPUTS)` and `AVAudioSession.availableInputs`.
- **Desktop event subscriptions.** `addPluginListener` only exists on Android and iOS; subscribing on desktop would have rejected. Subscriptions now fall back cleanly, so one call site works everywhere.
- **`pauseRecording()` / `resumeRecording()` disagreed across platforms** — mobile rejected a redundant pause while desktop accepted it. Both are idempotent now.
- A device advertising a 0-channel input configuration can no longer be selected as a fallback (it would have divided by zero when picking channels).
- **Mobile: no event was ever delivered.** `register_listener` and `remove_listener` were missing from the plugin's permissions, so Tauri refused every subscription and the rejection was swallowed on the JavaScript side. Both are now part of `audio-recorder:default`.
- **iOS: `quality: "low"` never recorded.** AAC at 16 kHz mono tops out at 48 kbps, and the plugin asked for 128 kbps. The low preset now encodes at 32 kbps on both mobile platforms.
- **iOS: phantom failures.** An audio interruption while nothing was recording reported `CAPTURE_FAILED`, and two overlapping `startRecording()` calls could both go through.
- **`maxDuration` counted paused time** on desktop and Android. It now limits the recorded audio on every platform.
- **Desktop: `low` quality could not be combined with `channelId`**, and a sample rate the device lacks made it fall back to an arbitrary configuration. Negotiation now picks the closest supported rate, and the sample format comes from the negotiated stream instead of the device default.
- **Desktop: closing a recording could deadlock** when the audio backend held on to its callback.
- **Desktop: a crash lost the whole file.** The WAV header is now refreshed as the recording goes, so what was captured stays playable. A rejected `startRecording()` also no longer truncates a file that already exists at that path.
- **Android: `canRequest` was `false` before the first prompt**, so apps that trust it never asked. `canRequest` now means "a prompt can still be shown" everywhere, and is `false` once access is granted.
- **Android: a recording interrupted by the activity being destroyed was unplayable**, because the MPEG-4 index was never written.
- **Mobile: `durationMs` drifted from the file.** It is now read from the finished file instead of a wall clock.
- **iOS: release builds could fail to link with Xcode 27**, which hides `@_cdecl` symbols that are not `public`.
- **Desktop: `maxDuration` was silently ignored.** The field was accepted by `RecordingConfig` and documented as cross-platform, but nothing on desktop ever read it — recordings never auto-stopped regardless of the value. A recording now spawns a watcher that stops it after `maxDuration` seconds, matching the existing mobile behavior.
- **Desktop: `stopRecording()` could permanently brick the recorder.** If finalizing the WAV file failed (e.g. disk full), the error was returned before the recorder's internal state was reset to idle — every subsequent `startRecording()` call would then fail with "Already recording" for the rest of the process's lifetime. State is now reset regardless of whether finalizing succeeds.
- **Desktop: no protection against path traversal in `outputPath`.** A `validate_path` traversal guard existed in the codebase but was never called from the recording path. It's now applied to every user-supplied `outputPath`.
- **Desktop: a relative `outputPath` with a subdirectory (e.g. `"myfolder/myrecording"`) resolved against the process's working directory** instead of a predictable location, unlike a bare filename (which correctly falls back to the OS temp directory). Both now resolve the same way.
- **Desktop: `outputPath` ending in `.wav` got a duplicated extension** (`recording.wav.wav`). A trailing `.wav`/`.WAV` is now recognized and not doubled.
- A selected `channelId` could silently end up applied to a differently-shaped audio stream than the one it was resolved against — e.g. when the requested quality's sample rate wasn't available at the device's full channel count, negotiation would fall back to a narrower stream and either reject a valid channel or record from the wrong physical channel with no error. Channel selection now requires an exact channel-count match during negotiation and fails clearly (`InvalidChannel`) when the requested quality can't be honored on that channel.
- `device_channel_count`'s fallback path (used when a device advertises no `supported_input_configs`) could report 0 channels instead of falling back to 1, permanently blocking channel selection on such a device.
- `getStatus()` kept reporting the last recording's `outputPath` after `stopRecording()` completed, contradicting its documented "(if recording)" contract.
- **Android/iOS: quality presets (`low`/`medium`/`high`) were computed but never applied to the actual encoder** — every recording was captured at 44.1kHz mono regardless of the requested quality, while `RecordingResult` falsely reported the requested values.
- **Android: `requestPermission()` didn't wait for the user** — it resolved after a fixed 500ms guess instead of the actual dialog result. Now uses Tauri's own permission-callback mechanism (`requestPermissionForAlias`/`@PermissionCallback`), which the plugin wasn't using despite it already being available.
- **Android: `checkPermission()`'s `canRequest` was effectively always `true`**, including after a permanent denial, due to inverted boolean logic.
- **Android: recording stopped working after the activity was recreated**, by a change of font size or display size for instance, and the second time the app crashed. A recording in progress now carries on through it.
- **Android: `MediaRecorder` was leaked (never `.release()`d) on every start/stop error path.**
- **Android: an exception during the `maxDuration` auto-stop could crash the app** (uncaught inside a `Handler` callback).
- **iOS: recordings were saved with a `.aac` extension instead of `.m4a`**, inconsistent with Android and the documented mobile output format (same underlying encoding either way).
- **iOS: `checkPermission()`'s `canRequest` had the same inverted-logic bug** — a correctly-computed value was discarded in favor of one that ignored permanent denial.
- **iOS: `requestPermission()`'s completion handler wasn't guaranteed to run on the main thread**, unlike `startRecording()`'s handling of the same API.
- **iOS: the guard against concurrent stop calls (`isStopping`) wasn't actually atomic** — a plain check-then-set with no lock, unlike Android's `synchronized` equivalent.

## [0.1.2] - 2026-07-07

### Fixed

- macOS: `stopRecording` could leave the input device open indefinitely when recording from a manually selected device (`deviceId`) — the OS mic-in-use indicator and USB mic record LEDs stayed on, and leaked stream callbacks could corrupt reported durations. The stream is now explicitly paused before being dropped, in both the stop and shutdown paths ([#3](https://github.com/brenogonzaga/tauri-plugin-audio-recorder/pull/3))

## [0.1.1] - 2026-07-07

### Added

- `deviceId` field in `RecordingConfig` to record from a specific input device instead of the system default ([#2](https://github.com/brenogonzaga/tauri-plugin-audio-recorder/pull/2))

## [0.1.0] - 2025-12

### Added

- Initial release of Audio Recorder plugin for Tauri 2.x
- Cross-platform support (Windows, macOS, Linux, iOS, Android)
- WAV recording with 16-bit PCM encoding
- Quality presets: low (16kHz mono), medium (44.1kHz mono), high (48kHz stereo)
- Pause and resume functionality
- Real-time duration tracking via `getStatus()`
- Audio device enumeration via `getDevices()`
- Permission checking and requesting APIs
- Max duration limit support
- TypeScript API with full type definitions

### Desktop Implementation

- Uses `cpal` crate for cross-platform audio input
- Uses `hound` crate for WAV file encoding
- Supports multiple sample formats (F32, I16, U16)
- Thread-safe recording state management

### iOS Implementation

- Uses AVAudioRecorder with Linear PCM format
- Proper audio session management
- Native permission handling via AVAudioSession

### Android Implementation

### Requirements

- Tauri: 2.9+
- Rust: 1.77+
- Android SDK: 24+ (Android 7.0+)
- iOS: 14.0+
- Uses MediaRecorder API
- Pause/Resume support on Android N+
- Runtime permission handling for RECORD_AUDIO
