# Audio Recorder Example

A React + TypeScript app that exercises every function of
[`tauri-plugin-audio-recorder`](../../README.md).

| Feature | Where |
| :--- | :--- |
| Permission check and request, including the "refused for good" case | `useRecorder.ts` |
| Start, stop, pause and resume | `useRecorder.ts` |
| Timer and input level from events, without polling | `useRecorder.ts` |
| Recordings that end on their own (`maxDuration`, unplugged microphone) | `useRecorder.ts` |
| Quality, time limit, microphone and channel selection | `App.tsx` |
| Playback of the finished file through the asset protocol | `App.tsx` |

## Running

The example links the plugin's JavaScript bindings from the repository root, so
build them first:

```bash
# at the repository root
npm install && npm run build

# here
npm install
npm run tauri dev
```

On mobile, initialize the native project once and then run it:

```bash
npm run tauri ios init      # or: android init
npm run tauri ios dev       # or: android dev
```

## Required setup

- `src-tauri/Info.plist` declares `NSMicrophoneUsageDescription`. macOS and iOS
  terminate an app that asks for the microphone without it.
- `src-tauri/capabilities/default.json` grants `audio-recorder:default`.
- `src-tauri/tauri.conf.json` enables the asset protocol, which is only needed to
  play the recording back inside the web view.
