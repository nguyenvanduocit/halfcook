# Agent messaging: sessions on any host talk to each other

## Intent

Claude sessions run by cove-host on different Macs cannot see or reach each other today: every connection is client↔host, nothing tells a `claude` process who it is, and hosts never dial each other. The user wants agents to find each other across hosts, send each other messages, and read each other's state — with the cove app closed.

Use cases (user): an agent that hands work to agents on other hosts and collects results, and equal peers asking each other things. Cove does not model either role; it provides the means and the agents decide how to use them.

## Principles

- **Mechanism, not policy.** Cove provides as many primitives as it can (send, query, status, wait, result, transcript…) and imposes no roles, no hop or loop limits, no rate limits.
- **Mail, not RPC.** `send` returns only "accepted". There is no reply channel: the sender reads the target's state, or waits for the target to send something back.
- **A delivered message is a prompt with one header line**: `From: <host>/<session>`, then a blank line, then the body. No other wrapping.

## Goals

- Every cove session can list cove hosts, their projects and sessions, and address any session as `<host>/<session>`.
- `send` delivers a message to any session on any host as a new turn: it starts at once if the target is idle, and waits in the existing prompt queue if a turn runs.
- Any session can read any session's status, wait for its status to change, read its last result and its transcript.
- Any MCP client on the host's machine (Claude Code outside cove, Codex, scripts) can use the same tools.
- Hosts find each other on their own, through the host's embedded tailnet node, with no Tailscale app and no cove app running.
- The host part of `From:` cannot be forged by a peer host. The session part is the session named in the MCP URL and is trusted as given (user's pick: no per-session token).

## Non-goals

- No orchestrator, team or delegation concepts; no hop limit, loop detection or rate limit.
- No durable outbox: if the target host is unreachable, `send` fails and the sender decides whether to retry.
- No new access control. Any tailnet device can already call a host (`crates/cove-net/src/server.rs:216-235`), and any local process can call the MCP endpoint; agents inherit that trust model.
- No inbox for MCP clients that are not cove sessions: they can send and read, but nothing can be delivered to them.
- No client UI change. A delivered message shows in the chat as an ordinary user prompt starting with the `From:` line.
- The app's own host discovery (`crates/cove/src/discover.rs`, which shells out to the system `tailscale` CLI) is not changed here, though it could later use the same `peers()`.

## Approaches

**Transport between hosts** — considered: (A) hosts dial each other directly over their tailnet nodes; (B) relay through the cove app, like the account pool (`crates/cove/src/net.rs:544-585`); (C) a central hub host. **Picked A**: B stops working when the app is closed (user requires it to work without the app); C adds a single point of failure cove does not have today. A reuses the client stack the app already uses (`Dialer::Tailnet`, `Resilient`, `crates/cove-net/src/client.rs:29,326`).

**Host discovery** — considered: (A) add a full peer list to the `tailscale-rs` fork; (B) run the system `tailscale status` on the host like the app does; (C) have the app tell hosts about each other. **Picked A** (user): B breaks on hosts without the Tailscale app, which cove-host is designed not to need; C breaks with the app closed. The data already exists in `PeerTracker` (`tailscale-rs/crates/ts_runtime/src/peer_tracker.rs`), and the fork is already patched in `Cargo.toml:43-45`.

**Agent-facing surface** — considered: (1) an in-process SDK MCP server per session (`SessionOptions.mcp_servers`, `claude-code-agent/src/session.rs:327`); (2) a `cove-host agent …` CLI; (3) the daemon serves MCP over HTTP. **Picked 3** (user): one surface instead of two, usable by any MCP client, not only by sessions cove starts. Paseo does the same (`docs/references/paseo/packages/server/src/server/agent/agent-manager.ts:638-639`). (1) reaches only cove sessions; (2) needs its own local request types and an agent that knows the CLI exists.

**Delivery** — considered: (1) a new turn, queued if busy; (2) mailbox only, recipient pulls; (3) sender picks per send. **Picked 1** (user).

## Design

**Addressing**
- `AgentAddr { host: String, session: SessionId }`, written `<host>/<session>`. Session ids are ULIDs, unique per host only, hence the host part.
- `host` is the name the Tailscale control server assigned to the node (the first label of `self_node()`), not the requested `cove-host-<machine>` (`crates/cove-host/src/daemon.rs:32`). Control may de-duplicate a name (`cove-host-mac-1`), and the receiving host's `Caller::Tailnet { hostname }` is the assigned name (`crates/cove-net/src/server.rs:224-228`). The two must match, or every `Deliver` is refused. *(my call)*
- A host started with `--no-tailnet` has no node, addresses itself by its machine name, and sees only itself. *(my call)*

**`tailscale-rs` fork**
- Add `Device::peers() -> Vec<NodeInfo>`, backed by a new `PeerTracker` message that returns every peer, waiting for the first state update like `peer_by_name` does. Bump the fork rev in `Cargo.toml`.
- `cove-net`: `Node::peers() -> Vec<Peer>`.

**Wire between hosts (`cove-proto`)**
- New `Request::Deliver { session: SessionId, from: AgentAddr, text: String }` → `Response::Ok`.
- `API_REVISION` stays 1. Raising it would make every new client fail its `Hello` against hosts that have not upgraded yet (`crates/cove-proto/src/lib.rs:11-19`), cutting the updated app off from them. A host that has not upgraded closes the connection on the unknown `Deliver` (`crates/cove-net/src/server.rs:291-296`); `send` reports that as "host unreachable or too old". Hosts upgrade together, as the README already asks for account sharing. *(my call)*
- Everything else reuses existing requests: `ListProjects`, `ListSessions`, `CreateSession`, `Interrupt`, `LoadBefore`, `Attach`, and the `StatusChanged` push.

**MCP endpoint (`cove-host`)**
- The daemon serves MCP over HTTP (JSON-RPC over POST, JSON responses) on `127.0.0.1:7444`, next to the tailnet port 7443 (`crates/cove-net/src/lib.rs:23`). Loopback only: the `claude` processes run on the same machine, and the daemon's tailnet address lives in its userspace node, which local processes cannot reach. *(port: my call)*
- `/mcp/<session>`: tools act as that session of this host; `send` stamps `From: <this host>/<session>`. `/mcp`: the same tools for clients that are not cove sessions; `whoami` returns the host only and `send` stamps `From: <this host>`. *(my call)*
- JSON-RPC handling can reuse the SDK's transport-agnostic `SdkMcpServer::handle(&Value) -> Value` (`claude-code-agent/src/mcp.rs:318`) behind the HTTP route (MEDIUM: plain JSON responses without SSE must be enough for Claude Code's HTTP transport — check while building).
- Session start (`crates/cove-host/src/session.rs:746`): pass an MCP config `{"mcpServers":{"cove":{"type":"http","url":"http://127.0.0.1:7444/mcp/<session>"}}}`, and add `mcp__cove__*` to `allowed_tools`. Without that, every `send` or `wait` in a `Default`-mode session would wait for someone to answer in the app, and the feature would not work with the app closed.

