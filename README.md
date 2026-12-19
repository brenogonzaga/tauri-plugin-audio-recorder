# Tauri Plugin Audio Recorder

[![CI](https://img.shields.io/github/actions/workflow/status/brenogonzaga/tauri-plugin-audio-recorder/ci.yml?branch=main&style=flat-square&logo=github&label=CI)](https://github.com/brenogonzaga/tauri-plugin-audio-recorder/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/tauri-plugin-audio-recorder?style=flat-square&color=blue&logo=rust)](https://crates.io/crates/tauri-plugin-audio-recorder)
[![npm](https://img.shields.io/npm/v/tauri-plugin-audio-recorder-api?style=flat-square&color=red&logo=npm)](https://www.npmjs.com/package/tauri-plugin-audio-recorder-api)
[![Documentation](https://img.shields.io/docsrs/tauri-plugin-audio-recorder?style=flat-square&logo=docs.rs)](https://docs.rs/tauri-plugin-audio-recorder)
[![Tauri 2.0](https://img.shields.io/badge/Tauri-2.x-24C8D8?style=flat-square&logo=tauri&logoColor=white)](https://tauri.app)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg?style=flat-square)](./LICENSE)

Cross-platform audio recording plugin for Tauri 2.x applications with native pause/resume, multi-channel capture, device enumeration, and automatic permission management.

---

## 📑 Table of Contents

- [Features](#-features)
- [Installation](#-installation)
- [Setup](#-setup)
- [Usage](#-usage)
- [API Reference](#-api-reference)
- [Events](#-events)
- [Error Handling](#-error-handling)
- [Feature Support Matrix](#-feature-support-matrix)
- [Troubleshooting](#-troubleshooting)
- [Used By](#-used-by)
- [License](#-license)

---

## ✨ Features

- 🎙️ **Cross-Platform Audio Capture**: Native audio recording on Windows, macOS, Linux, iOS, and Android.
- ⏯️ **Pause & Resume**: Seamlessly pause and resume active recording sessions.
- 🎛️ **Quality Presets**: `low` (16kHz mono), `medium` (44.1kHz mono), and `high` (48kHz stereo).
- 🎧 **Device & Channel Selection**: Enumerate microphones everywhere; pick the device and a single channel on desktop.
- ⏱️ **Auto-Stop Timer**: Optional `maxDuration` limit on the recorded audio (pauses do not count) — the finished file is still delivered, through `onFinished` and the next `stopRecording()`.
- 📡 **Live Events**: `onStateChange`, `onProgress` (duration + input level), `onFinished` and `onError` — no polling required.
- 🔒 **Unified Permissions**: One check/request pair for iOS, Android **and macOS**, which gates the microphone behind TCC.

---

## 📦 Installation

```bash
# Rust
cargo add tauri-plugin-audio-recorder

# JavaScript / TypeScript
npm install tauri-plugin-audio-recorder-api
# or: pnpm add / yarn add / bun add tauri-plugin-audio-recorder-api
```

---

## ⚙️ Setup

### 1. Register Plugin in Rust

```rust
fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_audio_recorder::init())
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
```

### 2. Configure Capabilities

Add the plugin permission to `src-tauri/capabilities/default.json`:

```json
{
  "permissions": [
    "core:default",
    "audio-recorder:default"
  ]
}
```

> [!NOTE]
> If you list permissions one by one instead of using `audio-recorder:default`,
> add `audio-recorder:allow-register-listener` and
> `audio-recorder:allow-remove-listener`: without them no event reaches the
> page on iOS and Android.

### 3. iOS & macOS Setup (Info.plist)

Add the microphone usage description to `src-tauri/Info.plist` (or under `bundle.iOS.infoPlist` in `tauri.conf.json`):

```xml
<key>NSMicrophoneUsageDescription</key>
<string>This app requires access to the microphone to record audio.</string>
```

> [!IMPORTANT]
> **macOS needs this key too.** Requesting microphone access without it makes
> the system terminate the app. When the key is missing, `requestPermission()`
> refuses to prompt and returns `canRequest: false` with an explanation in the
> log, instead of taking the app down.

> [!NOTE]
> Android permissions (`RECORD_AUDIO`) are merged automatically by the plugin during build.

---

## 💻 Usage

```typescript
import {
  requestPermission,
  startRecording,
  getStatus,
  pauseRecording,
  resumeRecording,
  stopRecording,
} from "tauri-plugin-audio-recorder-api";

// 1. Request microphone permission
const { granted } = await requestPermission();
if (!granted) return;

// 2. Start recording (extension appended automatically: .wav on desktop, .m4a on mobile)
await startRecording({
  outputPath: "/path/to/recordings/audio_file",
  quality: "medium", // 'low' | 'medium' | 'high'
  maxDuration: 300,  // seconds (0 = unlimited)
});

// 3. Control the recording & check its status
await pauseRecording();
await resumeRecording();
const status = await getStatus(); // { state: 'recording' | 'paused' | 'idle', durationMs, outputPath }

// 4. Finalize
const result = await stopRecording();
console.log(`${result.filePath} (${result.durationMs}ms, ${result.fileSize} bytes)`);
```

> [!NOTE]
> `durationMs` is the length of the recorded audio, so time spent paused is
> not counted — it always matches the file.

### Live Updates Instead of Polling

```typescript
import { onStateChange, onProgress, onFinished, startRecording } from "tauri-plugin-audio-recorder-api";

const unlistenState = await onStateChange((s) => setUiState(s.state));
const unlistenProgress = await onProgress(({ durationMs, peak }) => {
  setTimer(durationMs);
  setLevelMeter(peak); // 0..1
});
// Also fires when `maxDuration` stops the recording on its own.
const unlistenDone = await onFinished((result) => save(result.filePath));

await startRecording({
  outputPath: "interview",
  maxDuration: 300,     // seconds; 0 = unlimited
  progressInterval: 100, // ms between progress events; 0 (default) = off
});
```

### Device & Channel Selection (Desktop Only)

```typescript
import { getDevices, getChannels, startRecording } from "tauri-plugin-audio-recorder-api";

const { devices } = await getDevices();
const { channels } = await getChannels(devices[0]?.id);

await startRecording({
  outputPath: "/path/to/vocal",
  deviceId: devices[0]?.id,
  channelId: channels[0]?.id, // mono recording of specific channel
});
```

---

## 📚 API Reference

| Function | Parameters | Return Type | Description |
| :--- | :--- | :--- | :--- |
| `startRecording(config)` | `RecordingConfig` | `Promise<void>` | Starts recording audio to `outputPath`. |
| `stopRecording()` | *none* | `Promise<RecordingResult>` | Finalizes recording and returns file metadata. |
| `pauseRecording()` | *none* | `Promise<void>` | Pauses active recording session. |
| `resumeRecording()` | *none* | `Promise<void>` | Resumes paused recording session. |
| `getStatus()` | *none* | `Promise<RecordingStatus>` | Returns current state (`idle`, `recording`, `paused`) and duration. |
| `checkPermission()` | *none* | `Promise<PermissionResponse>` | `granted`, plus `canRequest`: whether a prompt can still be shown. Neither means the user refused and has to go through the system settings. |
| `requestPermission()` | *none* | `Promise<PermissionResponse>` | Requests microphone permission from the user. |
| `getDevices()` | *none* | `Promise<DevicesResponse>` | Lists the available audio inputs. On mobile it is informative: the recording follows the active audio route. |
| `getChannels(deviceId?)`| `string?` | `Promise<ChannelsResponse>` | Lists the channels of a device. Empty on mobile. |
| `onStateChange(handler)` | `Function` | `Promise<UnlistenFn>` | Subscribes to `idle` / `recording` / `paused` transitions. |
| `onProgress(handler)` | `Function` | `Promise<UnlistenFn>` | Subscribes to duration + input level updates. |
| `onFinished(handler)` | `Function` | `Promise<UnlistenFn>` | Subscribes to completed recordings, including auto-stops. |
| `onError(handler)` | `Function` | `Promise<UnlistenFn>` | Subscribes to failures that happen outside a command call. |
| `isAudioRecorderError(value)` | `unknown` | `value is AudioRecorderError` | Type guard for a rejected command (see below). |

### `RecordingConfig`

| Field | Type | Default | Platforms | Notes |
| :--- | :--- | :--- | :--- | :--- |
| `outputPath` | `string` | *required* | all | Extension is appended automatically. On desktop a relative path resolves under the OS temp directory; on mobile only the file name is used (see Troubleshooting). |
| `quality` | `"low" \| "medium" \| "high"` | `"medium"` | all | 16 kHz mono / 44.1 kHz mono / 48 kHz stereo. On desktop these are targets: a microphone that lacks the rate or the second channel records at the closest it has, and `RecordingResult` reports the real values. |
| `format` | `"wav"` | `"wav"` | desktop | Mobile always writes M4A/AAC. |
| `maxDuration` | `number` | `0` (no limit) | all | Seconds of recorded audio; time spent paused does not count. The recording stops itself and the result arrives on `onFinished`. |
| `deviceId` | `string` | system default | **desktop only** | From `getDevices()`. Falls back to the default device if it disappeared. |
| `channelId` | `string` | all channels | **desktop only** | From `getChannels()`. Produces a mono file; rejects if the device lacks that channel. |
| `progressInterval` | `number` | `0` (off) | all | Milliseconds between `onProgress` events. Values below 50 are clamped to 50. |

---

## 📡 Events

| Event | Payload | Fires when |
| :--- | :--- | :--- |
| `onStateChange` | `RecordingStatus` | The recorder moves between `idle`, `recording` and `paused` — including a pause forced by a phone call on iOS. |
| `onProgress` | `{ durationMs, peak }` | Every `progressInterval` ms while recording. `peak` is the loudest sample since the previous event, normalized to `0..1`, and reads `0` while paused. |
| `onFinished` | `RecordingResult` | A recording ends, whether from `stopRecording()` or from `maxDuration`. |
| `onError` | `AudioRecorderError` | A failure with no command to reject: a microphone unplugged mid-take, a full disk, an interruption that could not be resumed. The recording is over by then, and the next `stopRecording()` rejects with the same error. |

---

## 🚨 Error Handling

Rejected commands carry a machine-readable `code` next to the message, so you
never have to match on message text:

```typescript
import { startRecording, isAudioRecorderError } from "tauri-plugin-audio-recorder-api";

try {
  await startRecording({ outputPath: "note" });
} catch (err) {
  if (isAudioRecorderError(err) && err.code === "PERMISSION_DENIED") {
    showMicrophoneHelp();
  } else {
    throw err;
  }
}
```

| Code | Raised by |
| :--- | :--- |
| `PERMISSION_DENIED` | Microphone access refused, or not requested yet on Android |
| `ALREADY_RECORDING` | `startRecording()` while a recording is running |
| `NOT_RECORDING` | `stopRecording()` / `pauseRecording()` with nothing to act on |
| `DEVICE_NOT_FOUND` | No input device available at all |
| `INVALID_CHANNEL` | `channelId` the device does not have |
| `INVALID_PATH` | `outputPath` containing `..` |
| `UNSUPPORTED_FORMAT` | The device offers no sample format the plugin can encode |
| `CAPTURE_FAILED` | The file on disk is incomplete — disk full, device unplugged mid-take |
| `RECORDING_ERROR` | Anything else the audio backend refused |
| `IO_ERROR` | Filesystem failure while preparing the output |
| `NOT_SUPPORTED` | *(mobile)* Pause/resume on Android below API 24 |

> [!NOTE]
> `pauseRecording()` and `resumeRecording()` are idempotent on every platform:
> pausing an already-paused recording resolves instead of rejecting.

---

## 📊 Feature Support Matrix

| Platform | Underlying Engine | Output Format | Default Codec | Pause/Resume |
| :--- | :--- | :--- | :--- | :---: |
| **macOS** | CoreAudio (`cpal` + `hound`) | `.wav` | PCM 16-bit | ✅ |
| **Windows** | WASAPI (`cpal` + `hound`) | `.wav` | PCM 16-bit | ✅ |
| **Linux** | ALSA / PulseAudio (`cpal`) | `.wav` | PCM 16-bit | ✅ |
| **iOS** | `AVAudioRecorder` | `.m4a` | AAC | ✅ |
| **Android** | `MediaRecorder` | `.m4a` | AAC | ✅ (API 24+) |

---

## 🛠️ Troubleshooting

- **Permission Denied on iOS or macOS**: Ensure `NSMicrophoneUsageDescription` is present in `Info.plist`. On macOS a denied app still opens the microphone and records pure silence, so the plugin checks the TCC status up front and rejects `startRecording()` with `PERMISSION_DENIED` rather than writing an empty file.
- **Android: `requestPermission()` before `startRecording()`** — `startRecording()` rejects with `PERMISSION_DENIED` instead of prompting, so the system dialog stays tied to a deliberate user action.
- **Android Pause/Resume**: Requires Android 7.0+ (API 24); older devices reject with `NOT_SUPPORTED`.
- **Where the file actually lands**: on mobile only the file *name* from `outputPath` is used — the recording is written to the app's cache directory, which the OS may purge. Copy it somewhere persistent as soon as `stopRecording()` (or `onFinished`) hands you the path. On desktop a relative `outputPath` resolves under the OS temp directory; pass an absolute path to control the location.
- **`maxDuration` fired and I never called `stopRecording()`** — the result is not lost: it arrives on `onFinished`, and the next `stopRecording()` call returns it instead of rejecting.
- **`CAPTURE_FAILED` on stop**: the recording was cut short (disk full, WAV past the 4 GB the format can describe, or the microphone was unplugged). On desktop the message includes the path of the partial file, which is still readable.
- **iOS build fails with Xcode 27** (`could not build module 'UIKit'`, or undefined `_init_plugin_*` symbols): update the Tauri crates (`cargo update`) to 2.12.3 or newer, and set `bundle.iOS.minimumSystemVersion` to `15.0` or higher.
- **Linux Build**: Requires ALSA development packages (`sudo apt install libasound2-dev pkg-config`).
- **Testing against a real microphone**: `cargo test --test microphone -- --ignored --test-threads=1` records briefly from every input device of the machine.

---

## 🌍 Used By

See [USED_BY.md](./USED_BY.md) for projects and organizations using this plugin in production.

---

## 📄 License

MIT © [Breno Gonzaga](https://github.com/brenogonzaga)
