import { useCallback, useEffect, useState } from "react";
import {
  checkPermission,
  getStatus,
  isAudioRecorderError,
  onError,
  onFinished,
  onProgress,
  onStateChange,
  pauseRecording,
  requestPermission,
  resumeRecording,
  startRecording,
  stopRecording,
  type PermissionResponse,
  type RecordingConfig,
  type RecordingResult,
  type RecordingState,
} from "tauri-plugin-audio-recorder-api";

/** Rejected commands carry `{ code, message }`; anything else is unexpected. */
export const errorText = (error: unknown) =>
  isAudioRecorderError(error) ? `${error.message} (${error.code})` : String(error);

/**
 * Mirrors the plugin's state through its events, so there is nothing to poll
 * and a recording that ends on its own (`maxDuration`, an unplugged
 * microphone) updates the UI just like one the user stopped.
 */
export function useRecorder() {
  const [state, setState] = useState<RecordingState>("idle");
  const [durationMs, setDurationMs] = useState(0);
  const [peak, setPeak] = useState(0);
  const [result, setResult] = useState<RecordingResult | null>(null);
  const [permission, setPermission] = useState<PermissionResponse | null>(null);
  const [error, setError] = useState<string | null>(null);

  /** Runs a plugin call, surfacing its rejection instead of throwing. */
  const run = useCallback(async (action: () => Promise<unknown>) => {
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(errorText(err));
    }
  }, []);

  // Access can also be granted in the system settings while the app is away.
  useEffect(() => {
    const refresh = () => void run(async () => setPermission(await checkPermission()));
    refresh();
    document.addEventListener("visibilitychange", refresh);
    return () => document.removeEventListener("visibilitychange", refresh);
  }, [run]);

  useEffect(() => {
    // A reloaded page may find a recording already running.
    void run(async () => {
      const status = await getStatus();
      setState(status.state);
      setDurationMs(status.durationMs);
    });

    const subscriptions = Promise.all([
      onStateChange((status) => {
        setState(status.state);
        setDurationMs(status.durationMs);
        setPeak(0);
      }),
      onProgress((progress) => {
        setDurationMs(progress.durationMs);
        setPeak(progress.peak);
      }),
      onFinished(setResult),
      onError((err) => setError(errorText(err))),
    ]);
    subscriptions.catch((err) => setError(errorText(err)));

    return () => {
      subscriptions.then(
        (unlisteners) => unlisteners.forEach((unlisten) => unlisten()),
        () => {},
      );
    };
  }, [run]);

  return {
    state,
    durationMs,
    peak,
    result,
    permission,
    error,
    clearError: () => setError(null),
    start: (config: RecordingConfig) =>
      run(async () => {
        setResult(null);
        await startRecording(config);
      }),
    stop: () => run(stopRecording),
    pause: () => run(pauseRecording),
    resume: () => run(resumeRecording),
    askPermission: () => run(async () => setPermission(await requestPermission())),
  };
}
