use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use hound::{WavSpec, WavWriter};
use serde::de::DeserializeOwned;
use std::fs::File;
use std::io::BufWriter;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{plugin::PluginApi, AppHandle, Emitter, Runtime};

use crate::error::Error;
use crate::mic_permission;
use crate::models::*;
use crate::paths::validate_path;

/// How long a command waits for the recording thread before deciding it is
/// wedged. Without a bound, a driver stuck inside cpal would hold the caller
/// (and its runtime worker) forever.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `stop` waits for the writer thread to drain and finalize the WAV.
const WRITER_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// Progress events are never emitted faster than this, whatever the caller
/// asks for — a UI cannot repaint faster and the IPC channel is shared.
const MIN_PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// Idle wake-up for the writer thread when progress events are off, so a
/// disconnected channel is noticed promptly.
const WRITER_IDLE_TICK: Duration = Duration::from_millis(500);

// Commands for the recording thread
enum RecorderCommand {
    Start(Box<RecordingConfig>, mpsc::Sender<Result<(), Error>>),
    Stop(mpsc::Sender<Result<RecordingResult, Error>>),
    /// Sent by the `max_duration` watcher. There is no caller waiting on a
    /// reply, so the result is stashed for the next `stop_recording()` and
    /// announced with a `finished` event.
    AutoStop,
    Pause(mpsc::Sender<Result<(), Error>>),
    Resume(mpsc::Sender<Result<(), Error>>),
    Shutdown,
}

// Messages for the writer thread
enum WriterMsg {
    /// A buffer of samples ready to hit the disk. Ownership goes to the
    /// writer, which returns the emptied `Vec` for reuse.
    Samples(Vec<i16>),
    Finish(mpsc::Sender<Result<(), Error>>),
}

// Shared state that's Send + Sync
struct SharedState {
    is_recording: AtomicBool,
    is_paused: AtomicBool,
    duration_ms: AtomicU64,
    frames_written: AtomicU64,
    /// Loudest sample since the last progress event, as `f32` bits.
    peak: AtomicU32,
    output_path: Mutex<Option<String>>,
    sample_rate: AtomicU64,
    channels: AtomicU64,
    generation: AtomicU64,
    /// First failure seen by the capture or writer thread. Consumed by
    /// `stop`, which reports it instead of pretending the file is complete.
    capture_error: Mutex<Option<String>>,
    /// Result of a recording that ended on its own (`max_duration`), waiting
    /// for the app to collect it.
    last_result: Mutex<Option<RecordingResult>>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            is_recording: AtomicBool::new(false),
            is_paused: AtomicBool::new(false),
            duration_ms: AtomicU64::new(0),
            frames_written: AtomicU64::new(0),
            peak: AtomicU32::new(0),
            output_path: Mutex::new(None),
            sample_rate: AtomicU64::new(44100),
            channels: AtomicU64::new(1),
            generation: AtomicU64::new(0),
            capture_error: Mutex::new(None),
            last_result: Mutex::new(None),
        }
    }
}

/// Emits plugin events to the frontend.
///
/// Boxed rather than generic so the recording and writer threads don't have
/// to carry the app's `Runtime` type parameter around.
#[derive(Clone)]
struct EventSink(Arc<dyn Fn(&'static str, serde_json::Value) + Send + Sync>);

impl EventSink {
    fn new<R: Runtime>(app: &AppHandle<R>) -> Self {
        let app = app.clone();
        Self(Arc::new(move |event, payload| {
            // Two names for one event: `audio-recorder://…` for Rust-side
            // listeners, `plugin:audio-recorder:…` for the guest bindings,
            // which subscribe to the same name on desktop and mobile.
            let _ = app.emit(&format!("audio-recorder://{event}"), &payload);
            let _ = app.emit(&format!("plugin:audio-recorder:{event}"), &payload);
        }))
    }

    #[cfg(test)]
    fn noop() -> Self {
        Self(Arc::new(|_, _| {}))
    }

    fn emit(&self, event: &'static str, payload: serde_json::Value) {
        (self.0)(event, payload);
    }

    fn state_change(&self, status: &RecordingStatus) {
        if let Ok(payload) = serde_json::to_value(status) {
            self.emit("stateChange", payload);
        }
    }

    fn finished(&self, result: &RecordingResult) {
        if let Ok(payload) = serde_json::to_value(result) {
            self.emit("finished", payload);
        }
    }

    fn error(&self, error: &Error) {
        if let Ok(payload) = serde_json::to_value(error) {
            self.emit("error", payload);
        }
    }

    fn progress(&self, progress: &RecordingProgress) {
        if let Ok(payload) = serde_json::to_value(progress) {
            self.emit("progress", payload);
        }
    }
}

/// Locks a piece of recorder state, turning a poisoned mutex into a plain
/// error. A panic elsewhere must not make every later command panic too.
fn lock<'a, T>(mutex: &'a Mutex<T>, what: &str) -> Result<MutexGuard<'a, T>, Error> {
    mutex
        .lock()
        .map_err(|_| Error::Recording(format!("{what} state is unusable after an earlier failure")))
}

/// Records the first capture failure. Called from the audio callback, so it
/// must never block or panic — a poisoned mutex is simply dropped on the
/// floor here, and `stop` reports what it can.
fn note_capture_error(shared: &SharedState, message: impl Into<String>) {
    if let Ok(mut slot) = shared.capture_error.lock() {
        slot.get_or_insert_with(|| message.into());
    }
}

fn snapshot(shared: &SharedState) -> RecordingStatus {
    let state = if !shared.is_recording.load(Ordering::SeqCst) {
        RecordingState::Idle
    } else if shared.is_paused.load(Ordering::SeqCst) {
        RecordingState::Paused
    } else {
        RecordingState::Recording
    };

    RecordingStatus {
        state,
        duration_ms: shared.duration_ms.load(Ordering::SeqCst),
        output_path: shared.output_path.lock().ok().and_then(|path| path.clone()),
    }
}

