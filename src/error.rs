use serde::{ser::SerializeStruct, ser::Serializer, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error("Recording error: {0}")]
    Recording(String),

    #[error("Recording incomplete: {0}")]
    CaptureFailed(String),

    #[error("Permission denied: microphone access not granted")]
    PermissionDenied,

    #[error("No recording in progress")]
    NotRecording,

    #[error("Already recording")]
    AlreadyRecording,

    #[error("Audio device not found")]
    DeviceNotFound,

    #[error("Invalid channel: {0}")]
    InvalidChannel(String),

    #[error("Unsupported audio format")]
    UnsupportedFormat,

    #[error("Invalid path: {0}")]
    InvalidPath(String),

    #[cfg(mobile)]
    #[error(transparent)]
    PluginInvoke(#[from] tauri::plugin::mobile::PluginInvokeError),
}

impl Error {
    /// Stable, machine-readable tag for this error.
    ///
    /// Callers match on this instead of the message text, which is free to
    /// change (and to be translated) without breaking them.
    pub fn code(&self) -> &str {
        match self {
            Error::Io(_) => "IO_ERROR",
            Error::Recording(_) => "RECORDING_ERROR",
            Error::CaptureFailed(_) => "CAPTURE_FAILED",
            Error::PermissionDenied => "PERMISSION_DENIED",
            Error::NotRecording => "NOT_RECORDING",
            Error::AlreadyRecording => "ALREADY_RECORDING",
            Error::DeviceNotFound => "DEVICE_NOT_FOUND",
            Error::InvalidChannel(_) => "INVALID_CHANNEL",
            Error::UnsupportedFormat => "UNSUPPORTED_FORMAT",
            Error::InvalidPath(_) => "INVALID_PATH",
            // The native plugin rejects with the same vocabulary; passing its
            // code through is what makes one `catch` work on every platform.
            #[cfg(mobile)]
            Error::PluginInvoke(inner) => native_code(inner).unwrap_or("PLUGIN_ERROR"),
        }
    }

    /// Human-readable half of the serialized error.
    fn message(&self) -> String {
        match self {
            #[cfg(mobile)]
            Error::PluginInvoke(tauri::plugin::mobile::PluginInvokeError::InvokeRejected(
                response,
            )) => response.message.clone().unwrap_or_else(|| self.to_string()),
            _ => self.to_string(),
        }
    }
}

/// The `code` the Kotlin/Swift side attached to its rejection, if any.
#[cfg(mobile)]
fn native_code(error: &tauri::plugin::mobile::PluginInvokeError) -> Option<&str> {
    match error {
        tauri::plugin::mobile::PluginInvokeError::InvokeRejected(response) => {
            response.code.as_deref()
        }
        _ => None,
    }
}

impl Serialize for Error {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("AudioRecorderError", 2)?;
        state.serialize_field("code", self.code())?;
        state.serialize_field("message", &self.message())?;
        state.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_code_and_message() {
        let json = serde_json::to_value(Error::NotRecording).unwrap();
        assert_eq!(json["code"], "NOT_RECORDING");
        assert_eq!(json["message"], "No recording in progress");
    }

    #[test]
    fn keeps_the_detail_of_parameterized_variants() {
        let json = serde_json::to_value(Error::InvalidChannel(
            "'7' — device has 2 channel(s)".into(),
        ))
        .unwrap();
        assert_eq!(json["code"], "INVALID_CHANNEL");
        assert!(json["message"].as_str().unwrap().contains("2 channel(s)"));
    }

    #[test]
    fn every_variant_has_a_distinct_code() {
        let variants = [
            Error::Io(std::io::Error::other("x")),
            Error::Recording(String::new()),
            Error::CaptureFailed(String::new()),
            Error::PermissionDenied,
            Error::NotRecording,
            Error::AlreadyRecording,
            Error::DeviceNotFound,
            Error::InvalidChannel(String::new()),
            Error::UnsupportedFormat,
            Error::InvalidPath(String::new()),
        ];
        let codes: Vec<&str> = variants.iter().map(|error| error.code()).collect();
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(
            unique.len(),
            codes.len(),
            "duplicate error code in {codes:?}"
        );
    }
}
