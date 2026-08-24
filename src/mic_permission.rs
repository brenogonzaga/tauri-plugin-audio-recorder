use crate::models::PermissionStatus;

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::PermissionStatus;

    pub fn status() -> PermissionStatus {
        PermissionStatus {
            granted: true,
            can_request: false,
        }
    }

    pub fn request() -> PermissionStatus {
        status()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::PermissionStatus;
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use std::ffi::CStr;
    use std::sync::mpsc;
    use std::time::Duration;

    /// `AVMediaTypeAudio`. Hardcoded rather than linked so the framework's
    /// symbol table is not part of this plugin's link line.
    const MEDIA_TYPE_AUDIO: &CStr = c"soun";

    /// `AVAuthorizationStatus`.
    const NOT_DETERMINED: isize = 0;
    const RESTRICTED: isize = 1;
    const DENIED: isize = 2;
    const AUTHORIZED: isize = 3;

    /// How long `request()` waits for the user to answer the system prompt
    /// before reporting the status as it stands.
    const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

    fn ns_string(value: &CStr) -> Option<*mut AnyObject> {
        let class = AnyClass::get(c"NSString")?;
        // SAFETY: +[NSString stringWithUTF8String:] on a NUL-terminated
        // string returns an autoreleased NSString or nil.
        let string: *mut AnyObject =
            unsafe { msg_send![class, stringWithUTF8String: value.as_ptr()] };
        (!string.is_null()).then_some(string)
    }

    fn authorization_status() -> Option<isize> {
        autoreleasepool(|_| {
            let class = AnyClass::get(c"AVCaptureDevice")?;
            let media_type = ns_string(MEDIA_TYPE_AUDIO)?;
            // SAFETY: the class method exists on every macOS this plugin
            // supports and returns an NSInteger.
            Some(unsafe { msg_send![class, authorizationStatusForMediaType: media_type] })
        })
    }

    /// Whether the host app declares `NSMicrophoneUsageDescription`.
    ///
    /// Asking for microphone access without it does not fail gracefully —
    /// TCC kills the process. Reporting "cannot request" is the only safe
    /// answer for an app that forgot the key.
    fn has_usage_description() -> bool {
        autoreleasepool(|_| {
            let Some(class) = AnyClass::get(c"NSBundle") else {
                return false;
            };
            let Some(key) = ns_string(c"NSMicrophoneUsageDescription") else {
                return false;
            };
            // SAFETY: both selectors are stable Foundation API; the second
            // returns an autoreleased object or nil.
            unsafe {
                let bundle: *mut AnyObject = msg_send![class, mainBundle];
                if bundle.is_null() {
                    return false;
                }
                let value: *mut AnyObject = msg_send![bundle, objectForInfoDictionaryKey: key];
                !value.is_null()
            }
        })
    }

    fn to_status(status: isize) -> PermissionStatus {
        PermissionStatus {
            granted: status == AUTHORIZED,
            // Only an unanswered prompt can still be shown: macOS never
            // re-prompts after an explicit denial, and a restricted app
            // (parental controls / MDM) cannot be prompted at all.
            can_request: status == NOT_DETERMINED && has_usage_description(),
        }
    }

    pub fn status() -> PermissionStatus {
        match authorization_status() {
            Some(status) => to_status(status),
            // AVFoundation unavailable: fall back to the permissive answer
            // rather than blocking a recording that may well work.
            None => PermissionStatus {
                granted: true,
                can_request: false,
            },
        }
    }

    pub fn request() -> PermissionStatus {
        let current = authorization_status();
        match current {
            Some(AUTHORIZED) | Some(DENIED) | Some(RESTRICTED) => {
                return to_status(current.unwrap())
            }
            None => return status(),
            Some(_) => {}
        }

        if !has_usage_description() {
            log::error!(
                "Cannot request microphone access: the app bundle is missing \
                 NSMicrophoneUsageDescription. Add it to Info.plist (or \
                 bundle.macOS.infoPlist) — requesting without it terminates the app."
            );
            return PermissionStatus {
                granted: false,
                can_request: false,
            };
        }

        let (tx, rx) = mpsc::channel();
        let granted = autoreleasepool(|_| {
            let class = AnyClass::get(c"AVCaptureDevice")?;
            let media_type = ns_string(MEDIA_TYPE_AUDIO)?;
            let handler = RcBlock::new(move |granted: Bool| {
                let _ = tx.send(granted.as_bool());
            });
            // SAFETY: +[AVCaptureDevice requestAccessForMediaType:completionHandler:]
            // takes an NSString and a `void (^)(BOOL)` block. The block is
            // copied by the callee, so the RcBlock may be dropped after.
            unsafe {
                let _: () = msg_send![
                    class,
                    requestAccessForMediaType: media_type,
                    completionHandler: &*handler,
                ];
            }
            // The prompt is driven by the system, not by this thread, so
            // blocking here is safe: commands already run off the UI thread.
            Some(rx.recv_timeout(PROMPT_TIMEOUT).unwrap_or(false))
        });

        match granted {
            Some(true) => PermissionStatus {
                granted: true,
                can_request: false,
            },
            // Either the user said no, or they never answered. Re-reading the
            // status keeps "still undetermined" distinguishable from "denied".
            Some(false) | None => status(),
        }
    }
}

/// Current microphone permission for this app.
pub fn status() -> PermissionStatus {
    imp::status()
}

/// Whether the OS has an explicit "no" on record for this app.
///
/// Only a refusal counts: an unanswered prompt is left alone, because
/// opening the input stream is itself what makes macOS ask.
pub fn is_denied() -> bool {
    let status = status();
    !status.granted && !status.can_request
}

/// Prompts for microphone access if the OS still allows it, then reports the
/// resulting status. Never prompts twice, and never prompts an app that
/// cannot legally do so.
pub fn request() -> PermissionStatus {
    imp::request()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_answerable_on_every_desktop_platform() {
        let status = status();
        // A granted permission is never also "requestable" — the two fields
        // must never invite an app to prompt for something it already has.
        assert!(!(status.granted && status.can_request));
    }
}