pub fn init<R: Runtime, C: DeserializeOwned>(
    app: &AppHandle<R>,
    _api: PluginApi<R, C>,
) -> crate::Result<AudioRecorder<R>> {
    let shared = Arc::new(SharedState::default());
    let (cmd_tx, cmd_rx) = mpsc::channel::<RecorderCommand>();

    // Spawn the recording thread
    let shared_clone = Arc::clone(&shared);
    let cmd_tx_clone = cmd_tx.clone();
    let sink = EventSink::new(app);
    let handle = thread::spawn(move || {
        recording_thread(cmd_rx, shared_clone, cmd_tx_clone, sink);
    });

    Ok(AudioRecorder {
        shared,
        cmd_tx,
        _thread_handle: Mutex::new(Some(handle)),
        _runtime: PhantomData,
    })
}

/// Everything a live recording owns. Dropping it stops the microphone,
/// finalizes the file and cancels the `max_duration` watcher.
struct ActiveRecording {
    stream: Option<cpal::Stream>,
    writer: WriterHandle,
    write_enabled: Arc<AtomicBool>,
    /// Held only so the watcher thread's `recv_timeout` returns early when
    /// this is dropped, instead of sleeping out the full duration.
    _cancel_watcher: Option<mpsc::Sender<()>>,
}

impl ActiveRecording {
    /// Stops the microphone. Dropping the stream alone is not enough: on
    /// macOS (cpal 0.15) the stream's device-disconnect listener holds a
    /// clone, so the drop never destroys the AudioUnit and the input device
    /// stays open — the OS mic-in-use indicator (and e.g. the record LED on
    /// USB dictation microphones) stays on for the app's lifetime.
    fn stop_stream(&mut self) {
        self.write_enabled.store(false, Ordering::SeqCst);
        if let Some(stream) = self.stream.take() {
            if let Err(e) = stream.pause() {
                log::warn!("Failed to stop audio stream: {e}");
            }
            drop(stream);
        }
    }
}

/// Owns the thread that writes samples to disk, keeping file I/O out of the
/// realtime audio callback.
struct WriterHandle {
    tx: Option<mpsc::Sender<WriterMsg>>,
    thread: Option<JoinHandle<()>>,
}

impl WriterHandle {
    fn sender(&self) -> Option<mpsc::Sender<WriterMsg>> {
        self.tx.clone()
    }

    /// Flushes and finalizes the WAV, then joins the thread.
    fn finish(&mut self) -> Result<(), Error> {
        let outcome = match self.tx.take() {
            Some(tx) => {
                let (reply_tx, reply_rx) = mpsc::channel();
                match tx.send(WriterMsg::Finish(reply_tx)) {
                    Ok(()) => reply_rx
                        .recv_timeout(WRITER_FINISH_TIMEOUT)
                        .unwrap_or_else(|_| {
                            Err(Error::Recording(
                                "Timed out finalizing the WAV file".to_string(),
                            ))
                        }),
                    // Thread already gone; it finalized on its own way out.
                    Err(_) => Ok(()),
                }
            }
            None => Ok(()),
        };

        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        outcome
    }
}

