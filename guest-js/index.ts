import { addPluginListener, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

// Note: input `format` is currently limited to "wav".
// On mobile, the native recorder still outputs M4A/AAC due to platform APIs.
export type AudioFormat = "wav";
export type AudioQuality = "low" | "medium" | "high";

export interface RecordingConfig {
  outputPath: string;
  format?: AudioFormat;
  /**
   * Preset to aim for. Desktop records at the closest rate and channel count
   * the device offers; {@link RecordingResult} reports what was used.
   */
  quality?: AudioQuality;
  /**
   * Seconds of audio after which the recording stops itself. `0` means no
   * limit. Time spent paused does not count.
   */
  maxDuration?: number;
  /**
   * Input device to record from, identified by the `id` returned from
   * `getDevices()`. Defaults to the system default input device.
   * Desktop only; ignored on mobile. Falls back to the default device
   * if the requested device is no longer available.
   */
  deviceId?: string;
  /**
   * Input channel to record from, identified by the `id` returned from
   * `getChannels()`. Defaults to all channels of the device; selecting a
   * channel produces a mono recording.
   * Desktop only; ignored on mobile. Throws if the device does not have
   * the requested channel.
   */
  channelId?: string;
  /**
   * How often, in milliseconds, to emit {@link onProgress} events with the
   * current duration and input level. `0` (the default) disables them.
   * Values below 50ms are clamped to 50ms.
   */
  progressInterval?: number;
}

export type RecordingState = "idle" | "recording" | "paused";

export interface RecordingStatus {
  state: RecordingState;
  durationMs: number;
  outputPath: string | null;
}

export interface RecordingResult {
  filePath: string;
  durationMs: number;
  sampleRate: number;
  channels: number;
  /** File size in bytes */
  fileSize: number;
}

/** Duration and input level while a recording is running. */
export interface RecordingProgress {
  durationMs: number;
  /**
   * Loudest sample since the previous progress event, normalized to `0..1`.
   * Reads `0` while paused.
   */
  peak: number;
}

/**
 * Machine-readable tag on a rejected command, and on {@link onError} events.
 * Match on this instead of the message text.
 */
export type AudioRecorderErrorCode =
  | "IO_ERROR"
  | "RECORDING_ERROR"
  | "CAPTURE_FAILED"
  | "PERMISSION_DENIED"
  | "NOT_RECORDING"
  | "ALREADY_RECORDING"
  | "DEVICE_NOT_FOUND"
  | "INVALID_CHANNEL"
  | "UNSUPPORTED_FORMAT"
  | "INVALID_PATH"
  | "NOT_SUPPORTED"
  | "PLUGIN_ERROR";

export interface AudioRecorderError {
  code: AudioRecorderErrorCode;
  message: string;
}

/**
 * Narrows a caught value to a structured plugin error.
 *
 * ```ts
 * try {
 *   await startRecording({ outputPath: "note" });
 * } catch (err) {
 *   if (isAudioRecorderError(err) && err.code === "PERMISSION_DENIED") {
 *     showMicrophoneHelp();
 *   } else {
 *     throw err;
 *   }
 * }
 * ```
 */
export function isAudioRecorderError(
  value: unknown,
): value is AudioRecorderError {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as AudioRecorderError).code === "string" &&
    typeof (value as AudioRecorderError).message === "string"
  );
}

export interface PermissionResponse {
  /** Whether the permission is currently granted */
  granted: boolean;
  /**
   * Whether {@link requestPermission} can still show the system prompt.
   * `false` once granted, and once the user has refused for good — send them
   * to the system settings then.
   */
  canRequest: boolean;
}

export interface AudioDevice {
  id: string;
  name: string;
  isDefault: boolean;
}

export interface DevicesResponse {
  devices: AudioDevice[];
}

export interface AudioChannel {
  id: string;
  name: string;
  isDefault: boolean;
}

export interface ChannelsResponse {
  channels: AudioChannel[];
}

