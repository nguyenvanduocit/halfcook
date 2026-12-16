//! macOS notifications through UNUserNotificationCenter (mac-usernotifications), and the click on one.
//! The center serves only a bundled, signed app: run cove from cove.app (scripts/install-app.sh).
use mac_usernotifications::{Notification, block_on_current, blocking, check_bundle};

use crate::notify_rules::Note;

/// Posts `note` from a thread of its own, which waits for the person: `clicked` runs there when they click it.
/// The error says why nothing was posted: no app bundle, or no thread; what the center answers is logged.
pub fn post(note: &Note, clicked: impl FnOnce() + Send + 'static) -> Result<(), String> {
    check_bundle().map_err(|e| e.to_string())?;
    let (title, body) = (note.title.clone(), note.body.clone());
    std::thread::Builder::new()
        .name("cove-notify".into())
        .spawn(move || {
            match blocking::request_auth() {
                Ok(true) => {}
                Ok(false) => {
                    return tracing::warn!("notifications are off for cove in System Settings");
                }
                Err(e) => return tracing::warn!(%e, "notification permission"),
            }
            tracing::info!(%title, %body, "posting notification");
            let response = Notification::new()
                .title(&title)
                .message(&body)
                .default_sound()
                .send_blocking()
                .and_then(|sent| block_on_current(sent.response()))
                .flatten();
            match response {
                Ok(r) if r.is_default_action() => clicked(),
                Ok(r) => tracing::info!(action = %r.action_identifier, "notification closed"),
                Err(e) => tracing::warn!(%e, "notification failed"),
            }
        })
        .map(|_| ())
        .map_err(|e| format!("notification thread: {e}"))
}
