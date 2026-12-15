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

### Several Claude accounts

By default `claude` uses the host's own login. To spread sessions over several accounts, create a token for each with `claude setup-token` and add it:

```sh
~/cove-bin/cove-host account add work --name "Work seat"   # paste the token, then Enter
~/cove-bin/cove-host account list
~/cove-bin/cove-host account remove work
```

Tokens are kept in `accounts.json` (mode 0600) in the state directory, and changes take effect at the next Claude start without a restart. Each new Claude process runs on the least busy account. When an account hits its rate limit, it rests until the reset time and the session's next prompt resumes the same conversation on another account. When an account's token is rejected, it stays unused until you add the account again with a new token.

### Share an account pool

Use an updated client and host on each participating Mac. Importing a seats export merges IDs and email labels into the host's private `pool.json` (0600). OAuth fields are ignored. Pending seats do not change the host's login. Authorize each account locally using the same ID on each machine.

```sh
cove-host account import seats.json
cove-host account list
cove-host account share my-team
cove-host account share off  # leave the group
```

Sharing defaults to off. Set the same group on trusted hosts to share imported seat IDs and coordinate the load of accounts configured on multiple machines. A connected Cove client relays these updates every eight seconds. Emails and tokens stay on their original host. Group names select peers and do not authenticate clients. Only enable sharing if all clients with access to the host are trusted.

In **Settings → Hosts**, select **Manage** beside a machine. Its page shows the connection, platform, project count, session count and Account Pool. Search by email or seat ID, then select **Set up**. On This Mac, paste a Claude Code setup token in the masked field and select **Save on this Mac**. The app uses the installed `~/.cargo/bin/cove-host` CLI. On other hosts, copy the displayed command to Terminal (macOS) or PowerShell (Windows) on the target machine and enter the token at its hidden prompt. These commands assume the remote host was installed in `~/cove-bin`. If you need a new token, run `claude setup-token` on that machine.

“Configured” means the host has a local entry. Claude checks authorization when it launches. Tokens stay on the machine where they were entered.

The chat header shows the assigned seat during a turn and the last seat afterward. Existing history without a recorded seat shows “Not recorded”. The host uses the Rust SDK’s multi-account manager to register local accounts and disable rejected credentials. Streaming turns still use the session API for attachments and permission requests. The host never automatically resends a failed prompt.

Account Pool displays configured and pending counts including pending IDs from connected peers. Remote entries are temporary. The CLI lists local entries only. Scheduling is best effort. Concurrent launches may pick the same account, and the latest client update replaces previous load estimates. Hosts discard estimates after 30 seconds without an update.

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
