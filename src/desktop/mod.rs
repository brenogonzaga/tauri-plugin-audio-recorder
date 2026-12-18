use std::marker::PhantomData;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::de::DeserializeOwned;
use tauri::{plugin::PluginApi, AppHandle, Runtime};

use crate::error::{Error, Result};
use crate::mic_permission;
use crate::models::*;

mod capture;
mod device;
mod events;
mod session;
mod status;
mod writer;

use events::EventSink;
use session::{Recorder, RecorderCommand, Reply};
use status::{lock, SharedStatus};

/// How long a command waits for the recording thread before deciding it is
/// wedged. Without a bound, a driver stuck inside cpal would hold the caller
/// (and its runtime worker) forever.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

pub fn init<R: Runtime, C: DeserializeOwned>(
    app: &AppHandle<R>,
    _api: PluginApi<R, C>,
) -> Result<AudioRecorder<R>> {
    let status = Arc::new(SharedStatus::default());
    let (commands, rx) = mpsc::channel();

    let recorder_status = Arc::clone(&status);
    let recorder_commands = commands.clone();
    let sink = EventSink::new(app);
    let thread = thread::spawn(move || {
        Recorder::new(recorder_status, sink, recorder_commands).run(rx);
    });

    Ok(AudioRecorder {
        status,
        commands,
        thread: Mutex::new(Some(thread)),
        _runtime: PhantomData,
    })
}

/// Access to the audio-recorder APIs.
pub struct AudioRecorder<R: Runtime> {
    status: Arc<SharedStatus>,
    commands: mpsc::Sender<RecorderCommand>,
    thread: Mutex<Option<JoinHandle<()>>>,
    _runtime: PhantomData<fn() -> R>,
}

impl<R: Runtime> AudioRecorder<R> {
    /// Sends a command to the recording thread and waits for its reply.
    fn request<T>(&self, command: impl FnOnce(Reply<T>) -> RecorderCommand) -> Result<T> {
        let (reply, response) = mpsc::channel();
        self.commands
            .send(command(reply))
            .map_err(|_| Error::Recording("Recording thread not available".to_string()))?;

        response.recv_timeout(COMMAND_TIMEOUT).map_err(|_| {
            Error::Recording("The recording thread did not respond in time".to_string())
        })?
    }

    /// Start recording audio
    pub fn start_recording(&self, config: RecordingConfig) -> Result<()> {
        self.request(|reply| RecorderCommand::Start(Box::new(config), reply))
    }

    /// Stop recording and return the result.
    ///
    /// Also returns, once, the outcome of a recording that already ended on
    /// its own because of `max_duration` or a capture failure.
    pub fn stop_recording(&self) -> Result<RecordingResult> {
        self.request(RecorderCommand::Stop)
    }

    /// Pause recording
    pub fn pause_recording(&self) -> Result<()> {
        self.request(RecorderCommand::Pause)
    }

    /// Resume recording
    pub fn resume_recording(&self) -> Result<()> {
        self.request(RecorderCommand::Resume)
    }

    /// Get current recording status
    pub fn get_status(&self) -> Result<RecordingStatus> {
        Ok(self.status.snapshot())
    }

    /// List available audio input devices
    pub fn get_devices(&self) -> Result<AudioDevicesResponse> {
        device::list_devices().map(|devices| AudioDevicesResponse { devices })
    }

    /// List the input channels of an audio device
    pub fn get_channels(&self, device_id: Option<String>) -> Result<AudioChannelsResponse> {
        device::list_channels(device_id.as_deref())
            .map(|channels| AudioChannelsResponse { channels })
    }

    /// Check microphone permission.
    ///
    /// Honest on macOS, where a denied app records silence rather than
    /// failing; permissive on Windows and Linux, which have no per-app gate
    /// this plugin can query.
    pub fn check_permission(&self) -> Result<PermissionStatus> {
        Ok(mic_permission::status())
    }

    /// Request microphone permission, prompting on macOS when the user has
    /// not answered yet.
    pub fn request_permission(&self) -> Result<PermissionStatus> {
        Ok(mic_permission::request())
    }
}

impl<R: Runtime> Drop for AudioRecorder<R> {
    fn drop(&mut self) {
        let _ = self.commands.send(RecorderCommand::Shutdown);
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
    }
}
