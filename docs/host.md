# Running a host

`cove-host` runs on the machine that has your code and a signed-in `claude` CLI. It keeps projects and sessions, drives `claude`, and joins your tailnet as its own node: the machine does not need the Tailscale app.

## macOS (Apple silicon)

```sh
cargo build --release -p cove-host
mkdir -p ~/cove-bin && cp target/release/cove-host ~/cove-bin/
~/cove-bin/cove-host install     # LaunchAgent dev.cove.host, starts at login
~/cove-bin/cove-host status      # prints a sign-in link the first time
```

On the Mac that runs the app, `cove-host install --no-tailnet` serves only that app ("This Mac").

Open the sign-in link and approve the node `cove-host-<machine>`. Then, in the Tailscale admin console, open that machine's menu and choose **Disable key expiry**; otherwise the host leaves the tailnet when its key expires.

Signing in without a browser: `cove-host login --auth-key-file <file>` (or `-` to read the key from stdin). The key is never passed on the command line.

State lives in `~/Library/Application Support/cove/host`; the log is `cove-host.log` there.

### Updating

To update a host built from this checkout, run `scripts/install-host.sh` (`COVE_HOST_BIN` names the installed path). It moves the new program over the old one as a new file: macOS kills every start of a program file overwritten in place.

`cove-host reload` restarts the daemon on the installed program. Claude Code processes keep running and the restarted daemon takes them over; `--fresh` stops them instead, so each starts again on its next prompt (a new `claude` version, changed MCP config or environment).

### Other commands

| Command | Does |
|---|---|
| `cove-host status` | daemon and tailnet state |
| `cove-host logout` | sign the tailnet node out and forget its keys |
| `cove-host doctor <project path>` | start Claude Code in a project the way the host does and print what it loaded (MCP servers, login) |
| `cove-host run` | run the daemon in the foreground |

## Linux

Build on the machine (`cargo build --release -p cove-host`), or cross-build from a Mac with `cargo zigbuild --release -p cove-host --target x86_64-unknown-linux-gnu.2.36` (pick the glibc version of the host), then copy the binary to `~/cove-bin`. `cove-host install` writes the systemd user service `cove-host.service` and starts it. It runs while you are logged in; `sudo loginctl enable-linger $USER` keeps it running without a login.

Where there is no systemd user manager (a container), start `~/cove-bin/cove-host run` from the machine's own startup. The host needs direct access to Tailscale (`controlplane.tailscale.com`, `login.tailscale.com`, `derp*.tailscale.com` on TCP 443; UDP 3478 and 41641 for direct connections); it does not go through `http_proxy`/`https_proxy`.

State lives in `$XDG_DATA_HOME/cove/host` (`~/.local/share/cove/host`). Without `SHELL` set, the host passes its own environment to `claude` instead of a login shell's.

## Windows

`cove-host install` registers a Scheduled Task that runs the daemon at logon, with its log appended to a file.

## Direct connections (no tailnet)

Where a tailnet is not an option, a host can also listen on a plain address behind a reverse proxy that terminates TLS:

```sh
cove-host run --direct 0.0.0.0:7445
cove-host token add laptop --url wss://halfcook.example.dev   # prints a cove://connect?... link
cove-host token list
cove-host token remove laptop                                 # its next connection is refused
```

Paste the link into the app under **Settings → Hosts**. The link carries the token: treat it like a password. The host keeps only SHA-256 hashes of tokens, in `tokens.json` (0600) in its state directory.

## Several Claude accounts

By default `claude` uses the host's own login. To spread sessions over several accounts, create a token for each with `claude setup-token` and add it:

```sh
~/cove-bin/cove-host account add work --name "Work seat"   # paste the token, then Enter
~/cove-bin/cove-host account list
~/cove-bin/cove-host account remove work
```

Tokens are kept in `accounts.json` (mode 0600) in the state directory, and changes take effect at the next Claude start without a restart. Each new Claude process runs on the least busy account. When an account hits its rate limit, it rests until the reset time and the session's next prompt resumes the same conversation on another account. When an account's token is rejected, it stays unused until you add the account again with a new token. `account remove` (or Remove in the Account Pool panel) removes the account from every host of its pool group: the removal is kept in `accounts-removed.json`, and the token sync drops the account on the other hosts instead of bringing it back. Adding the account again on any host brings it back everywhere.

### Share an account pool

Use an updated client and host on each participating machine. Importing a seats export merges IDs and email labels into the host's private `pool.json` (0600). OAuth fields are ignored. Pending seats do not change the host's login. Authorize each account locally using the same ID on each machine.

```sh
cove-host account import seats.json
cove-host account list
cove-host account share my-team
cove-host account share off  # leave the group
```

Sharing defaults to off. Set the same group on trusted hosts to share imported seat IDs and coordinate the load of accounts configured on multiple machines. A connected client relays these updates every eight seconds. Emails and tokens stay on their original host. Group names select peers and do not authenticate clients. Only enable sharing if all clients with access to the host are trusted.

In **Settings → Hosts**, select **Manage** beside a machine. Its page shows the connection, platform, project count, session count and Account Pool. Search by email or seat ID, then select **Set up**. On This Mac, paste a Claude Code setup token in the masked field and select **Save on this Mac**. The app uses the installed `~/.cargo/bin/cove-host` CLI. On other hosts, copy the displayed command to Terminal (macOS) or PowerShell (Windows) on the target machine and enter the token at its hidden prompt. These commands assume the remote host was installed in `~/cove-bin`. If you need a new token, run `claude setup-token` on that machine.

“Configured” means the host has a local entry. Claude checks authorization when it launches. Tokens stay on the machine where they were entered.

The chat header shows the assigned seat during a turn and the last seat afterward. Existing history without a recorded seat shows “Not recorded”. The host uses the Rust SDK’s multi-account manager to register local accounts and disable rejected credentials. Streaming turns still use the session API for attachments and permission requests. The host never automatically resends a failed prompt.

Account Pool displays configured and pending counts including pending IDs from connected peers. Remote entries are temporary. The CLI lists local entries only. Scheduling is best effort. Concurrent launches may pick the same account, and the latest client update replaces previous load estimates. Hosts discard estimates after 30 seconds without an update.