export async function startRecording(config: RecordingConfig): Promise<void> {
  await invoke("plugin:audio-recorder|start_recording", { config });
}

/**
 * Stops the recording and returns its metadata.
 *
 * If a `maxDuration` limit already ended the recording, this returns that
 * recording's result — the file is not lost just because the plugin stopped
 * itself. Subscribe to {@link onFinished} to be told the moment it happens.
 */
export async function stopRecording(): Promise<RecordingResult> {
  return await invoke("plugin:audio-recorder|stop_recording");
}

export async function pauseRecording(): Promise<void> {
  await invoke("plugin:audio-recorder|pause_recording");
}

export async function resumeRecording(): Promise<void> {
  await invoke("plugin:audio-recorder|resume_recording");
}

export async function getStatus(): Promise<RecordingStatus> {
  return await invoke("plugin:audio-recorder|get_status");
}

/**
 * Check if microphone permission is granted.
 * @returns Permission status with granted state and whether it can be requested
 */
export async function checkPermission(): Promise<PermissionResponse> {
  return await invoke("plugin:audio-recorder|check_permission");
}

/**
 * Request microphone permission from the user.
 * On Android and iOS this shows the system dialog and waits for the answer;
 * on macOS it does the same when the user has not been asked yet.
 * @returns Permission status after the user responds
 */
export async function requestPermission(): Promise<PermissionResponse> {
  return await invoke("plugin:audio-recorder|request_permission");
}

/**
 * Get available audio input devices.
 * @returns List of available audio input devices
 */
export async function getDevices(): Promise<DevicesResponse> {
  return await invoke("plugin:audio-recorder|get_devices");
}

/**
 * Get the input channels of an audio device.
 * @param deviceId Device to inspect, from `getDevices()`. Defaults to the system default input device.
 * @returns List of available channels. Always empty on mobile, which records
 * the active audio route rather than a selectable channel.
 */
export async function getChannels(
  deviceId?: string,
): Promise<ChannelsResponse> {
  return await invoke("plugin:audio-recorder|get_channels", { deviceId });
}

/** Fires on every `idle` / `recording` / `paused` transition. */
export async function onStateChange(
  handler: (status: RecordingStatus) => void,
): Promise<UnlistenFn> {
  return listenOnBoth<RecordingStatus>("stateChange", handler);
}

/**
 * Fires when a recording ends — including when it ends on its own because
 * `maxDuration` was reached, which is the only way to learn the file path of
 * an auto-stopped recording as it happens.
 */
export async function onFinished(
  handler: (result: RecordingResult) => void,
): Promise<UnlistenFn> {
  return listenOnBoth<RecordingResult>("finished", handler);
}

/**
 * Fires roughly every `progressInterval` milliseconds while recording, when
 * `RecordingConfig.progressInterval` is set. Use it instead of polling
 * {@link getStatus}.
 */
export async function onProgress(
  handler: (progress: RecordingProgress) => void,
): Promise<UnlistenFn> {
  return listenOnBoth<RecordingProgress>("progress", handler);
}

/**
 * Fires when a recording fails outside of a command call — a microphone
 * unplugged mid-take, a disk that filled up, an auto-stop that could not
 * finalize the file.
 */
export async function onError(
  handler: (error: AudioRecorderError) => void,
): Promise<UnlistenFn> {
  return listenOnBoth<AudioRecorderError>("error", handler);
}

/**
 * Mobile delivers plugin events through a channel (`addPluginListener`);
 * desktop emits them as app-level events. Subscribing to both keeps a
 * single call site working on every platform.
 */
async function listenOnBoth<T>(
  event: string,
  handler: (payload: T) => void,
): Promise<UnlistenFn> {
  const pluginListener = await addPluginListener<T>(
    "audio-recorder",
    event,
    handler,
  );
  const unlisten = await listen<T>(`plugin:audio-recorder:${event}`, (received) =>
    handler(received.payload),
  );
  return () => {
    unlisten();
    void pluginListener.unregister();
  };
}