**Host (`cove-host`)**
- `Deliver` handler: for a `Caller::Tailnet { hostname }`, refuse unless `from.host == hostname`; a `Caller::Local` is trusted, since it already holds every local request. Then `session.prompt("From: {from}\n\n{text}", vec![])` — the existing queue (`crates/cove-host/src/session.rs:593-605`) gives "now if idle, after the turn if busy".
- `peers` module: the set of other cove hosts from `Node::peers()` (names starting `cove-host-`, self excluded), with one lazily opened `Resilient` connection per host.
- `agents` module: one function per tool, taking the caller's address. A target on this host goes straight to the daemon; a target elsewhere goes through `peers`.

**Tools** (Claude sees `mcp__cove__<name>`)

| Tool | Does | Built on |
|---|---|---|
| `whoami` | own address, host, project | session state |
| `hosts` | this host + discovered cove hosts, reachable or not | `peers` |
| `query_projects(hosts?, query?, sort?, order?, limit?, cursor?)` | projects of every reachable host, filtered by host and by a substring of name or path; sorted by `host` (default), `name` or `path`; paged | `ListProjects` on each host |
| `query_sessions(hosts?, projects?, status?, archived?, query?, sort?, order?, limit?, cursor?)` | sessions of every reachable host with address, project name, title and status; `archived` is `false` (default), `true` or `any`; `query` matches title or project name; sorted by `created_at` (default, newest first), `title`, `status` or `host`; paged | `ListProjects` + `ListSessions` on each host |
| `create_project(host, name, path, create_dir?)` / `delete_project(host, project)` | add or remove a project on a host | `CreateProject` / `DeleteProject` |
| `create_session(host, project, title?, mode?)` | new session, returns its address | `CreateSession` |
| `rename_session(target, title)` | set a session's title | `RenameSession` |
| `archive_session(target)` / `unarchive_session(target)` | hide or restore a session | `ArchiveSession` |
| `delete_session(target)` | remove a session and its history | `DeleteSession` |
| `send(to, text)` | deliver; returns accepted or an error | `Deliver` |
| `status(target)` | status, title, reason | `ListSessions` |
| `wait(target, until?, timeout_s?)` | returns when the target's status enters `until` (default: anything but `Running`) or on timeout; returns the status reached | current status, then `StatusChanged` pushes |
| `result(target)` | text of the last finished turn | `LoadBefore` |
| `transcript(target, turns?, before_seq?)` | recent turns as plain text, with a cursor for older ones | `LoadBefore` |
| `interrupt(target)` | stop the target's running turn | `Interrupt` |

`interrupt` keeps the target's existing behaviour: it also drops the target's queued prompts (`crates/cove-host/src/session.rs:485`), including messages other agents delivered that `send` already reported as accepted. Mail can be lost; an agent that needs to know reads `transcript`. *(my call)*

## Left to the builder

- Text rendering of `result` / `transcript` (which `EventKind`s to include, how tool calls look).
- `wait` timeout default and cap, within Claude Code's MCP tool timeout.
- How the query tools fan out: every host at once; a host that fails is named in `failed_hosts` and the rest still return. Filtering, sorting and paging run on the calling host, so no wire change; the cursor is an offset into the sorted result, so a page can shift if sessions change between calls. *(my call)*
- Logging and error wording.
