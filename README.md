<p align="center">
  <img src="docs/assets/halfcook-banner.png" alt="halfcook — the hard half, cooked. The rest is yours." width="100%">
</p>

<p align="center">
  <b>The hardest half of an AI agent app, already cooked.</b><br>
  Networking, connections, agent management and agent-to-agent messaging are done.<br>
  The product on top is yours to cook, with your own AI.
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-orange.svg"></a>
  <img alt="Rust 1.99" src="https://img.shields.io/badge/rust-1.99-b7410e.svg?logo=rust">
  <img alt="Platforms" src="https://img.shields.io/badge/platforms-macOS%20%7C%20iOS%20%7C%20Linux%20host%20%7C%20Windows%20host-555.svg">
</p>

---

## Why half-cooked

"Half" here is not the easy half. It is the half that takes months, fails in ways a demo never shows, and is where vibe coding gives up.

Opinionated apps and plugin systems never fit as well as software you shape yourself, and with an AI agent shaping it yourself is now cheap. Screens, flows and features are the part an AI cooks well. A connection that recovers on a lossy network, an agent process that outlives a daemon restart, two agents on different machines handing work to each other: an AI does not get those right by prompting, and neither do most humans on the first try.

halfcook ships that half finished and leaves the rest as a working, readable app that you are expected to change. Fork it, open it in Claude Code, and cook the features you want.

## The hard half, cooked

**Network**
- An embedded Tailscale node in every host and app: no Tailscale app, no open ports, no VPN setup.
- A patched tailscale-rs: TCP tuned for lossy links, UDP that keeps running through connection resets on Windows, and no panic or permanent stop when the network drops.
- Direct `wss://` routes behind your own TLS proxy, admitted by revocable tokens, for networks that block Tailscale.

**Connections**
- Keepalive, reconnect, and catch-up: reopen a session and it replays what you missed.
- Sessions keep running on the host while every client is closed, asleep or offline.
- One typed protocol shared by host, desktop and phone, so a change breaks at compile time, not in production.

**Agent management**
- A host daemon that drives the `claude` CLI per project and session, on macOS, Linux and Windows.
- Agent processes survive a host restart: the daemon hands their open pipes to its new self and takes them over.
- Several Claude accounts: each new process runs on the least busy one, and a rate-limited session resumes the same conversation on another.
- Terminals on the host, opened from a project on macOS, Linux and Windows: the shell keeps running while apps come and go, survives a host restart on macOS and Linux, and agents drive it through MCP tools.

**Agent communication**
- Every session gets MCP tools to find, create, message, watch, wait on and interrupt sessions on any host.
- Messages queue behind a running turn and arrive as prompts naming the sender; watch notices report finish, errors, questions and lost connections.

**Client**
- One Rust codebase for the macOS app and the iPhone app, on [shadcn-rs](https://github.com/nguyenvanduocit/shadcn-rs).

| Crate | Role |
|---|---|
| [`cove-proto`](crates/cove-proto) | Wire protocol: messages and session addresses |
| [`cove-net`](crates/cove-net) | Transport: embedded tailnet, WebSocket + JSON, direct links and tokens |
| [`cove-host`](crates/cove-host) | Host daemon: projects, sessions, `claude` processes, accounts, MCP tools |
| [`cove-term`](crates/cove-term) | Terminal screens and snapshots |
| [`cove`](crates/cove) | The app: the part you cook |

The crates, binaries and paths carry the working name `cove`.

## How it fits together

```mermaid
flowchart LR
    subgraph you["Your devices"]
        mac["cove app<br/>macOS"]
        ios["cove app<br/>iPhone"]
    end
    subgraph box["Machine with your code"]
        host["cove-host"]
        claude["claude CLI<br/>sessions"]
        mcp["MCP tools<br/>127.0.0.1:7444"]
        host --> claude
        claude --> mcp --> host
    end
    other["other cove-hosts"]
    mac -- "tailnet or wss + token" --> host
    ios -- "tailnet or wss + token" --> host
    host <-- "tailnet" --> other
```

Sessions keep running on the host when the app is closed. Reopening a session replays what you missed.

## Quick start

Requirements: Rust (the pinned toolchain in `rust-toolchain.toml` installs itself), a signed-in `claude` CLI on the host, and a Tailscale account.

**1. Start a host** on the machine that has your code:

```sh
cargo build --release -p cove-host
mkdir -p ~/cove-bin && cp target/release/cove-host ~/cove-bin/
~/cove-bin/cove-host install     # starts at login
~/cove-bin/cove-host status      # prints a sign-in link the first time
```

Approve the node `cove-host-<machine>` from the link, then choose **Disable key expiry** for it in the Tailscale admin console.

**2. Run the app:**

```sh
cargo run --release -p cove
```

Approve the app's own node the same way. Then **+ host** with the host's node name (e.g. `cove-host-mac-mini`), **+ project** (type or browse a folder on the host), and **+ session**.

No tailnet? Run the host with `--direct` behind a TLS proxy and connect with a token link: see [direct connections](docs/host.md#direct-connections-no-tailnet).

## Start cooking

Open the repository in Claude Code. [`AGENTS.md`](AGENTS.md) tells the agent how to build, test, drive the running app through devtools, and research how other agent clients solved the same problem.

- **Cook freely** in `crates/cove`: views, layout, flows, commands. That is the dish.
- **Change with care** in `cove-proto`, `cove-net`, `cove-host` and `cove-term`: the foundation, shared by every client and host you run.

```sh
scripts/install-app.sh dev        # install a dev build next to the app you are using
scripts/install-host.sh           # update the installed host safely
scripts/install-ios.sh            # build and install on a paired iPhone
```

## Documentation

| Topic | |
|---|---|
| [Running a host](docs/host.md) | macOS, Linux, Windows, updating, direct connections, several Claude accounts, shared account pools |
| [Agents talking to each other](docs/agent-tools.md) | The MCP tools every session gets: find, message, watch and wait on sessions across hosts |
| [Development builds](docs/builds.md) | Build profiles, local shadcn-rs changes, build measurements |
| [Agent guide](AGENTS.md) | Task board, work order, peer research, builds, UI changes |

## Known limits

- After the host restarts, the app needs about 2–3 minutes to reach it again over the tailnet. tailscale-rs does not start a new WireGuard handshake when a peer stops answering; it waits for the old session to expire. Meanwhile the host shows "connecting…" and prompts are refused with "not delivered — Retry".
- Images can be pasted (⌘V), not dropped onto the window.

## Development

`COVE_HOST_SOCKET=/tmp/cove-dev-host/cove.sock cargo run -p cove` connects the app straight to a local host started with `cove-host --state-dir /tmp/cove-dev-host run --no-tailnet`, with no tailnet.

## License

[MIT](LICENSE) © nguyenvanduocit
