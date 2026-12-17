//! cove: desktop client for Claude Code sessions on cove hosts.
#![forbid(unsafe_code)]

mod account_pool;
mod agent_pane;
mod app;
mod attach_files;
mod attach_images;
mod chat;
mod child_pane;
mod chat_parts;
mod chat_text;
mod claude_code;
mod context_tab;
mod conversation;
mod dialogs;
mod diff;
mod file_view;
mod forward;
mod hosts;
mod items;
mod model_settings;
mod net;
mod notify;
mod notify_rules;
mod present;
mod processes_tab;
mod queue;
mod self_improve;
mod session_details;
mod settings;
mod side_tabs;
mod sidebar;
mod tasks_tab;
mod terminal_page;
mod view;

fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    // A host on this machine through its unix socket, instead of Tailscale (development and tests).
    let local = std::env::var_os("COVE_HOST_SOCKET").map(std::path::PathBuf::from);
    // cove.app, cove Dev A.app or cove Dev B.app: each signs in its own Tailscale node.
    let channel = hosts::Channel::parse(std::env::var_os("COVE_CHANNEL").as_deref());
    // Closing the window hides it and cove runs on, so notifications keep coming; a click on the Dock icon
    // shows it again, ⌘Q quits.
    // The sidebar and the page run up under a transparent, toolbar-tall title bar; their top rows sit beside its
    // buttons (`app::title_row_height`).
    let hooks = gui::window::WindowHooks {
        close: gui::window::CloseAction::Hide,
        title_bar: gui::window::TitleBar::Unified,
        ..Default::default()
    };
    // shadcn-rs telemetry to Datadog; `GUI_TELEMETRY=off` switches it off. Dropped after the window closes so the
    // last logs are sent.
    let telemetry =
        shadcn::telemetry::Telemetry::start(shadcn::telemetry::Config::for_app(gui::field::app!()));
    // The app's own way into its window's devtools: `/self-improve` attaches what they show.
    let devtools = gui::devtools::Local::new();
    // The page's grey where no frame has drawn yet (the framework clears to white otherwise), so a resize that
    // outruns the frames uncovers grey, not a white flash.
    let options = telemetry.attach(
        gui::RunOptions::default()
            .devtools(devtools.clone())
            .background(Some(gui::Color::hex(app::PAGE_GREY))),
    );
    let telemetry = std::sync::Arc::new(std::sync::Mutex::new(Some(telemetry)));
    #[cfg(unix)]
    end_on_sigterm(std::sync::Arc::clone(&telemetry));
    let result = gui::run_until_closed_with(
        "cove",
        move || app::setup(local, channel, devtools),
        options,
        hooks,
    );
    drop(take(&telemetry));
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(%e, "the window could not run");
            std::process::ExitCode::FAILURE
        }
    }
}

type SharedTelemetry = std::sync::Arc<std::sync::Mutex<Option<shadcn::telemetry::Telemetry>>>;

/// The telemetry, once: whoever ends the app first sends it.
fn take(telemetry: &SharedTelemetry) -> Option<shadcn::telemetry::Telemetry> {
    telemetry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// On SIGTERM (`kill`, launchd at logout, a process ending what it believes it started): a `terminated` event, the
/// telemetry sent or spooled for the next run, then exit 143 as the signal would have. Unhandled, the signal ends the
/// app at once, with no panic and no telemetry to show it happened.
#[cfg(unix)]
fn end_on_sigterm(telemetry: SharedTelemetry) {
    let spawned = std::thread::Builder::new()
        .name("cove-sigterm".into())
        .spawn(move || {
            let received = tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .build()
                .and_then(|rt| {
                    rt.block_on(async {
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?
                            .recv()
                            .await;
                        Ok(())
                    })
                });
            if let Err(e) = received {
                tracing::warn!(%e, "SIGTERM is not watched");
                return;
            }
            tracing::warn!("SIGTERM received: cove exits");
            // None: the window already closed and the main thread is sending; it ends the app.
            if let Some(telemetry) = take(&telemetry) {
                telemetry
                    .events()
                    .event("terminated", &[("signal", "SIGTERM")]);
                drop(telemetry);
                std::process::exit(143);
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(%e, "SIGTERM is not watched");
    }
}
