//! `cove-host` commands. Everything but `run` talks to the running daemon over the unix socket (a named
//! pipe on Windows).
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use cove_net::{Control, Dialer, DirectRoute, Tokens};
use cove_proto::{NodeAuth, NodeState, Request, Response};

use crate::daemon::{DaemonConfig, key_expiry_hint, socket_path};
#[cfg(target_os = "macos")]
use crate::launchd as autostart;
use crate::launcher::{Launcher as _, RealLauncher};
#[cfg(windows)]
use crate::schtask as autostart;
#[cfg(all(unix, not(target_os = "macos")))]
use crate::systemd as autostart;

#[derive(Parser)]
#[command(
    name = "cove-host",
    about = "Runs Claude Code sessions for cove clients"
)]
struct Cli {
    /// State directory (projects, sessions, logs, Tailscale keys).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground.
    Run {
        /// Serve the unix socket only.
        #[arg(long)]
        no_tailnet: bool,
        /// Stop an idle Claude process after this many minutes.
        #[arg(long, default_value_t = 5)]
        idle_minutes: u64,
        /// Also listen on ADDR (e.g. 0.0.0.0:7445) for direct connections: plain HTTP for a reverse proxy
        /// that terminates TLS, admitting only callers with a token from `cove-host token add`.
        #[arg(long, value_name = "ADDR")]
        direct: Option<std::net::SocketAddr>,
        /// Append the log to this file instead of stderr (the Scheduled Task runs the daemon without a
        /// visible console).
        #[cfg(windows)]
        #[arg(long)]
        log_file: Option<PathBuf>,
    },
    /// Show the daemon and tailnet state.
    Status,
    /// Sign the host's tailnet node in (browser URL, or an auth key from a file or stdin).
    Login {
        /// File holding a Tailscale auth key; `-` reads stdin.
        #[arg(long)]
        auth_key_file: Option<PathBuf>,
    },
    /// Sign the host's tailnet node out and forget its keys.
    Logout,
    /// Install and start the LaunchAgent (on Windows, a Scheduled Task run at logon; on Linux, a systemd user service).
    Install {
        /// Serve the unix socket only: cove on this Mac reaches it, other machines do not.
        #[arg(long)]
        no_tailnet: bool,
    },
    /// Restart the daemon so it runs the installed program and captures the login-shell environment again. Claude
    /// Code processes keep running and the restarted daemon takes them over (macOS, Linux).
    Reload {
        /// Stop every Claude Code process instead, so each starts again on its next prompt (a new `claude`
        /// version, changed MCP config or environment).
        #[arg(long)]
        fresh: bool,
    },
    /// Start Claude Code in a project the way cove does and print what it loaded.
    Doctor { project_path: PathBuf },
    /// Claude accounts sessions are spread over; with none, `claude` uses this Mac's own login.
    #[command(subcommand)]
    Account(AccountCmd),
    /// Tokens that admit a client on the direct listener (`run --direct`).
    #[command(subcommand)]
    Token(TokenCmd),
    /// Take Cove problem reports (the `self_improve` tool) as new sessions in the project at PATH; `off` stops.
    /// With no argument, prints the project reports go to.
    SelfImprove { path: Option<String> },
    /// Started by the host inside a new PTY: makes it the controlling terminal and `exec`s the login shell.
    #[cfg(unix)]
    #[command(hide = true)]
    PtyExec {
        #[arg(long)]
        folder: PathBuf,
        #[arg(last = true, required = true)]
        shell: PathBuf,
    },
}

