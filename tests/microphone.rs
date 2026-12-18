//! Records from real input devices, so it is opt-in:
//!
//! ```sh
//! cargo test --test microphone -- --ignored --test-threads=1
//! ```
#![cfg(desktop)]

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::thread::sleep;
use std::time::Duration;

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, Listener};
use tauri_plugin_audio_recorder::{
    AudioQuality, AudioRecorderExt, Error, RecordingConfig, RecordingResult, RecordingState,
};

struct Harness {
    app: App<MockRuntime>,
    dir: PathBuf,
    events: Receiver<(&'static str, serde_json::Value)>,
}

impl Harness {
    fn new(name: &str) -> Self {
        let app = mock_builder()
            .plugin(tauri_plugin_audio_recorder::init())
            .build(mock_context(noop_assets()))
            .unwrap();

        let (tx, events) = channel();
        for event in ["stateChange", "progress", "finished", "error"] {
            let tx = tx.clone();
            app.listen_any(format!("plugin:audio-recorder:{event}"), move |received| {
                let payload = serde_json::from_str(received.payload()).unwrap();
                let _ = tx.send((event, payload));
            });
        }
        let dir = std::env::temp_dir().join(format!("microphone-{name}-{}", std::process::id()));
        Self { app, dir, events }
    }

    fn config(&self, name: &str) -> RecordingConfig {
        serde_json::from_value(serde_json::json!({ "outputPath": self.dir.join(name) })).unwrap()
    }

    /// Events received so far, without progress.
    fn transitions(&self) -> Vec<String> {
        self.events
            .try_iter()
            .filter(|(event, _)| *event != "progress")
            .map(|(event, payload)| match payload["state"].as_str() {
                Some(state) => format!("{event}:{state}"),
                None => event.to_string(),
            })
            .collect()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn assert_matches_file(result: &RecordingResult) {
    let reader = hound::WavReader::open(&result.file_path).unwrap();
    let spec = reader.spec();
    assert_eq!(spec.sample_rate, result.sample_rate);
    assert_eq!(spec.channels, result.channels);
    assert_eq!(
        reader.duration() as u64 * 1000 / spec.sample_rate as u64,
        result.duration_ms
    );
    assert_eq!(
        std::fs::metadata(&result.file_path).unwrap().len(),
        result.file_size
    );
}

#[test]
#[ignore = "needs a microphone"]
fn records_pauses_and_resumes() {
    let harness = Harness::new("pause");
    let recorder = harness.app.audio_recorder();
    let mut config = harness.config("take");
    config.progress_interval = 50;

    recorder.start_recording(config.clone()).unwrap();
    assert!(matches!(
        recorder.start_recording(config),
        Err(Error::AlreadyRecording)
    ));
    sleep(Duration::from_secs(1));
    recorder.pause_recording().unwrap();
    recorder.pause_recording().unwrap();
    sleep(Duration::from_millis(200));
    let paused = recorder.get_status().unwrap();
    sleep(Duration::from_secs(1));
    assert_eq!(paused.state, RecordingState::Paused);
    assert_eq!(
        recorder.get_status().unwrap().duration_ms,
        paused.duration_ms
    );

    recorder.resume_recording().unwrap();
    sleep(Duration::from_secs(1));
    let result = recorder.stop_recording().unwrap();

    assert!(
        (1_600..2_400).contains(&result.duration_ms),
        "paused time must not count: {}ms",
        result.duration_ms
    );
    assert_matches_file(&result);

    let events: Vec<_> = harness.events.try_iter().collect();
    let heard = events
        .iter()
        .filter_map(|(_, payload)| payload["peak"].as_f64())
        .fold(0.0, f64::max);
    assert!(heard > 0.0, "a live microphone is never perfectly silent");
    let states: Vec<_> = events
        .iter()
        .filter_map(|(_, payload)| payload["state"].as_str())
        .collect();
    assert_eq!(states, ["recording", "paused", "recording", "idle"]);
    assert!(matches!(
        recorder.stop_recording(),
        Err(Error::NotRecording)
    ));
}

#[test]
#[ignore = "needs a microphone"]
fn max_duration_counts_audio_and_keeps_the_result() {
    let harness = Harness::new("limit");
    let recorder = harness.app.audio_recorder();
    let mut config = harness.config("take");
    config.max_duration = 1;

    recorder.start_recording(config).unwrap();
    sleep(Duration::from_millis(400));
    recorder.pause_recording().unwrap();
    sleep(Duration::from_millis(1_500));
    assert_eq!(
        recorder.get_status().unwrap().state,
        RecordingState::Paused,
        "the limit must not expire while paused"
    );
    recorder.resume_recording().unwrap();
    sleep(Duration::from_secs(2));

    assert_eq!(recorder.get_status().unwrap().state, RecordingState::Idle);
    assert_eq!(
        harness.transitions().last().map(String::as_str),
        Some("finished")
    );
    let result = recorder.stop_recording().unwrap();
    assert_eq!(result.duration_ms, 1_000);
    assert_matches_file(&result);
}

#[test]
#[ignore = "needs a microphone"]
fn every_device_records_at_every_quality() {
    let harness = Harness::new("devices");
    let recorder = harness.app.audio_recorder();
    let devices = recorder.get_devices().unwrap().devices;
    assert_eq!(devices.iter().filter(|d| d.is_default).count(), 1);

    for device in devices {
        let channels = recorder
            .get_channels(Some(device.id.clone()))
            .unwrap()
            .channels;
        for quality in [AudioQuality::Low, AudioQuality::Medium, AudioQuality::High] {
            for channel_id in [None, channels.last().map(|channel| channel.id.clone())] {
                let mut config = harness.config("take");
                config.device_id = Some(device.id.clone());
                config.quality = quality;
                config.channel_id = channel_id.clone();

                recorder.start_recording(config).unwrap();
                sleep(Duration::from_millis(400));
                let result = recorder.stop_recording().unwrap();
                println!(
                    "{} {quality:?} channel {channel_id:?}: {}Hz {}ch {}ms",
                    device.name, result.sample_rate, result.channels, result.duration_ms
                );
                assert_matches_file(&result);
                if channel_id.is_some() {
                    assert_eq!(result.channels, 1);
                }
            }
        }
    }
}

#[test]
#[ignore = "needs a microphone"]
fn a_rejected_start_leaves_an_existing_file_alone() {
    let harness = Harness::new("reject");
    let recorder = harness.app.audio_recorder();
    std::fs::create_dir_all(&harness.dir).unwrap();
    let existing = harness.dir.join("take.wav");
    std::fs::write(&existing, b"precious").unwrap();

    let mut config = harness.config("take");
    config.channel_id = Some("99".into());
    assert!(matches!(
        recorder.start_recording(config),
        Err(Error::InvalidChannel(_))
    ));

    assert_eq!(std::fs::read(&existing).unwrap(), b"precious");
    assert_eq!(recorder.get_status().unwrap().state, RecordingState::Idle);
    assert!(
        harness.transitions().is_empty(),
        "the rejection already reported it"
    );
}
