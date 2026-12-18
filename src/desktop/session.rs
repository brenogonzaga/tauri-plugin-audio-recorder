use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use cpal::traits::StreamTrait;

use super::capture::{open_stream, CaptureLinks};
use super::device::{capture_format, find_input_device};
use super::events::EventSink;
use super::status::{lock, SharedStatus};
use super::writer::{WriterHandle, WriterLinks, WriterOptions};
use crate::error::{Error, Result};
use crate::mic_permission;
use crate::models::{RecordingConfig, RecordingResult, RecordingState};
use crate::paths::resolve_wav_path;

pub type Reply<T> = mpsc::Sender<Result<T>>;

pub enum RecorderCommand {
    Start(Box<RecordingConfig>, Reply<()>),
    Stop(Reply<RecordingResult>),
    Pause(Reply<()>),
    Resume(Reply<()>),
    /// The recording with this id reached its limit or broke down.
    AutoStop(u64),
    Shutdown,
}

/// Lets the capture and writer threads end a recording on their own.
///
/// Carries the recording's id, so a signal that is still queued when the app
/// stops and starts again cannot end the wrong recording.
#[derive(Clone)]
pub struct EndSignal {
    recording: u64,
    commands: mpsc::Sender<RecorderCommand>,
    failure: Arc<Mutex<Option<String>>>,
}

impl EndSignal {
    pub fn new(recording: u64, commands: mpsc::Sender<RecorderCommand>) -> Self {
        Self {
            recording,
            commands,
            failure: Arc::default(),
        }
    }

    /// The recording has everything it was asked for.
    pub fn completed(&self) {
        let _ = self
            .commands
            .send(RecorderCommand::AutoStop(self.recording));
    }

    /// The recording cannot continue. Only the first reason is kept; a dead
    /// device may go on reporting errors until its stream is closed.
    pub fn failed(&self, reason: impl Into<String>) {
        let mut failure = lock(&self.failure);
        if failure.is_none() {
            *failure = Some(reason.into());
            self.completed();
        }
    }

    pub fn failure(&self) -> Option<String> {
        lock(&self.failure).clone()
    }
}

/// Everything a live recording owns.
struct ActiveRecording {
    id: u64,
    /// Declared before the writer so the microphone is released first.
    stream: cpal::Stream,
    writer: WriterHandle,
    capturing: Arc<AtomicBool>,
    end: EndSignal,
    path: PathBuf,
    sample_rate: u32,
    channels: u16,
}

impl ActiveRecording {
    fn set_capturing(&self, capturing: bool) {
        self.capturing.store(capturing, Ordering::SeqCst);
    }

    /// Releases the microphone and finalizes the file.
    fn finish(mut self, duration_ms: impl FnOnce() -> u64) -> Result<RecordingResult> {
        self.set_capturing(false);
        // Dropping the stream alone is not enough: on macOS (cpal 0.15) its
        // device-disconnect listener holds a clone, so the input device would
        // stay open and the mic-in-use indicator lit for the app's lifetime.
        if let Err(e) = self.stream.pause() {
            log::warn!("Failed to stop audio stream: {e}");
        }
        let finalized = self.writer.finish().map_err(|e| e.to_string());

        let path = self.path.to_string_lossy().into_owned();
        if let Some(reason) = self.end.failure().or(finalized.err()) {
            return Err(Error::CaptureFailed(format!(
                "{reason}; partial recording kept at {path}"
            )));
        }
        Ok(RecordingResult {
            file_size: std::fs::metadata(&self.path)?.len(),
            file_path: path,
            duration_ms: duration_ms(),
            sample_rate: self.sample_rate,
            channels: self.channels,
        })
    }
}

/// Runs on its own thread, which owns the non-`Send` cpal types.
pub struct Recorder {
    status: Arc<SharedStatus>,
    sink: EventSink,
    commands: mpsc::Sender<RecorderCommand>,
    active: Option<ActiveRecording>,
    /// Outcome of a recording that ended on its own, still owed to the next
    /// `stop_recording()`.
    uncollected: Option<Result<RecordingResult>>,
    last_id: u64,
}

impl Recorder {
    pub fn new(
        status: Arc<SharedStatus>,
        sink: EventSink,
        commands: mpsc::Sender<RecorderCommand>,
    ) -> Self {
        Self {
            status,
            sink,
            commands,
            active: None,
            uncollected: None,
            last_id: 0,
        }
    }

    pub fn run(mut self, commands: mpsc::Receiver<RecorderCommand>) {
        while let Ok(command) = commands.recv() {
            match command {
                RecorderCommand::Start(config, reply) => {
                    let _ = reply.send(self.start(&config));
                }
                RecorderCommand::Stop(reply) => {
                    let _ = reply.send(self.stop());
                }
                RecorderCommand::Pause(reply) => {
                    let _ = reply.send(self.set_paused(true));
                }
                RecorderCommand::Resume(reply) => {
                    let _ = reply.send(self.set_paused(false));
                }
                RecorderCommand::AutoStop(id) => self.auto_stop(id),
                RecorderCommand::Shutdown => break,
            }
        }
        if let Some(recording) = self.active.take() {
            let _ = recording.finish(|| 0);
        }
    }