#[derive(Subcommand)]
enum TokenCmd {
    /// Issue a token to NAME (replacing its old one) and print the connect link to paste into cove.
    Add {
        name: String,
        /// The address clients reach the direct listener at, e.g. wss://cove.example.dev.
        #[arg(long)]
        url: String,
    },
    /// List the names holding a token (never the tokens).
    List,
    /// Revoke NAME's token: its next connection is refused.
    Remove { name: String },
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Merge seat IDs and email labels only. Each host authorizes accounts separately.
    Import { file: PathBuf },
    /// Coordinate pool load with hosts in the same group. Use off to disconnect.
    Share { group: String },
    /// Add an account, or replace its token. Reads the token from `claude setup-token` on stdin.
    Add {
        /// Short id: a-z, 0-9, '-' or '_'.
        id: String,
        /// Display name (defaults to the email, else the id).
        #[arg(long, default_value = "")]
        name: String,
        /// Email of the account: lists the seat in the pool roster with this label.
        #[arg(long)]
        email: Option<String>,
    },
    /// List the accounts (never their tokens).
    List,
    /// Remove an account here and, on the next sync, from every host of the pool group. Sessions already running on
    /// it keep it until their `claude` stops; `account add` brings it back.
    Remove { id: String },
}

fn default_state_dir() -> PathBuf {
    cove_net::default_host_dir()
}

/// This machine's name: the macOS local host name, else `hostname -s`.
#[cfg(not(windows))]
fn machine_name() -> String {
    let run = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase())
            .filter(|s| !s.is_empty())
    };
    run("scutil", &["--get", "LocalHostName"])
        .or_else(|| run("hostname", &["-s"]))
        .unwrap_or_else(|| "host".into())
}

/// This machine's name on Windows: `COMPUTERNAME`, lowercased like the macOS one.
#[cfg(windows)]
fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .map(|s| s.trim().to_lowercase())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "host".into())
}

fn node_name() -> String {
    format!("cove-host-{}", machine_name())
}

pub async fn main() -> ExitCode {
    let cli = Cli::parse();
    let state = cli.state_dir.unwrap_or_else(default_state_dir);
    let result = match cli.cmd {
        #[cfg(not(windows))]
        Cmd::Run {
            no_tailnet,
            idle_minutes,
            direct,
        } => run(&state, no_tailnet, idle_minutes, direct).await,
        #[cfg(windows)]
        Cmd::Run {
            no_tailnet,
            idle_minutes,
            direct,
            log_file,
        } => {
            run(
                &state,
                no_tailnet,
                idle_minutes,
                direct,
                log_file.as_deref(),
            )
            .await
        }
        Cmd::Status => status(&state).await,
        Cmd::Login { auth_key_file } => login(&state, auth_key_file.as_deref()).await,
        Cmd::Logout => node_call(&state, Request::NodeLogout)
            .await
            .map(|n| print_node(&n)),
        Cmd::Install { no_tailnet } => autostart::install(&state, no_tailnet)
            .map(|p| {
                println!(
                    "installed {} and started cove-host\n{}",
                    p.display(),
                    key_expiry_hint(&node_name())
                )
            })
            .map_err(|e| e.to_string()),
        #[cfg(not(windows))]
        Cmd::Reload { fresh } => reload(&state, fresh).await,
        #[cfg(windows)]
        Cmd::Reload { .. } => autostart::reload(&state)
            .map(|()| println!("restarted cove-host"))
            .map_err(|e| e.to_string()),
        Cmd::Doctor { project_path } => doctor(&project_path).await,
        Cmd::Account(cmd) => account(&state, cmd),
        Cmd::SelfImprove { path } => self_improve(&state, path.as_deref()),
        Cmd::Token(cmd) => token(&state, cmd),
        #[cfg(unix)]
        Cmd::PtyExec { folder, shell } => Err(crate::terminal::pty_exec(&folder, &shell).to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cove-host: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
async fn run(
    state: &Path,
    no_tailnet: bool,
    idle_minutes: u64,
    direct: Option<std::net::SocketAddr>,
) -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    serve(state, no_tailnet, idle_minutes, direct).await
}

#[cfg(windows)]
async fn run(
    state: &Path,
    no_tailnet: bool,
    idle_minutes: u64,
    direct: Option<std::net::SocketAddr>,
    log_file: Option<&Path>,
) -> Result<(), String> {
    if no_tailnet {
        return Err(crate::schtask::NO_TAILNET.into());
    }
    let filter =
        || tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    match log_file {
        Some(path) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .with_env_filter(filter())
                .init();
        }
        None => tracing_subscriber::fmt()
            .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
            .with_env_filter(filter())
            .init(),
    }
    serve(state, no_tailnet, idle_minutes, direct).await
}

async fn serve(
    state: &Path,
    no_tailnet: bool,
    idle_minutes: u64,
    direct: Option<std::net::SocketAddr>,
) -> Result<(), String> {
    let env = crate::envcap::capture_login_env().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "could not capture the login-shell environment; using the daemon's");
        vec![]
    });
    let cfg = DaemonConfig {
        state_dir: state.to_owned(),
        launcher: Arc::new(RealLauncher::new(&env)),
        procscan: Arc::new(crate::procscan::SysinfoScan),
        env,
        idle: Duration::from_secs(idle_minutes.saturating_mul(60)),
        host_name: machine_name(),
        node_name: (!no_tailnet).then(node_name),
        direct,
        discovery: if no_tailnet {
            crate::peers::Discovery::Fixed(vec![])
        } else {
            crate::peers::Discovery::Tailnet
        },
        reach_timeout: crate::peers::REACH_TIMEOUT,
        mcp_addr: Some(crate::agents::MCP_ADDR),
    };
    match crate::daemon::run(cfg).await.map_err(|e| e.to_string())? {
        crate::restart::Exit::Stop => Ok(()),
        crate::restart::Exit::Restart => Err(format!(
            "cannot run cove-host again: {}",
            crate::restart::run_again()
        )),
    }
}

