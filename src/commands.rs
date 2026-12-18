use tauri::{command, AppHandle, Runtime};

use crate::error::Error;
use crate::models::*;
use crate::AudioRecorderExt;
use crate::Result;

/// Runs a recorder call on a blocking-friendly thread.
///
/// Every operation here is synchronous — it talks to an audio device, waits
/// on the recording thread, or touches the filesystem. Running that directly
/// in an `async` command would park a runtime worker for the duration and, on
/// a wedged driver, take the app's IPC down with it.
async fn blocking<R, T, F>(app: AppHandle<R>, work: F) -> Result<T>
where
    R: Runtime,
    T: Send + 'static,
    F: FnOnce(&crate::AudioRecorder<R>) -> Result<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || work(app.audio_recorder()))
        .await
        .map_err(|e| Error::Recording(format!("Command did not complete: {e}")))?
}

/// Start audio recording
#[command]
pub(crate) async fn start_recording<R: Runtime>(
    app: AppHandle<R>,
    config: RecordingConfig,
) -> Result<()> {
    blocking(app, move |recorder| recorder.start_recording(config)).await
}

/// Stop audio recording and get the result
#[command]
pub(crate) async fn stop_recording<R: Runtime>(app: AppHandle<R>) -> Result<RecordingResult> {
    blocking(app, |recorder| recorder.stop_recording()).await
}

/// Pause audio recording
#[command]
pub(crate) async fn pause_recording<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    blocking(app, |recorder| recorder.pause_recording()).await
}

/// Resume audio recording
#[command]
pub(crate) async fn resume_recording<R: Runtime>(app: AppHandle<R>) -> Result<()> {
    blocking(app, |recorder| recorder.resume_recording()).await
}

/// Get current recording status
#[command]
pub(crate) async fn get_status<R: Runtime>(app: AppHandle<R>) -> Result<RecordingStatus> {
    blocking(app, |recorder| recorder.get_status()).await
}

/// List available audio input devices
#[command]
pub(crate) async fn get_devices<R: Runtime>(app: AppHandle<R>) -> Result<AudioDevicesResponse> {
    blocking(app, |recorder| recorder.get_devices()).await
}

/// List the input channels of an audio device
#[command]
pub(crate) async fn get_channels<R: Runtime>(
    app: AppHandle<R>,
    device_id: Option<String>,
) -> Result<AudioChannelsResponse> {
    blocking(app, move |recorder| recorder.get_channels(device_id)).await
}

/// Check microphone permission status
#[command]
pub(crate) async fn check_permission<R: Runtime>(app: AppHandle<R>) -> Result<PermissionStatus> {
    blocking(app, |recorder| recorder.check_permission()).await
}

/// Request microphone permission
#[command]
pub(crate) async fn request_permission<R: Runtime>(app: AppHandle<R>) -> Result<PermissionStatus> {
    blocking(app, |recorder| recorder.request_permission()).await
}

/// `addPluginListener()` calls this on every platform. Desktop has nothing to
/// register, since it emits app-level events; mobile must not handle it here,
/// so that Tauri forwards it to the native plugin.
#[cfg(desktop)]
#[command]
pub(crate) async fn register_listener() -> Result<()> {
    Ok(())
}

/// Counterpart to [`register_listener`].
#[cfg(desktop)]
#[command]
pub(crate) async fn remove_listener() -> Result<()> {
    Ok(())
}
