import { useCallback, useEffect, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import {
  getChannels,
  getDevices,
  type AudioChannel,
  type AudioDevice,
  type AudioQuality,
  type RecordingResult,
} from "tauri-plugin-audio-recorder-api";
import { formatDuration, formatSize } from "./format";
import { errorText, useRecorder } from "./useRecorder";
import "./App.css";

const QUALITIES: { value: AudioQuality; label: string }[] = [
  { value: "low", label: "Low · 16\u00a0kHz" },
  { value: "medium", label: "Medium · 44.1\u00a0kHz" },
  { value: "high", label: "High · 48\u00a0kHz" },
];

const STATE_LABEL = { idle: "Idle", recording: "Recording", paused: "Paused" };
const STATE_BADGE = { idle: "gray", recording: "red", paused: "orange" };

function App() {
  const recorder = useRecorder();
  const [devices, setDevices] = useState<AudioDevice[]>([]);
  const [channels, setChannels] = useState<AudioChannel[]>([]);
  const [deviceError, setDeviceError] = useState<string | null>(null);

  const [quality, setQuality] = useState<AudioQuality>("medium");
  const [deviceId, setDeviceId] = useState("");
  const [channelId, setChannelId] = useState("");
  const [maxDuration, setMaxDuration] = useState(0);

  const loadDevices = useCallback(async () => {
    setDeviceError(null);
    try {
      setDevices((await getDevices()).devices);
    } catch (err) {
      setDeviceError(errorText(err));
    }
  }, []);

  useEffect(() => void loadDevices(), [loadDevices]);

  // Channels belong to a device, so a new device invalidates the choice.
  useEffect(() => {
    setChannelId("");
    getChannels(deviceId || undefined).then(
      (response) => setChannels(response.channels),
      (err) => setDeviceError(errorText(err)),
    );
  }, [deviceId]);

  const start = () =>
    recorder.start({
      outputPath: `recording-${new Date().toISOString().replace(/[:.]/g, "-")}`,
      quality,
      maxDuration,
      deviceId: deviceId || undefined,
      channelId: channelId || undefined,
      progressInterval: 100,
    });

  const { state, permission } = recorder;
  const isIdle = state === "idle";
  const error = recorder.error ?? deviceError;

  return (
    <div className="page">
      <header className="header">
        <div className="header-inner">
          <h1 className="header-title">Audio Recorder</h1>
          <p className="header-subtitle">Native recording on desktop, iOS and Android</p>
        </div>
      </header>

      <main className="main">
        {error && (
          <div className="alert alert-error" role="alert">
            <span>{error}</span>
            <button
              className="alert-close"
              aria-label="Dismiss"
              onClick={() => {
                recorder.clearError();
                setDeviceError(null);
              }}
            >
              ×
            </button>
          </div>
        )}

        {permission && !permission.granted && (
          <section className="card">
            <div className="card-row">
              <h2 className="card-title">Microphone access</h2>
              <span className="badge badge--orange">Not granted</span>
            </div>
            {permission.canRequest ? (
              <button className="btn btn-primary" onClick={recorder.askPermission}>
                Request permission
              </button>
            ) : (
              <p className="hint">
                Access was refused. Enable the microphone for this app in the system settings.
              </p>
            )}
          </section>
        )}

        <section className="card">
          <div className="rec-panel">
            <div className={`rec-circle rec-circle--${state}`} aria-hidden>
              🎙
            </div>
            <span className="rec-time">{formatDuration(recorder.durationMs)}</span>
            <span className={`badge badge--${STATE_BADGE[state]}`}>{STATE_LABEL[state]}</span>

            <div className="meter" title="Input level">
              <div className="meter-fill" style={{ width: `${recorder.peak * 100}%` }} />
            </div>

            <div className="rec-actions">
              {isIdle ? (
                <button
                  className="btn btn-record"
                  onClick={start}
                  disabled={!permission?.granted}
                >
                  Start recording
                </button>
              ) : (
                <>
                  <button
                    className="btn btn-secondary"
                    onClick={state === "paused" ? recorder.resume : recorder.pause}
                  >
                    {state === "paused" ? "Resume" : "Pause"}
                  </button>
                  <button className="btn btn-primary" onClick={recorder.stop}>
                    Stop
                  </button>
                </>
              )}
            </div>
          </div>
        </section>

        {recorder.result && <ResultCard result={recorder.result} />}

        <section className="card">
          <h2 className="card-title">Settings</h2>
          <fieldset className="settings" disabled={!isIdle}>
            <div className="segmented" role="group" aria-label="Quality">
              {QUALITIES.map(({ value, label }) => (
                <button
                  key={value}
                  className={`segment${quality === value ? " segment--active" : ""}`}
                  aria-pressed={quality === value}
                  onClick={() => setQuality(value)}
                >
                  {label}
                </button>
              ))}
            </div>

            <label className="field">
              <span className="field-label">Stop after (seconds, 0 = no limit)</span>
              <input
                className="input"
                type="number"
                min={0}
                value={maxDuration}
                onChange={(e) => setMaxDuration(Math.max(0, Math.floor(e.target.valueAsNumber || 0)))}
              />
            </label>

            {/* Mobile records the active audio route and reports no channels. */}
            {channels.length > 0 && (
              <>
                <label className="field">
                  <span className="field-label">Microphone</span>
                  <select
                    className="input"
                    value={deviceId}
                    onChange={(e) => setDeviceId(e.target.value)}
                  >
                    <option value="">System default</option>
                    {devices.map((device) => (
                      <option key={device.id} value={device.id}>
                        {device.name}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="field">
                  <span className="field-label">Channel</span>
                  <select
                    className="input"
                    value={channelId}
                    onChange={(e) => setChannelId(e.target.value)}
                  >
                    <option value="">All channels</option>
                    {channels.map((channel) => (
                      <option key={channel.id} value={channel.id}>
                        {channel.name}
                      </option>
                    ))}
                  </select>
                </label>
              </>
            )}
          </fieldset>
        </section>

        <section className="card">
          <div className="card-row">
            <h2 className="card-title">Input devices</h2>
            <button className="btn btn-ghost btn-sm" onClick={loadDevices}>
              Refresh
            </button>
          </div>
          <ul className="device-list">
            {devices.map((device) => (
              <li key={device.id} className="device-row">
                <span className="device-name">{device.name}</span>
                {device.isDefault && <span className="badge">Default</span>}
              </li>
            ))}
          </ul>
          {devices.length === 0 && <p className="hint">No input devices found.</p>}
        </section>
      </main>
    </div>
  );
}

function ResultCard({ result }: { result: RecordingResult }) {
  return (
    <section className="card">
      <div className="card-row">
        <h2 className="card-title">Last recording</h2>
        <span className="badge badge--green">Saved</span>
      </div>
      <audio
        key={result.filePath}
        className="player"
        controls
        src={convertFileSrc(result.filePath)}
      />
      <div className="badges">
        <span className="badge badge--gray">{formatDuration(result.durationMs)}</span>
        <span className="badge badge--gray">{formatSize(result.fileSize)}</span>
        <span className="badge badge--gray">{result.sampleRate} Hz</span>
        <span className="badge badge--gray">{result.channels === 1 ? "Mono" : `${result.channels} channels`}</span>
      </div>
      <p className="path">{result.filePath}</p>
    </section>
  );
}

export default App;
