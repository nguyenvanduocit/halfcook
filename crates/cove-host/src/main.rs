//! cove-host daemon and CLI.
#![forbid(unsafe_code)]

#[tokio::main]
async fn main() -> std::process::ExitCode {
    cove_host::cli::main().await
}