impl Drop for WriterHandle {
    fn drop(&mut self) {
        // Dropping the sender tells the writer to finalize; the join makes
        // sure the file is complete before the process moves on.
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// Recording thread - owns all non-Send cpal types
fn recording_thread(
    rx: mpsc::Receiver<RecorderCommand>,
    shared: Arc<SharedState>,
    cmd_tx: mpsc::Sender<RecorderCommand>,
    sink: EventSink,
) {
    let mut active: Option<ActiveRecording> = None;

    loop {
        match rx.recv() {
            Ok(RecorderCommand::Start(config, reply)) => {
                match start_recording_internal(&config, &shared, &sink, &cmd_tx) {
                    Ok(recording) => {
                        active = Some(recording);
                        sink.state_change(&snapshot(&shared));
                        let _ = reply.send(Ok(()));
                    }
                    Err(e) => {
                        sink.error(&e);
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Ok(RecorderCommand::Stop(reply)) => {
                let result = stop_recording_internal(&shared, &sink, &mut active);
                let _ = reply.send(result);
            }
            Ok(RecorderCommand::AutoStop) => {
                match stop_recording_internal(&shared, &sink, &mut active) {
                    Ok(result) => {
                        // Nobody is waiting on this one: hold it so the app's
                        // next `stopRecording()` can still collect the file.
                        if let Ok(mut slot) = shared.last_result.lock() {
                            *slot = Some(result);
                        }
                    }
                    Err(e) => {
                        log::error!("Auto-stop failed: {e}");
                        sink.error(&e);
                    }
                }
            }
            Ok(RecorderCommand::Pause(reply)) => {
                let result = match active.as_ref() {
                    Some(recording) => {
                        recording.write_enabled.store(false, Ordering::SeqCst);
                        shared.is_paused.store(true, Ordering::SeqCst);
                        sink.state_change(&snapshot(&shared));
                        Ok(())
                    }
                    None => Err(Error::NotRecording),
                };
                let _ = reply.send(result);
            }
            Ok(RecorderCommand::Resume(reply)) => {
                let result = match active.as_ref() {
                    Some(recording) => {
                        recording.write_enabled.store(true, Ordering::SeqCst);
                        shared.is_paused.store(false, Ordering::SeqCst);
                        sink.state_change(&snapshot(&shared));
                        Ok(())
                    }
                    None => Err(Error::NotRecording),
                };
                let _ = reply.send(result);
            }
            Ok(RecorderCommand::Shutdown) | Err(_) => {
                if let Some(mut recording) = active.take() {
                    recording.stop_stream();
                    let _ = recording.writer.finish();
                }
                break;
            }
        }
    }
}

/// Resolve the input device for a recording: the device whose name matches
/// `device_id` (as returned by `get_devices`), or the system default when no
/// id is given. A requested device that is no longer present (e.g. unplugged
/// since the last device scan) falls back to the default so the recording
/// still succeeds — unless a `channel_id` was also requested and the
/// fallback device can't honor it, in which case the recording still fails
/// with `InvalidChannel` rather than silently capturing the wrong physical
/// channel on a device the caller didn't ask for.
fn find_input_device(host: &cpal::Host, device_id: Option<&str>) -> Result<cpal::Device, Error> {
    if let Some(id) = device_id {
        let mut devices = host
            .input_devices()
            .map_err(|e| Error::Recording(format!("Failed to enumerate devices: {e}")))?;
        if let Some(device) = devices.find(|d| d.name().map(|n| n == id).unwrap_or(false)) {
            log::info!("Using requested input device: {id}");
            return Ok(device);
        }
        log::warn!("Requested input device '{id}' not found, falling back to default");
    }
    host.default_input_device().ok_or(Error::DeviceNotFound)
}

/// Number of input channels a device can deliver: the widest configuration it
/// supports, since that is the stream a single channel has to be picked out of.
fn device_channel_count(device: &cpal::Device) -> u16 {
    let from_supported = device
        .supported_input_configs()
        .ok()
        .and_then(|configs| configs.map(|cfg| cfg.channels()).filter(|&c| c > 0).max());

    match from_supported {
        Some(channels) => channels,
        None => match device.default_input_config() {
            Ok(cfg) if cfg.channels() > 0 => cfg.channels(),
            _ => 1,
        },
    }
}

/// Resolve the channel index for a recording: the channel whose `id` (as
/// returned by `get_channels`) was requested, or `None` to record every
/// channel. Unlike a missing device, a channel the device does not have is an
/// error — silently recording a different channel would be indistinguishable
/// from success.
fn resolve_channel(channel_id: Option<&str>, available: u16) -> Result<Option<u16>, Error> {
    let Some(id) = channel_id else {
        return Ok(None);
    };

    let index: u16 = id
        .parse()
        .map_err(|_| Error::InvalidChannel(format!("'{id}' is not a channel id")))?;

    if index >= available {
        return Err(Error::InvalidChannel(format!(
            "'{id}' — device has {available} channel(s)"
        )));
    }

    log::info!("Using requested input channel: {index}");
    Ok(Some(index))
}

/// Samples that belong in the WAV file: the whole interleaved buffer, or only
/// the selected channel's sample from each frame.
fn wav_samples<T>(data: &[T], channel: Option<u16>, channels: u16) -> impl Iterator<Item = &T> {
    let (offset, step) = match channel {
        Some(index) => (index as usize, channels.max(1) as usize),
        None => (0, 1),
    };
    data.iter().skip(offset).step_by(step)
}

/// Pick the best supported (sample_rate, channels) for a requested quality,
/// from each config's (sr_min, sr_max, channels).
fn negotiate_config(
    configs: impl Iterator<Item = (u32, u32, u16)>,
    target_sample_rate: u32,
    target_channels: u16,
    channel_selected: bool,
) -> Option<(u32, u16)> {
    let mut sample_rate_match = None;
    for (sr_min, sr_max, ch) in configs {
        let sr_in_range = target_sample_rate >= sr_min && target_sample_rate <= sr_max;
        if sr_in_range && ch == target_channels {
            return Some((target_sample_rate, target_channels));
        }
        if !channel_selected && sr_in_range && ch > 0 && sample_rate_match.is_none() {
            sample_rate_match = Some((target_sample_rate, ch));
        }
    }
    sample_rate_match
}

/// Resolve the WAV output path for a recording. Empty, or a relative path
/// (bare filename or subdirectory), resolves under the OS temp directory
/// rather than the process's unpredictable current directory; an absolute
/// path is used as-is. Rejects `..` path-traversal components.
fn resolve_wav_path(output_path: &str) -> Result<PathBuf, Error> {
    if output_path.is_empty() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since_epoch| since_epoch.as_secs())
            .unwrap_or(0);
        return Ok(std::env::temp_dir().join(format!("recording-{timestamp}.wav")));
    }

    validate_path(output_path)?;

    let with_wav_extension = |name: &str| -> String {
        if name.to_lowercase().ends_with(".wav") {
            name.to_string()
        } else {
            format!("{name}.wav")
        }
    };

    let path = PathBuf::from(output_path);
    if path.is_absolute() {
        Ok(PathBuf::from(with_wav_extension(output_path)))
    } else {
        Ok(std::env::temp_dir().join(with_wav_extension(output_path)))
    }
}

/// Progress cadence for a recording, or `None` when the caller doesn't want
/// progress events.
fn progress_interval(config: &RecordingConfig) -> Option<Duration> {
    (config.progress_interval > 0)
        .then(|| Duration::from_millis(config.progress_interval as u64).max(MIN_PROGRESS_INTERVAL))
}

/// Everything the audio callback needs. Bundled so the three sample formats
/// share one callback body instead of three near-identical copies.
struct CaptureContext {
    tx: mpsc::Sender<WriterMsg>,
    pool: mpsc::Receiver<Vec<i16>>,
    write_enabled: Arc<AtomicBool>,
    shared: Arc<SharedState>,
    selected_channel: Option<u16>,
    channels: u16,
}

fn bump_peak(shared: &SharedState, peak: u16) {
    let peak = peak as f32 / 32768.0;
    let current = f32::from_bits(shared.peak.load(Ordering::Relaxed));
    if peak > current {
        shared.peak.store(peak.to_bits(), Ordering::Relaxed);
    }
}

/// Builds the input stream for one sample format.
///
/// The callback does no file I/O and takes no locks on the happy path: it
/// converts into a recycled buffer and hands it to the writer thread.
fn build_input_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    ctx: CaptureContext,
    to_i16: fn(T) -> i16,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: cpal::SizedSample + Send + 'static,
{
    let error_shared = Arc::clone(&ctx.shared);
    let err_fn = move |err: cpal::StreamError| {
        log::error!("Audio stream error: {err}");
        // A device that disappears mid-recording just stops calling back.
        // Without this the file would silently end early and `stop` would
        // report success.
        note_capture_error(&error_shared, err.to_string());
    };

    device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            if !ctx.write_enabled.load(Ordering::Relaxed) {
                return;
            }

            let mut buffer = ctx.pool.try_recv().unwrap_or_default();
            buffer.clear();

            let mut peak = 0u16;
            for &sample in wav_samples(data, ctx.selected_channel, ctx.channels) {
                let sample = to_i16(sample);
                peak = peak.max(sample.unsigned_abs());
                buffer.push(sample);
            }

            if buffer.is_empty() {
                return;
            }

            bump_peak(&ctx.shared, peak);
            if ctx.tx.send(WriterMsg::Samples(buffer)).is_err() {
                note_capture_error(&ctx.shared, "the writer thread stopped unexpectedly");
            }
        },
        err_fn,
        None,
    )
}

/// Writes captured samples to disk, off the audio thread.
///
/// Also owns the duration counter: it is derived from the samples that
/// actually reached the file, so it matches the audio exactly and excludes
/// paused time (during which no samples arrive).
#[allow(clippy::too_many_arguments)]
fn writer_thread(
    mut writer: WavWriter<BufWriter<File>>,
    rx: mpsc::Receiver<WriterMsg>,
    pool_tx: mpsc::Sender<Vec<i16>>,
    shared: Arc<SharedState>,
    sink: EventSink,
    sample_rate: u32,
    output_channels: u16,
    progress_every: Option<Duration>,
) {
    let tick = progress_every.unwrap_or(WRITER_IDLE_TICK);
    let frames_per_second = (sample_rate as u64).max(1) * (output_channels.max(1) as u64);
    let mut failed = false;
    let mut last_progress = Instant::now();

    let finalize = |writer: WavWriter<BufWriter<File>>| -> Result<(), Error> {
        writer
            .finalize()
            .map_err(|e| Error::Recording(format!("Failed to finalize WAV: {e}")))
    };

    loop {
        match rx.recv_timeout(tick) {
            Ok(WriterMsg::Samples(mut buffer)) => {
                if !failed {
                    let mut written = 0u64;
                    for &sample in buffer.iter() {
                        if let Err(e) = writer.write_sample(sample) {
                            // Disk full, or a WAV past the 4GB the format can
                            // describe. Either way the file is now truncated
                            // and the app has to hear about it.
                            note_capture_error(&shared, format!("failed writing audio: {e}"));
                            failed = true;
                            break;
                        }
                        written += 1;
                    }

                    if written > 0 {
                        let total =
                            shared.frames_written.fetch_add(written, Ordering::Relaxed) + written;
                        shared
                            .duration_ms
                            .store(total * 1000 / frames_per_second, Ordering::Relaxed);
                    }
                }

                buffer.clear();
                let _ = pool_tx.send(buffer);
            }
            Ok(WriterMsg::Finish(reply)) => {
                let _ = reply.send(finalize(writer));
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Err(e) = finalize(writer) {
                    log::error!("{e}");
                }
                return;
            }
        }

        if let Some(interval) = progress_every {
            if last_progress.elapsed() >= interval {
                last_progress = Instant::now();
                sink.progress(&RecordingProgress {
                    duration_ms: shared.duration_ms.load(Ordering::Relaxed),
                    peak: f32::from_bits(shared.peak.swap(0, Ordering::Relaxed)),
                });
            }
        }
    }
}

fn start_recording_internal(
    config: &RecordingConfig,
    shared: &Arc<SharedState>,
    sink: &EventSink,
    cmd_tx: &mpsc::Sender<RecorderCommand>,
) -> Result<ActiveRecording, Error> {
    if shared.is_recording.load(Ordering::SeqCst) {
        return Err(Error::AlreadyRecording);
    }

    // A denied microphone still opens an input stream on macOS — it just
    // delivers silence. Fail loudly instead of writing an empty file.
    if mic_permission::is_denied() {
        return Err(Error::PermissionDenied);
    }

    let host = cpal::default_host();
    let device = find_input_device(&host, config.device_id.as_deref())?;
    let available_channels = device_channel_count(&device);
    let selected_channel = resolve_channel(config.channel_id.as_deref(), available_channels)?;

    // Get the device's default/supported configuration
    let supported_config = device
        .default_input_config()
        .map_err(|e| Error::Recording(format!("Failed to get device config: {e}")))?;

    // Try to use quality preset settings, fall back to device defaults
    let target_sample_rate = config.quality.sample_rate();
    let target_channels = match selected_channel {
        // A single channel can only be picked out of a stream that carries it,
        // so capture everything the device offers and drop the rest on write.
        Some(_) => available_channels,
        None => config.quality.channels(),
    };

    // Check if device supports the target configuration
    let supported_configs = device.supported_input_configs();
    let negotiated = supported_configs.ok().and_then(|configs| {
        negotiate_config(
            configs.map(|cfg| {
                (
                    cfg.min_sample_rate().0,
                    cfg.max_sample_rate().0,
                    cfg.channels(),
                )
            }),
            target_sample_rate,
            target_channels,
            selected_channel.is_some(),
        )
    });

    let (sample_rate, channels) = match negotiated {
        Some((sr, ch)) => {
            log::info!(
                "Using quality preset: {sr}Hz, {ch} channels (target was {target_sample_rate}Hz, {target_channels} channels)"
            );
            (sr, ch)
        }
        None => {
            if let Some(index) = selected_channel {
                return Err(Error::InvalidChannel(format!(
                    "'{index}' — no supported input configuration offers {target_channels} channel(s) at {target_sample_rate}Hz"
                )));
            }
            log::warn!(
                "Quality preset not supported ({target_sample_rate}Hz, {target_channels} ch), using device defaults"
            );
            (
                supported_config.sample_rate().0,
                supported_config.channels(),
            )
        }
    };

    if channels == 0 {
        return Err(Error::UnsupportedFormat);
    }
    if !matches!(
        supported_config.sample_format(),
        SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16
    ) {
        return Err(Error::UnsupportedFormat);
    }
    debug_assert!(selected_channel.map_or(true, |index| index < channels));

    // Only the selected channel is written, so the file becomes mono
    let output_channels = if selected_channel.is_some() {
        1
    } else {
        channels
    };

    log::info!(
        "Recording config: {sample_rate}Hz, {channels} channels, format: {:?}",
        supported_config.sample_format()
    );

    // Build stream config with our target settings
    let cpal_config = StreamConfig {
        channels,
        sample_rate: cpal::SampleRate(sample_rate),
        buffer_size: cpal::BufferSize::Default,
    };

    // Create output file path
    let path = resolve_wav_path(&config.output_path)?;
    let file_path = path.to_string_lossy().to_string();

    // Ensure parent directory exists
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let spec = WavSpec {
        channels: output_channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };

    let writer = WavWriter::create(&path, spec)
        .map_err(|e| Error::Recording(format!("Failed to create WAV file: {e}")))?;

    // Clear anything left over from the previous recording before the first
    // sample can land.
    *lock(&shared.capture_error, "recorder")? = None;
    *lock(&shared.last_result, "recorder")? = None;
    shared.frames_written.store(0, Ordering::SeqCst);
    shared.duration_ms.store(0, Ordering::SeqCst);
    shared.peak.store(0, Ordering::SeqCst);

    let (writer_tx, writer_rx) = mpsc::channel::<WriterMsg>();
    let (pool_tx, pool_rx) = mpsc::channel::<Vec<i16>>();
    let writer_shared = Arc::clone(shared);
    let writer_sink = sink.clone();
    let progress_every = progress_interval(config);
    let writer_thread_handle = thread::spawn(move || {
        writer_thread(
            writer,
            writer_rx,
            pool_tx,
            writer_shared,
            writer_sink,
            sample_rate,
            output_channels,
            progress_every,
        );
    });

    let writer_handle = WriterHandle {
        tx: Some(writer_tx),
        thread: Some(writer_thread_handle),
    };

    let write_enabled = Arc::new(AtomicBool::new(true));
    let ctx = CaptureContext {
        tx: writer_handle
            .sender()
            .ok_or_else(|| Error::Recording("Writer thread not available".to_string()))?,
        pool: pool_rx,
        write_enabled: Arc::clone(&write_enabled),
        shared: Arc::clone(shared),
        selected_channel,
        channels,
    };

    let stream = match supported_config.sample_format() {
        SampleFormat::F32 => build_input_stream(&device, &cpal_config, ctx, |sample: f32| {
            (sample.clamp(-1.0, 1.0) * 32767.0) as i16
        }),
        SampleFormat::I16 => build_input_stream(&device, &cpal_config, ctx, |sample: i16| sample),
        SampleFormat::U16 => build_input_stream(&device, &cpal_config, ctx, |sample: u16| {
            (sample as i32 - 32768) as i16
        }),
        // Ruled out above, before the file existed.
        _ => return Err(Error::UnsupportedFormat),
    }
    .map_err(|e| Error::Recording(format!("Failed to build audio stream: {e}")))?;

    stream
        .play()
        .map_err(|e| Error::Recording(format!("Failed to start audio stream: {e}")))?;

    // Update shared state
    let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
    shared.is_recording.store(true, Ordering::SeqCst);
    shared.is_paused.store(false, Ordering::SeqCst);
    shared
        .sample_rate
        .store(sample_rate as u64, Ordering::SeqCst);
    shared
        .channels
        .store(output_channels as u64, Ordering::SeqCst);
    *lock(&shared.output_path, "recorder")? = Some(file_path);

    log::info!("Recording started: {sample_rate}Hz, {output_channels} channels");

    let cancel_watcher = (config.max_duration > 0).then(|| {
        let (cancel_tx, cancel_rx) = mpsc::channel();
        spawn_max_duration_watcher(
            shared,
            cmd_tx,
            cancel_rx,
            generation,
            Duration::from_secs(config.max_duration as u64),
        );
        cancel_tx
    });

    Ok(ActiveRecording {
        stream: Some(stream),
        writer: writer_handle,
        write_enabled,
        _cancel_watcher: cancel_watcher,
    })
}

/// Auto-stops a recording after `duration`, unless it's already stopped or a
/// newer recording (different `generation`) has started by then.
///
/// `cancel` returns early — rather than sleeping out the full duration — as
/// soon as the recording it belongs to is dropped, so a cancelled hour-long
/// limit doesn't leave a thread parked for an hour.
fn spawn_max_duration_watcher(
    shared: &Arc<SharedState>,
    cmd_tx: &mpsc::Sender<RecorderCommand>,
    cancel: mpsc::Receiver<()>,
    generation: u64,
    duration: Duration,
) {
    let shared = Arc::clone(shared);
    let cmd_tx = cmd_tx.clone();
    thread::spawn(move || {
        // Only a timeout means "still running when the limit hit"; anything
        // else means the recording ended first.
        if cancel.recv_timeout(duration) != Err(mpsc::RecvTimeoutError::Timeout) {
            return;
        }
        if shared.is_recording.load(Ordering::SeqCst)
            && shared.generation.load(Ordering::SeqCst) == generation
        {
            let _ = cmd_tx.send(RecorderCommand::AutoStop);
        }
    });
}

fn stop_recording_internal(
    shared: &Arc<SharedState>,
    sink: &EventSink,
    active: &mut Option<ActiveRecording>,
) -> Result<RecordingResult, Error> {
    if !shared.is_recording.load(Ordering::SeqCst) {
        return Err(Error::NotRecording);
    }

    // Stop the microphone first so no further samples are queued, then let
    // the writer drain what it already has before finalizing.
    let finalize_result = match active.take() {
        Some(mut recording) => {
            recording.stop_stream();
            recording.writer.finish()
        }
        None => Ok(()),
    };

    let duration_ms = shared.duration_ms.load(Ordering::SeqCst);
    let sample_rate = shared.sample_rate.load(Ordering::SeqCst) as u32;
    let channels = shared.channels.load(Ordering::SeqCst) as u16;
    let output_path = lock(&shared.output_path, "recorder")?
        .take()
        .unwrap_or_default();

    // Get file size
    let file_size = std::fs::metadata(&output_path)
        .map(|m| m.len())
        .unwrap_or(0);

    // Reset state
    shared.is_recording.store(false, Ordering::SeqCst);
    shared.is_paused.store(false, Ordering::SeqCst);
    shared.duration_ms.store(0, Ordering::SeqCst);
    shared.frames_written.store(0, Ordering::SeqCst);
    shared.peak.store(0, Ordering::SeqCst);
    sink.state_change(&snapshot(shared));

    finalize_result?;

    // A capture failure means the file on disk is short: say so, and say
    // where the partial recording is, instead of reporting success.
    if let Some(reason) = lock(&shared.capture_error, "recorder")?.take() {
        return Err(Error::CaptureFailed(format!(
            "{reason}; partial recording kept at {output_path}"
        )));
    }

    log::info!("Recording stopped: {output_path} ({duration_ms}ms)");

    let result = RecordingResult {
        file_path: output_path,
        duration_ms,
        file_size,
        sample_rate,
        channels,
    };
    sink.finished(&result);
    Ok(result)
}

/// Access to the audio-recorder APIs.
pub struct AudioRecorder<R: Runtime> {
    shared: Arc<SharedState>,
    cmd_tx: mpsc::Sender<RecorderCommand>,
    _thread_handle: Mutex<Option<JoinHandle<()>>>,
    _runtime: PhantomData<fn() -> R>,
}

impl<R: Runtime> AudioRecorder<R> {
    /// Sends a command to the recording thread and waits for its reply.
    ///
    /// Bounded on both ends: a wedged audio driver surfaces as an error
    /// instead of parking the caller (and its runtime worker) forever.
    fn request<T>(
        &self,
        make: impl FnOnce(mpsc::Sender<Result<T, Error>>) -> RecorderCommand,
    ) -> crate::Result<T> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.cmd_tx
            .send(make(reply_tx))
            .map_err(|_| Error::Recording("Recording thread not available".to_string()))?;