    fn start(&mut self, config: &RecordingConfig) -> Result<()> {
        if self.active.is_some() {
            return Err(Error::AlreadyRecording);
        }
        let path = resolve_wav_path(&config.output_path)?;

        // A denied microphone still opens an input stream on macOS — it just
        // delivers silence. Fail loudly instead of writing an empty file.
        if mic_permission::is_denied() {
            return Err(Error::PermissionDenied);
        }

        self.last_id += 1;
        let recording = self.open(self.last_id, config, path)?;
        self.uncollected = None;
        self.active = Some(recording);
        self.sink.state_change(&self.status.snapshot());
        Ok(())
    }

    fn open(&self, id: u64, config: &RecordingConfig, path: PathBuf) -> Result<ActiveRecording> {
        let device = find_input_device(config.device_id.as_deref())?;
        let format = capture_format(&device, config.quality, config.channel_id.as_deref())?;
        let sample_rate = format.stream.sample_rate().0;
        let channels = format.output_channels();

        let end = EndSignal::new(id, self.commands.clone());
        let capturing = Arc::new(AtomicBool::new(true));
        let (writer_tx, writer_rx) = mpsc::channel();
        let (pool_tx, pool_rx) = mpsc::channel();

        // Opened before the file is created: a device that refuses to open
        // must not cost the user a recording already at that path.
        let stream = open_stream(
            &device,
            &format,
            CaptureLinks {
                writer: writer_tx.clone(),
                pool: pool_rx,
                capturing: Arc::clone(&capturing),
                end: end.clone(),
            },
        )?;

        create_parent_dir(&path)?;
        let writer = WriterHandle::spawn(
            &path,
            WriterOptions {
                sample_rate,
                channels,
                max_duration: config.max_duration,
                progress_interval: config.progress_interval,
            },
            WriterLinks {
                pool: pool_tx,
                capturing: Arc::clone(&capturing),
                status: Arc::clone(&self.status),
                sink: self.sink.clone(),
                end: end.clone(),
            },
            (writer_tx, writer_rx),
        )?;

        self.status.begin(path.to_string_lossy().into_owned());
        if let Err(e) = stream.play() {
            self.status.end();
            drop(writer);
            let _ = std::fs::remove_file(&path);
            return Err(Error::Recording(format!(
                "Failed to start audio stream: {e}"
            )));
        }

        log::info!("Recording started: {}", path.display());
        Ok(ActiveRecording {
            id,
            stream,
            writer,
            capturing,
            end,
            path,
            sample_rate,
            channels,
        })
    }

    fn stop(&mut self) -> Result<RecordingResult> {
        let Some(recording) = self.active.take() else {
            return self.uncollected.take().unwrap_or(Err(Error::NotRecording));
        };

        let outcome = recording.finish(|| self.status.duration_ms());
        self.status.end();
        self.sink.state_change(&self.status.snapshot());
        if let Ok(result) = &outcome {
            log::info!("Recording finished: {}", result.file_path);
            self.sink.finished(result);
        }
        outcome
    }

    fn auto_stop(&mut self, id: u64) {
        if self.active.as_ref().map(|recording| recording.id) != Some(id) {
            return;
        }
        let outcome = self.stop();
        if let Err(e) = &outcome {
            log::error!("{e}");
            self.sink.error(e);
        }
        self.uncollected = Some(outcome);
    }

    /// Idempotent: pausing a paused recording is not an error.
    fn set_paused(&mut self, paused: bool) -> Result<()> {
        let recording = self.active.as_ref().ok_or(Error::NotRecording)?;
        recording.set_capturing(!paused);

        let state = if paused {
            RecordingState::Paused
        } else {
            RecordingState::Recording
        };
        if self.status.snapshot().state != state {
            self.status.set_state(state);
            self.sink.state_change(&self.status.snapshot());
        }
        Ok(())
    }
}

fn create_parent_dir(path: &Path) -> Result<()> {
    match path.parent() {
        Some(parent) => Ok(std::fs::create_dir_all(parent)?),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_failure_is_reported_and_signalled() {
        let (tx, rx) = mpsc::channel();
        let end = EndSignal::new(7, tx);
        assert_eq!(end.failure(), None);

        end.failed("unplugged");
        end.failed("still unplugged");

        assert_eq!(end.failure().as_deref(), Some("unplugged"));
        assert!(matches!(rx.try_recv(), Ok(RecorderCommand::AutoStop(7))));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn commands_without_a_recording_are_rejected() {
        let (tx, _rx) = mpsc::channel();
        let (sink, events) = EventSink::recording();
        let mut recorder = Recorder::new(Arc::default(), sink, tx);

        assert!(matches!(recorder.stop(), Err(Error::NotRecording)));
        assert!(matches!(
            recorder.set_paused(true),
            Err(Error::NotRecording)
        ));
        // A signal that outlived its recording has nothing left to end.
        recorder.auto_stop(1);
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn a_recording_that_ended_on_its_own_is_collected_once() {
        let (tx, _rx) = mpsc::channel();
        let (sink, _events) = EventSink::recording();
        let mut recorder = Recorder::new(Arc::default(), sink, tx);
        recorder.uncollected = Some(Err(Error::CaptureFailed("unplugged".into())));

        assert!(matches!(recorder.stop(), Err(Error::CaptureFailed(_))));
        assert!(matches!(recorder.stop(), Err(Error::NotRecording)));
    }
}