fn token(state: &Path, cmd: TokenCmd) -> Result<(), String> {
    let path = cove_net::tokens_file(state);
    let mut tokens = Tokens::load(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let save = |t: &Tokens| {
        t.save(&path)
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    match cmd {
        TokenCmd::Add { name, url } => {
            let token = tokens.issue(&name);
            let link = DirectRoute::new(&url, &token).map_err(|e| e.to_string())?;
            save(&tokens)?;
            println!("{link}");
            eprintln!(
                "Paste this link into cove (Settings → Connect with a link). It is a password: share it only with {name}."
            );
        }
        TokenCmd::List => tokens.names().for_each(|n| println!("{n}")),
        TokenCmd::Remove { name } => {
            if !tokens.revoke(&name) {
                return Err(format!("{name} holds no token"));
            }
            save(&tokens)?;
            println!("revoked {name}");
        }
    }
    Ok(())
}

/// Asks the running daemon to run its program again (`exec`): the Claude Code processes keep running unless `fresh`.
/// A daemon that is not running, or too old to take the request, is restarted by its service manager instead.
#[cfg(not(windows))]
async fn reload(state: &Path, fresh: bool) -> Result<(), String> {
    let asked = match connect(state).await {
        Ok(control) => control
            .call(Request::RestartHost {
                notify: None,
                fresh,
            })
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    if let Err(e) = asked {
        eprintln!(
            "cove-host: {e}; restarting it through the service manager, which stops its Claude processes"
        );
        return autostart::reload()
            .map(|()| println!("restarted cove-host"))
            .map_err(|e| e.to_string());
    }
    // The daemon answers first, then stops serving, then runs again: wait for the socket to go and come back.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let mut went = false;
    while tokio::time::Instant::now() < deadline {
        let up = connect(state).await.is_ok();
        if !up {
            went = true;
        } else if went {
            println!(
                "restarted cove-host{}",
                if fresh {
                    ""
                } else {
                    "; Claude processes kept running"
                }
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(if went {
        "cove-host did not come back within 90 s; see its log".to_owned()
    } else {
        "cove-host accepted the restart but kept running for 90 s".to_owned()
    })
}

async fn connect(state: &Path) -> Result<Control, String> {
    let sock = socket_path(state);
    Control::connect(&Dialer::local(sock.clone()))
        .await
        .map_err(|e| format!("cove-host is not running (socket {}): {e}", sock.display()))
}

async fn node_call(state: &Path, req: Request) -> Result<NodeState, String> {
    match connect(state)
        .await?
        .call(req)
        .await
        .map_err(|e| e.to_string())?
    {
        Response::Node { node } => Ok(node),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

fn print_node(n: &NodeState) {
    match n.state {
        NodeAuth::Authorized => {
            println!(
                "tailnet: signed in as {} ({})",
                n.hostname,
                n.tailnet.as_deref().unwrap_or("tailnet unknown")
            );
        }
        NodeAuth::NeedsLogin => match &n.login_url {
            Some(url) => println!("tailnet: {} needs sign-in: open {url}", n.hostname),
            None => println!("tailnet: {} is not signed in yet", n.hostname),
        },
        NodeAuth::Off => println!("tailnet: off (unix socket only)"),
    }
    if n.state != NodeAuth::Off {
        println!("{}", n.key_expiry_hint);
    }
}

async fn status(state: &Path) -> Result<(), String> {
    let control = connect(state).await?;
    let Response::Projects { projects, .. } = control
        .call(Request::ListProjects)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Err("unexpected reply to ListProjects".into());
    };
    println!(
        "cove-host: running (socket {})",
        socket_path(state).display()
    );
    println!("projects: {}", projects.len());
    for p in &projects {
        println!(
            "  {} {}{}",
            p.name,
            p.path,
            if p.missing { " (missing)" } else { "" }
        );
    }
    match control
        .call(Request::NodeStatus)
        .await
        .map_err(|e| e.to_string())?
    {
        Response::Node { node } => print_node(&node),
        other => return Err(format!("unexpected reply: {other:?}")),
    }
    Ok(())
}

async fn login(state: &Path, key_file: Option<&Path>) -> Result<(), String> {
    let auth_key = match key_file {
        None => None,
        Some(p) if p == Path::new("-") => {
            let mut key = String::new();
            std::io::stdin()
                .read_to_string(&mut key)
                .map_err(|e| e.to_string())?;
            Some(key.trim().to_owned())
        }
        Some(p) => Some(
            std::fs::read_to_string(p)
                .map_err(|e| format!("{}: {e}", p.display()))?
                .trim()
                .to_owned(),
        ),
    };
    let node = node_call(state, Request::NodeLogin { auth_key }).await?;
    print_node(&node);
    Ok(())
}

async fn doctor(project: &Path) -> Result<(), String> {
    let project =
        std::fs::canonicalize(project).map_err(|e| format!("{}: {e}", project.display()))?;
    let env = crate::envcap::capture_login_env().map_err(|e| e.to_string())?;
    let opts = claude_code_agent::SessionOptions {
        cwd: Some(project.clone()),
        setting_sources: Some(vec!["user".into(), "project".into(), "local".into()]),
        clear_env: !env.is_empty(),
        env: env.clone(),
        ..claude_code_agent::SessionOptions::default()
    };
    let session = RealLauncher::new(&env)
        .launch(opts)
        .await
        .map_err(|e| e.to_string())?;
    println!("project: {}", project.display());
    if let Some(init) = session.initialize_response() {
        println!(
            "initialize: {}",
            serde_json::to_string_pretty(init).unwrap_or_default()
        );
    }
    match session.mcp_status().await {
        Ok(mcp) => println!(
            "mcp servers: {}",
            serde_json::to_string_pretty(&mcp).unwrap_or_default()
        ),
        Err(e) => println!("mcp servers: unavailable ({e})"),
    }
    session.close().await;
    Ok(())
}

/// Shows or sets the project this host takes Cove problem reports in. The daemon reads the setting on every
/// report, so it takes effect without a restart.
fn self_improve(state: &Path, path: Option<&str>) -> Result<(), String> {
    let store = crate::store::Store::open(state).map_err(|e| e.to_string())?;
    let shown = |id: &cove_proto::ProjectId| {
        store.project(id).map_or_else(
            || id.to_string(),
            |p| format!("{} ({}, {})", p.path, p.name, p.id),
        )
    };
    match path {
        None => {
            match crate::improve::load(state, &store).map_err(|e| e.to_string())? {
                Some(id) => println!("reports go to {}", shown(&id)),
                None => println!("off"),
            }
            Ok(())
        }
        Some("off") => {
            crate::improve::save(state, None).map_err(|e| e.to_string())?;
            println!("off: this host takes no reports");
            Ok(())
        }
        Some(path) => {
            let id = crate::improve::project_at(&store, Path::new(path))
                .ok_or_else(|| format!("no project at {path}; add it in Cove first"))?;
            crate::improve::save(state, Some(&id)).map_err(|e| e.to_string())?;
            println!("reports go to {}", shown(&id));
            Ok(())
        }
    }
}

fn account(state: &Path, cmd: AccountCmd) -> Result<(), String> {
    use crate::accounts;
    let path = accounts::file_path(state);
    let current = accounts::load(&path).map_err(|e| e.to_string())?;
    let mut roster = crate::roster::Roster::load(state)?;
    match cmd {
        AccountCmd::Import { file } => {
            let n = roster.import(&std::fs::read(file).map_err(|e| e.to_string())?)?;
            roster.save(state).map_err(|e| e.to_string())?;
            println!("merged {n} seat labels, no credentials imported");
        }
        AccountCmd::Share { group } => {
            if !accounts::valid_id(&group) {
                return Err("invalid group name".into());
            }
            roster.group = (group != "off").then_some(group);
            roster.save(state).map_err(|e| e.to_string())?;
            println!("pool sharing: {}", roster.group.as_deref().unwrap_or("off"));
        }
        AccountCmd::Add { id, name, email } => {
            if let Some(email) = &email {
                roster.enroll(&id, email)?;
            }
            let token = if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                rpassword::prompt_password(format!("Claude setup token for {id} (hidden): "))
                    .map_err(|_| "could not read the setup token")?
            } else {
                let mut line = String::new();
                std::io::stdin()
                    .read_line(&mut line)
                    .map_err(|_| "could not read the setup token")?;
                line
            };
            let name = match (&email, name.is_empty()) {
                (Some(email), true) => email.clone(),
                _ => name,
            };
            let added =
                accounts::Account::new(&id, &name, token.trim()).map_err(|e| e.to_string())?;
            let replaced = current.iter().any(|a| a.id == id);
            accounts::save(&path, &accounts::upsert(current, added)).map_err(|e| e.to_string())?;
            let removals_file = accounts::removals_path(&path);
            let mut removals =
                accounts::load_removals(&removals_file).map_err(|e| e.to_string())?;
            if removals.remove(&id).is_some() {
                accounts::save_removals(&removals_file, &removals).map_err(|e| e.to_string())?;
            }
            if email.is_some() {
                roster.save(state).map_err(|e| e.to_string())?;
            }
            println!(
                "{} account `{id}`; new Claude processes use it",
                if replaced {
                    "replaced the token of"
                } else {
                    "added"
                }
            );
        }
        AccountCmd::List => {
            println!("pool sharing: {}", roster.group.as_deref().unwrap_or("off"));
            for (id, email) in &roster.seats {
                if !current.iter().any(|a| &a.id == id) {
                    println!("{id}\t{email}\tpending local login");
                }
            }
            if current.is_empty() {
                println!("no accounts: `claude` uses this Mac's own login");
            }
            for a in &current {
                println!("{}\t{}", a.id, a.name);
            }
        }
        AccountCmd::Remove { id } => {
            if roster.seats.remove(&id).is_some() {
                roster.save(state).map_err(|e| e.to_string())?;
            }
            let removals_file = accounts::removals_path(&path);
            let removals = accounts::load_removals(&removals_file).map_err(|e| e.to_string())?;
            // Another host of the pool may hold the id, so a removal is recorded even when this host lacks it.
            if !accounts::valid_id(&id) {
                return Err(accounts::AccountError::InvalidId.to_string());
            }
            let (rest, removals) =
                accounts::remove(current, removals, &id, std::time::SystemTime::now());
            // The removal first: a crash before the accounts write leaves it for a rerun or the next sync.
            accounts::save_removals(&removals_file, &removals).map_err(|e| e.to_string())?;
            accounts::save(&path, &rest).map_err(|e| e.to_string())?;
            println!(
                "removed account `{id}` from the pool; hosts sharing it drop it on the next sync"
            );
        }
    }
    Ok(())
}
