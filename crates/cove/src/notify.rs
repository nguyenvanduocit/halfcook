//! macOS notifications through mac-notification-sys (Notification Center), and the click on one.
use mac_notification_sys::{Notification, NotificationResponse};

use crate::notify_rules::Note;

/// Posts `note` from a thread of its own, which waits for the person: `clicked` runs there when they click it.
/// The error is the thread's; what Notification Center answers is logged.
pub fn post(note: &Note, clicked: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let (title, body) = (note.title.clone(), note.body.clone());
    std::thread::Builder::new()
        .name("cove-notify".into())
        .spawn(move || {
            tracing::info!(%title, %body, "posting notification");
            match Notification::new().title(&title).message(&body).wait_for_click(true).send() {
                Ok(NotificationResponse::Click | NotificationResponse::ActionButton(_)) => clicked(),
                Ok(other) => tracing::info!(?other, "notification closed"),
                Err(e) => tracing::warn!(%e, "notification failed"),
            }
        })
        .map(|_| ())
        .map_err(|e| format!("notification thread: {e}"))
}
