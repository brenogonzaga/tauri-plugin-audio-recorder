use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};

use crate::error::Error;
use crate::models::{RecordingProgress, RecordingResult, RecordingStatus};

type Emit = dyn Fn(&'static str, serde_json::Value) + Send + Sync;

/// Emits plugin events to the frontend.
///
/// Boxed rather than generic so the recording and writer threads don't have
/// to carry the app's `Runtime` type parameter around.
#[derive(Clone)]
pub struct EventSink(Arc<Emit>);

impl EventSink {
    pub fn new<R: Runtime>(app: &AppHandle<R>) -> Self {
        let app = app.clone();
        Self(Arc::new(move |event, payload| {
            // Two names for one event: `audio-recorder://…` for Rust-side
            // listeners, `plugin:audio-recorder:…` for the guest bindings.
            let _ = app.emit(&format!("audio-recorder://{event}"), &payload);
            let _ = app.emit(&format!("plugin:audio-recorder:{event}"), &payload);
        }))
    }

    pub fn state_change(&self, status: &RecordingStatus) {
        self.emit("stateChange", status);
    }

    pub fn finished(&self, result: &RecordingResult) {
        self.emit("finished", result);
    }

    pub fn error(&self, error: &Error) {
        self.emit("error", error);
    }

    pub fn progress(&self, progress: &RecordingProgress) {
        self.emit("progress", progress);
    }

    fn emit(&self, event: &'static str, payload: impl Serialize) {
        if let Ok(payload) = serde_json::to_value(payload) {
            (self.0)(event, payload);
        }
    }
}

#[cfg(test)]
impl EventSink {
    /// A sink that records every event instead of emitting it.
    pub fn recording() -> (Self, std::sync::mpsc::Receiver<(String, serde_json::Value)>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let sink = Self(Arc::new(move |event, payload| {
            let _ = tx.send((event.to_string(), payload));
        }));
        (sink, rx)
    }
}
