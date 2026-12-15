# cove

A desktop chat client for Claude Code sessions that run on another Mac.

- **cove-host** runs on the machine that has your code and the `claude` CLI (signed in). It keeps projects and sessions, drives `claude`, and joins your tailnet as its own node.
- **cove** is the desktop app. It joins the same tailnet and talks to one or more hosts.

Neither needs the Tailscale app: each embeds its own tailnet node.

## Install the host

On the host machine (Apple silicon macOS):

```sh
cargo build --release -p cove-host
mkdir -p ~/cove-bin && cp target/release/cove-host ~/cove-bin/
~/cove-bin/cove-host install     # LaunchAgent dev.cove.host, starts at login
# On the Mac that runs the app, `cove-host install --no-tailnet` serves only that app ("This Mac").
~/cove-bin/cove-host status      # prints a sign-in link the first time
```

Open the sign-in link and approve the node `cove-host-<machine>`. Then, in the Tailscale admin console, open that machine's menu and choose **Disable key expiry**; otherwise the host leaves the tailnet when its key expires.

Signing in without a browser: `cove-host login --auth-key-file <file>` (or `-` to read the key from stdin). The key is never passed on the command line.

Other commands: `cove-host reload` (restart), `cove-host logout`, `cove-host doctor <project path>` (what `claude` sees there: MCP servers, login).

State lives in `~/Library/Application Support/cove/host`; the log is `cove-host.log` there.

## Run the app

```sh
cargo run --release -p cove
```

The first start shows a sign-in screen for the app's own node; approve it the same way. Then **+ host** with the host's node name (e.g. `cove-host-mac-mini`), **+ project** (type or browse a folder on the host), and **+ session**.

Sessions keep running on the host when the app is closed. Reopening a session replays what you missed.

## Known limits

- After the host restarts, the app needs about 2–3 minutes to reach it again. tailscale-rs does not start a new WireGuard handshake when a peer stops answering; it waits for the old session to expire. Meanwhile the host shows "connecting…" and prompts are refused with "not delivered — Retry".
- Images can be pasted (⌘V), not dropped onto the window.

## Development

`COVE_HOST_SOCKET=/tmp/cove-dev-host/cove.sock cargo run -p cove` connects the app straight to a local host started with `cove-host --state-dir /tmp/cove-dev-host run --no-tailnet`, with no tailnet.