        reply_rx.recv_timeout(COMMAND_TIMEOUT).map_err(|_| {
            Error::Recording("The recording thread did not respond in time".to_string())
        })?
    }

    /// Start recording audio
    pub fn start_recording(&self, config: RecordingConfig) -> crate::Result<()> {
        self.request(|reply| RecorderCommand::Start(Box::new(config), reply))
    }

    /// Stop recording and return the result
    pub fn stop_recording(&self) -> crate::Result<RecordingResult> {
        match self.request(RecorderCommand::Stop) {
            // Nothing is recording — but a `max_duration` limit may have
            // ended one for us, and that result is still owed to the caller.
            Err(Error::NotRecording) => lock(&self.shared.last_result, "recorder")?
                .take()
                .ok_or(Error::NotRecording),
            other => other,
        }
    }

    /// Pause recording
    pub fn pause_recording(&self) -> crate::Result<()> {
        self.request(RecorderCommand::Pause)
    }

    /// Resume recording
    pub fn resume_recording(&self) -> crate::Result<()> {
        self.request(RecorderCommand::Resume)
    }

    /// Get current recording status
    pub fn get_status(&self) -> crate::Result<RecordingStatus> {
        Ok(snapshot(&self.shared))
    }

    /// List available audio input devices
    pub fn get_devices(&self) -> crate::Result<AudioDevicesResponse> {
        let host = cpal::default_host();
        let default_device = host.default_input_device();
        let default_name = default_device.as_ref().and_then(|d| d.name().ok());

        let devices = host
            .input_devices()
            .map_err(|e| Error::Recording(format!("Failed to enumerate devices: {e}")))?;

        let mut result = Vec::new();
        for device in devices {
            if let Ok(name) = device.name() {
                let is_default = default_name.as_ref().map(|n| n == &name).unwrap_or(false);
                result.push(AudioDevice {
                    id: name.clone(),
                    name,
                    is_default,
                });
            }
        }

        Ok(AudioDevicesResponse { devices: result })
    }

