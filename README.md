# cove

A desktop chat client for Claude Code sessions that run on another Mac.

- **cove-host** runs on the machine that has your code and the `claude` CLI (signed in). It keeps projects and sessions, drives `claude`, and joins your tailnet as its own node.
- **cove** is the desktop app. It joins the same tailnet and talks to one or more hosts.

Neither needs the Tailscale app: each embeds its own tailnet node.

For local development, see [building Cove and working on shadcn-rs](docs/builds.md).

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

To update a host built from this checkout, run `scripts/install-host.sh` (`COVE_HOST_BIN` names the installed path). It moves the new program over the old one as a new file: macOS kills every start of a program file overwritten in place.

Other commands: `cove-host reload` (restart), `cove-host logout`, `cove-host doctor <project path>` (what `claude` sees there: MCP servers, login).

State lives in `~/Library/Application Support/cove/host`; the log is `cove-host.log` there.

### Linux host

Build on the machine (`cargo build --release -p cove-host`), or cross-build from a Mac with `cargo zigbuild --release -p cove-host --target x86_64-unknown-linux-gnu.2.36` (pick the glibc version of the host), then copy the binary to `~/cove-bin`. `cove-host install` writes the systemd user service `cove-host.service` and starts it. It runs while you are logged in; `sudo loginctl enable-linger $USER` keeps it running without a login.

Where there is no systemd user manager (a container), start `~/cove-bin/cove-host run` from the machine's own startup. The host needs direct access to Tailscale (`controlplane.tailscale.com`, `login.tailscale.com`, `derp*.tailscale.com` on TCP 443; UDP 3478 and 41641 for direct connections); it does not go through `http_proxy`/`https_proxy`.

State lives in `$XDG_DATA_HOME/cove/host` (`~/.local/share/cove/host`). Without `SHELL` set, the host passes its own environment to `claude` instead of a login shell's.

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

## Agents talking to each other

Every session runs with the `cove` MCP tools, so a Claude session can find and reach sessions on any cove host, with or without the app open:

| Tool | Does |
|---|---|
| `whoami` | your own address, host, project and title |
| `hosts` | this host and the other cove hosts on the tailnet, with whether each answers |
| `query_projects`, `query_sessions` | projects and sessions of every host at once, with filters (host, project, status, archived, text), sort, order and pages; hosts that do not answer are named in `failed_hosts` |
| `create_project`, `delete_project` | add or remove a project on a host |
| `create_session`, `rename_session`, `archive_session`, `unarchive_session`, `delete_session` | manage a session on any host |
| `send` | a message to a session; it arrives as a prompt starting with `From: <host>/<session>`, at once if that session is idle, after its current turn otherwise. With `watch`, the sender gets notices until that session has nothing left running |
| `watch`, `unwatch` | get notices about a session until `unwatch` |
| `status`, `wait` | a session's status, or block until it changes (default: until it is no longer running) |
| `result`, `transcript` | the last turn's text, or recent turns |
| `interrupt` | stop a session's turn (its queued prompts, including messages others sent it, are dropped) |

A session's address is `<host>/<session>`; `whoami` and `query_sessions` show it. `send` returns only that the message was accepted. Read the other session, wait for it, let it send you something, or watch it. A notice arrives as a prompt `From: <your host>` and names the session: it finished (with its last turn's text and errors), ended with an error such as `auth expired` or `rate limited`, waits for an answer, or stopped. A notice also comes when the connection to its host drops and when it comes back. The watch runs on the watcher's host, so a lost connection is still reported. A session reports idle only once its queued prompts and account resends are done, so a notice never comes between two turns.

Hosts find each other on the tailnet (nodes named `cove-host-…`) and talk directly. The host serves the tools on `127.0.0.1:7444`. Any MCP client on that machine can use them too: `claude mcp add --transport http cove http://127.0.0.1:7444/mcp`. Messages it sends say `From: <host>`; it cannot receive messages or notices, so it uses `wait`.

Trust: any device of your tailnet can already drive a host, and any program on a host's machine can use its endpoint and send as any of its sessions. There are no roles or limits on who messages whom. Update every host together: an older host refuses `send`.

## Known limits

- After the host restarts, the app needs about 2–3 minutes to reach it again. tailscale-rs does not start a new WireGuard handshake when a peer stops answering; it waits for the old session to expire. Meanwhile the host shows "connecting…" and prompts are refused with "not delivered — Retry".
- Images can be pasted (⌘V), not dropped onto the window.

## Development

`COVE_HOST_SOCKET=/tmp/cove-dev-host/cove.sock cargo run -p cove` connects the app straight to a local host started with `cove-host --state-dir /tmp/cove-dev-host run --no-tailnet`, with no tailnet.
