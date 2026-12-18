use std::path::{Component, Path};

use crate::error::{Error, Result};

/// Validates that a path doesn't contain path traversal attacks.
///
/// Checks for ".." components that could escape the intended directory.
///
/// # Security
/// Always call this before writing to user-provided paths.
pub fn validate_path(path: &str) -> Result<()> {
    if Path::new(path)
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(Error::InvalidPath(
            "Path traversal not allowed (contains '..')".to_string(),
        ));
    }
    Ok(())
}

/// Resolves the WAV output path for a recording.
///
/// A relative path lands under the OS temp directory rather than the
/// process's unpredictable current directory; an absolute one is used as-is.
/// An empty path gets a timestamped name.
#[cfg(desktop)]
pub fn resolve_wav_path(output_path: &str) -> Result<std::path::PathBuf> {
    validate_path(output_path)?;

    let name = if output_path.is_empty() {
        let since_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        format!("recording-{}.wav", since_epoch.as_millis())
    } else if output_path.to_lowercase().ends_with(".wav") {
        output_path.to_string()
    } else {
        format!("{output_path}.wav")
    };
    // `join` keeps an absolute `name` untouched.
    Ok(std::env::temp_dir().join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_path_normal() {
        assert!(validate_path("recording.wav").is_ok());
        assert!(validate_path("subdir/recording.wav").is_ok());
        assert!(validate_path("/absolute/path/recording.wav").is_ok());
    }

    #[test]
    fn test_validate_path_traversal() {
        assert!(validate_path("../recording.wav").is_err());
        assert!(validate_path("subdir/../recording.wav").is_err());
        assert!(validate_path("subdir/../../recording.wav").is_err());
    }

    #[cfg(desktop)]
    #[test]
    fn relative_wav_paths_land_in_the_temp_dir() {
        let temp = std::env::temp_dir();
        let resolve = |path| resolve_wav_path(path).unwrap();
        assert_eq!(resolve("take"), temp.join("take.wav"));
        assert_eq!(resolve("folder/take.WAV"), temp.join("folder/take.WAV"));

        let unnamed = resolve("");
        assert_eq!(unnamed.parent().unwrap(), temp);
        assert_eq!(unnamed.extension().unwrap(), "wav");
    }

    #[cfg(desktop)]
    #[test]
    fn absolute_wav_paths_are_used_as_is() {
        let absolute = std::env::temp_dir().join("take.wav");
        let without_extension = absolute.with_extension("");
        for path in [&absolute, &without_extension] {
            assert_eq!(resolve_wav_path(path.to_str().unwrap()).unwrap(), absolute);
        }
    }

    #[cfg(desktop)]
    #[test]
    fn wav_paths_reject_traversal() {
        assert!(matches!(
            resolve_wav_path("/absolute/../../escape"),
            Err(Error::InvalidPath(_))
        ));
    }
}