    /// List the input channels of an audio device
    pub fn get_channels(&self, device_id: Option<String>) -> crate::Result<AudioChannelsResponse> {
        let host = cpal::default_host();
        let device = find_input_device(&host, device_id.as_deref())?;

        let channels = (0..device_channel_count(&device))
            .map(|index| AudioChannel {
                id: index.to_string(),
                name: format!("Channel {}", index + 1),
                is_default: index == 0,
            })
            .collect();

        Ok(AudioChannelsResponse { channels })
    }

    /// Check microphone permission.
    ///
    /// Honest on macOS, where a denied app records silence rather than
    /// failing; permissive on Windows and Linux, which have no per-app gate
    /// this plugin can query.
    pub fn check_permission(&self) -> crate::Result<PermissionStatus> {
        Ok(mic_permission::status())
    }

    /// Request microphone permission, prompting on macOS when the user has
    /// not answered yet.
    pub fn request_permission(&self) -> crate::Result<PermissionStatus> {
        Ok(mic_permission::request())
    }
}

impl<R: Runtime> Drop for AudioRecorder<R> {
    fn drop(&mut self) {
        // Send shutdown command
        let _ = self.cmd_tx.send(RecorderCommand::Shutdown);
        // Wait for thread to finish
        if let Ok(mut guard) = self._thread_handle.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> RecordingConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn test_resolve_channel_none() {
        assert_eq!(resolve_channel(None, 2).unwrap(), None);
    }

    #[test]
    fn test_resolve_channel_selected() {
        assert_eq!(resolve_channel(Some("0"), 2).unwrap(), Some(0));
        assert_eq!(resolve_channel(Some("1"), 2).unwrap(), Some(1));
    }

    #[test]
    fn test_resolve_channel_invalid() {
        assert!(matches!(
            resolve_channel(Some("2"), 2),
            Err(Error::InvalidChannel(_))
        ));
        assert!(matches!(
            resolve_channel(Some("abc"), 2),
            Err(Error::InvalidChannel(_))
        ));
    }

    #[test]
    fn test_wav_samples_all_channels() {
        let data = [1, 2, 3, 4];
        let samples: Vec<_> = wav_samples(&data, None, 2).copied().collect();
        assert_eq!(samples, vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_negotiate_config_exact_match_preferred() {
        let configs = [(44100, 48000, 2), (16000, 48000, 8)];
        // Both configs cover 44100Hz; the one with the target channel count wins.
        assert_eq!(
            negotiate_config(configs.into_iter(), 44100, 8, true),
            Some((44100, 8))
        );
    }

    #[test]
    fn test_negotiate_config_no_channel_selected_falls_back_to_sample_rate() {
        // No config offers 8 channels at all; without a channel selected,
        // matching just the sample rate is an acceptable fallback.
        let configs = [(44100, 48000, 2)];
        assert_eq!(
            negotiate_config(configs.into_iter(), 44100, 8, false),
            Some((44100, 2))
        );
    }

    #[test]
    fn test_negotiate_config_channel_selected_rejects_narrower_fallback() {
        // Same input as above, but with a channel selected: falling back to
        // the 2-channel config would silently point the selected index at a
        // different physical channel, so this must return None instead.
        let configs = [(44100, 48000, 2)];
        assert_eq!(negotiate_config(configs.into_iter(), 44100, 8, true), None);
    }

    #[test]
    fn test_negotiate_config_no_sample_rate_match() {
        let configs = [(8000, 16000, 2)];
        assert_eq!(negotiate_config(configs.into_iter(), 44100, 2, false), None);
    }

    #[test]
    fn test_negotiate_config_ignores_zero_channel_configs() {
        // A device reporting a 0-channel config must never become the
        // fallback: `wav_samples` would divide by it.
        let configs = [(44100, 48000, 0), (44100, 48000, 2)];
        assert_eq!(
            negotiate_config(configs.into_iter(), 44100, 8, false),
            Some((44100, 2))
        );
    }

    #[test]
    fn test_wav_samples_selected_channel() {
        // Two interleaved frames: [left, right, left, right]
        let data = [1, 2, 3, 4];
        let left: Vec<_> = wav_samples(&data, Some(0), 2).copied().collect();
        let right: Vec<_> = wav_samples(&data, Some(1), 2).copied().collect();
        assert_eq!(left, vec![1, 3]);
        assert_eq!(right, vec![2, 4]);
    }

    #[test]
    fn test_resolve_wav_path_empty_goes_to_temp_dir() {
        let path = resolve_wav_path("").unwrap();
        assert_eq!(path.parent().unwrap(), std::env::temp_dir());
        assert_eq!(path.extension().unwrap(), "wav");
    }

    #[test]
    fn test_resolve_wav_path_bare_filename_goes_to_temp_dir() {
        let path = resolve_wav_path("my-recording").unwrap();
        assert_eq!(path, std::env::temp_dir().join("my-recording.wav"));
    }

    #[test]
    fn test_resolve_wav_path_relative_subdir_goes_to_temp_dir_not_cwd() {
        // A relative path with a subdirectory used to be treated as "the
        // full path, use as-is" and resolved against the process's CWD.
        let path = resolve_wav_path("myfolder/myrecording").unwrap();
        assert_eq!(path, std::env::temp_dir().join("myfolder/myrecording.wav"));
    }

    #[test]
    fn test_resolve_wav_path_absolute_used_as_is() {
        let path = resolve_wav_path("/custom/path/recording").unwrap();
        assert_eq!(path, PathBuf::from("/custom/path/recording.wav"));
    }

    #[test]
    fn test_resolve_wav_path_does_not_double_extension() {
        let path = resolve_wav_path("/custom/path/recording.wav").unwrap();
        assert_eq!(path, PathBuf::from("/custom/path/recording.wav"));
    }

    #[test]
    fn test_resolve_wav_path_rejects_traversal() {
        assert!(matches!(
            resolve_wav_path("../escape"),
            Err(Error::InvalidPath(_))
        ));
        assert!(matches!(
            resolve_wav_path("/absolute/../../escape"),
            Err(Error::InvalidPath(_))
        ));
    }

    #[test]
    fn progress_is_off_by_default_and_clamped_when_on() {
        assert_eq!(progress_interval(&config(r#"{"outputPath":"x"}"#)), None);
        assert_eq!(
            progress_interval(&config(r#"{"outputPath":"x","progressInterval":100}"#)),
            Some(Duration::from_millis(100))
        );
        // A caller asking for 1ms would flood the IPC channel.
        assert_eq!(
            progress_interval(&config(r#"{"outputPath":"x","progressInterval":1}"#)),
            Some(MIN_PROGRESS_INTERVAL)
        );
    }

    #[test]
    fn writer_derives_duration_from_the_samples_that_reached_the_file() {
        let dir = std::env::temp_dir().join(format!("ar-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("duration.wav");
        let writer = WavWriter::create(
            &path,
            WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();

        let shared = Arc::new(SharedState::default());
        let (tx, rx) = mpsc::channel();
        let (pool_tx, _pool_rx) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            writer_thread(
                writer,
                rx,
                pool_tx,
                thread_shared,
                EventSink::noop(),
                16_000,
                1,
                None,
            );
        });

        // Half a second of mono audio at 16kHz.
        tx.send(WriterMsg::Samples(vec![0i16; 8_000])).unwrap();
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(WriterMsg::Finish(reply_tx)).unwrap();
        reply_rx.recv().unwrap().unwrap();
        handle.join().unwrap();

        assert_eq!(shared.duration_ms.load(Ordering::SeqCst), 500);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writer_reports_a_failed_write_instead_of_swallowing_it() {
        // A one-channel WAV that only accepts 8-bit samples: writing an i16
        // into it fails the same way a full disk does.
        let dir = std::env::temp_dir().join(format!("ar-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("failure.wav");
        let writer = WavWriter::create(
            &path,
            WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 8,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();

        let shared = Arc::new(SharedState::default());
        let (tx, rx) = mpsc::channel();
        let (pool_tx, _pool_rx) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            writer_thread(
                writer,
                rx,
                pool_tx,
                thread_shared,
                EventSink::noop(),
                16_000,
                1,
                None,
            );
        });

        tx.send(WriterMsg::Samples(vec![i16::MAX; 16])).unwrap();
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(WriterMsg::Finish(reply_tx)).unwrap();
        let _ = reply_rx.recv().unwrap();
        handle.join().unwrap();

        assert!(
            shared.capture_error.lock().unwrap().is_some(),
            "a rejected sample must be reported, not ignored"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn writer_recycles_buffers_instead_of_allocating_per_callback() {
        let dir = std::env::temp_dir().join(format!("ar-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recycle.wav");
        let writer = WavWriter::create(
            &path,
            WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();

        let shared = Arc::new(SharedState::default());
        let (tx, rx) = mpsc::channel();
        let (pool_tx, pool_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            writer_thread(
                writer,
                rx,
                pool_tx,
                shared,
                EventSink::noop(),
                16_000,
                1,
                None,
            );
        });

        tx.send(WriterMsg::Samples(vec![1i16; 64])).unwrap();
        let recycled = pool_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(recycled.is_empty(), "recycled buffers arrive cleared");
        assert!(
            recycled.capacity() >= 64,
            "recycled buffers keep their capacity so the callback stops allocating"
        );

        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(WriterMsg::Finish(reply_tx)).unwrap();
        reply_rx.recv().unwrap().unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_max_duration_watcher_stops_the_still_active_recording() {
        let shared = Arc::new(SharedState::default());
        shared.is_recording.store(true, Ordering::SeqCst);
        let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        let (_cancel_tx, cancel_rx) = mpsc::channel();

        spawn_max_duration_watcher(
            &shared,
            &tx,
            cancel_rx,
            generation,
            Duration::from_millis(5),
        );

        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Ok(RecorderCommand::AutoStop)
        ));
    }

    #[test]
    fn test_max_duration_watcher_is_a_noop_after_manual_stop() {
        let shared = Arc::new(SharedState::default());
        shared.is_recording.store(true, Ordering::SeqCst);
        let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        let (_cancel_tx, cancel_rx) = mpsc::channel();

        spawn_max_duration_watcher(
            &shared,
            &tx,
            cancel_rx,
            generation,
            Duration::from_millis(5),
        );
        shared.is_recording.store(false, Ordering::SeqCst);

        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn test_max_duration_watcher_is_a_noop_after_a_newer_recording_starts() {
        let shared = Arc::new(SharedState::default());
        shared.is_recording.store(true, Ordering::SeqCst);
        let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        let (_cancel_tx, cancel_rx) = mpsc::channel();

        spawn_max_duration_watcher(
            &shared,
            &tx,
            cancel_rx,
            generation,
            Duration::from_millis(5),
        );
        // A new recording started (and is still active) before the watcher fired.
        shared.generation.fetch_add(1, Ordering::SeqCst);

        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn max_duration_watcher_exits_immediately_when_its_recording_ends() {
        let shared = Arc::new(SharedState::default());
        shared.is_recording.store(true, Ordering::SeqCst);
        let generation = shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = mpsc::channel();
        let (cancel_tx, cancel_rx) = mpsc::channel();

        // An hour-long limit that must not park a thread for an hour.
        spawn_max_duration_watcher(
            &shared,
            &tx,
            cancel_rx,
            generation,
            Duration::from_secs(3600),
        );
        drop(cancel_tx);

        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_err(),
            "a cancelled watcher must not send a stop"
        );
    }

    #[test]
    fn peak_tracks_the_loudest_sample_since_the_last_read() {
        let shared = SharedState::default();
        bump_peak(&shared, 16_384);
        bump_peak(&shared, 8_192);
        assert!((f32::from_bits(shared.peak.load(Ordering::Relaxed)) - 0.5).abs() < 1e-6);

        // Reading clears it, so the next event reports the next window only.
        shared.peak.swap(0, Ordering::Relaxed);
        bump_peak(&shared, 8_192);
        assert!((f32::from_bits(shared.peak.load(Ordering::Relaxed)) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn snapshot_reports_idle_paused_and_recording() {
        let shared = SharedState::default();
        assert_eq!(snapshot(&shared).state, RecordingState::Idle);

        shared.is_recording.store(true, Ordering::SeqCst);
        assert_eq!(snapshot(&shared).state, RecordingState::Recording);

        shared.is_paused.store(true, Ordering::SeqCst);
        assert_eq!(snapshot(&shared).state, RecordingState::Paused);
    }

    #[test]
    fn poisoned_state_is_an_error_not_a_panic() {
        let mutex = Mutex::new(0);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = mutex.lock().unwrap();
            panic!("boom");
        }));

        assert!(matches!(lock(&mutex, "recorder"), Err(Error::Recording(_))));
    }
}
