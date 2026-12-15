# Agent Messaging Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Any Claude session (or any MCP client) on any cove host can list hosts and sessions, send a message to any session on any host, and watch or read any session — with the cove app closed.

**Architecture:** Hosts discover each other through a new `peers()` in the `tailscale-rs` fork and dial each other with the existing `cove-net` client. One new wire request, `Deliver`, turns a message into a queued prompt with a `From:` line. An `agents` core in cove-host runs every primitive as a cove `Request` against this host's own dispatch or a peer's `Control`; an HTTP MCP endpoint on `127.0.0.1:7444` exposes that core as tools, and every session is started with that endpoint in its MCP config.

**Tech Stack:** Rust 2024, tokio, axum 0.8, `claude-code-agent` 0.14 (`SdkMcpServer::handle`, `SessionOptions.extra_args`/`allowed_tools`), `tailscale-rs` fork, cove-net/cove-proto.

**Spec:** `docs/superpowers/specs/2026-12-15-agent-messaging-design.md`

## Global Constraints

- Work in a git worktree on branch `agent-messaging` cut from `main` (`490a5f7` or later). The shared working copy carries another session's uncommitted changes; never edit, stash or commit them.
- Before committing anything that touches `crates/cove-proto/src/msg.rs`, `crates/cove-host/src/session.rs` or `crates/cove-host/src/daemon.rs`, message session `cove-73` (it changes the same files on its own branch). Whoever lands second rebases.
- Address format: `<host>/<session>`. Delivered prompt text: `From: <from>\n\n<text>` (a `/mcp` client without a session: `From: <host>\n\n<text>`).
- MCP endpoint: `127.0.0.1:7444`, routes `POST /mcp` and `POST /mcp/{session}`; server name `cove`; `allowed_tools` entry `mcp__cove`.
- `API_REVISION` stays 1.
- No hop limits, rate limits, roles or message wrapping beyond the `From:` line (spec "Principles").
- Lints: workspace denies `unwrap_used`, `expect_used`, `panic`, `indexing_slicing` outside tests; `#![forbid(unsafe_code)]`. `cargo clippy --workspace --all-targets` and `cargo test -p <crate>` clean in every task.

## Review Focus

1. **Target host unreachable** (offline, wrong name): `send`/`status`/`wait` return a tool error within ~10 s, never hang. → test in Task 5.
2. **`send` to a session whose turn is running**, including the caller's own session mid-turn: returns "accepted" at once, the prompt runs after the turn. → test in Task 5.
3. **`wait` on a session already in an `until` status** returns at once; a peer connection that drops mid-`wait` returns an error, not a hang. → test in Task 5.
4. **Bad input** (malformed address, unknown session, unknown project, unknown tool): an MCP result with `isError: true` carrying the message, never a JSON-RPC transport failure or a 500. → test in Task 6.
5. **A tailnet caller claiming another host in `from`** is refused with `Forbidden`. → unit test in Task 3.

---

### Task 1: Peer list in the `tailscale-rs` fork, and `Node::peers` / `Node::assigned_name`

**Files:**
- Fork (clone `https://github.com/nguyenvanduocit/tailscale-rs` to `~/projects/tailscale-rs`, branch `peers-list` from `1a32fe7`): `crates/ts_runtime/src/peer_tracker.rs`, `src/lib.rs`
- Modify: `Cargo.toml` (workspace `[patch."https://github.com/tailscale/tailscale-rs"]` → fork at the new rev; this also carries `1a32fe7`'s Windows fix), `crates/cove-net/src/node.rs`

**Interfaces:**
- Produces (fork): `Device::peers(&self) -> Result<Vec<NodeInfo>, Error>` — every peer, waiting for the first state update like `peer_by_name`.
- Produces (cove-net): `Node::peers(&self) -> Result<Vec<Peer>, NetError>`; `Node::assigned_name(&self) -> Result<String, NetError>` — first label of `self_node().hostname` as assigned by control.

- [ ] **Step 1:** In `PeerTracker`, add message `all_peers` returning `Vec<Node>` (all of `txn.Peers`), queued in `pending_requests` as `Pending::AllPeers` until `seen_state_update`, and answered where the other `Pending` variants are flushed. Add `Device::peers` in `src/lib.rs` next to `peer_by_name`.
- [ ] **Step 2:** `cargo build` and `cargo test -p ts_runtime` in the fork pass.
- [ ] **Step 3:** Commit in the fork: `ts_runtime: list every peer (Device::peers)`.
- [ ] **Step 4: GATE — ask the user before `git push origin peers-list`** (outward-facing). After the push, check with `git ls-remote origin peers-list`.
- [ ] **Step 5:** Add the `[patch]` section to the workspace `Cargo.toml` pointing at the pushed rev; add `Node::peers` and `Node::assigned_name` in `crates/cove-net/src/node.rs`.
- [ ] **Step 6:** `cargo build --workspace` passes; `Cargo.lock` shows `tailscale` from the fork rev.
- [ ] **Step 7:** Commit: `feat(net): list tailnet peers and the assigned node name`.

### Task 2: `AgentAddr` and `Request::Deliver` in cove-proto

**Files:**
- Modify: `crates/cove-proto/src/msg.rs`, `crates/cove-proto/src/lib.rs` (re-export)
- Test: `crates/cove-proto/src/msg.rs` (`#[cfg(test)]`)

**Interfaces:**
- Produces: `pub struct AgentAddr { pub host: String, pub session: Option<SessionId> }` with `Display` (`host/session`, or `host` when `session` is `None`) and `FromStr` (error type `AddrError`; rejects empty host, empty session after `/`, more than one `/`). Serde as the `Display` string.
- Produces: `Request::Deliver { session: SessionId, from: AgentAddr, text: String }` → `Response::Ok`.

- [ ] **Step 1: Write failing tests** `agent_addr_round_trips`: `"cove-host-mini/01JF".parse()` gives host `cove-host-mini`, session `Some("01JF")`, and `to_string()` gives the input back; `"cove-host-mini"` gives `session: None`; `""`, `"/x"`, `"h/"`, `"h/a/b"` are errors. `deliver_serializes`: `Request::Deliver` round-trips through `encode`/`decode` with `from` as a string.
- [ ] **Step 2:** `cargo test -p cove-proto agent_addr` → FAIL (type missing).
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p cove-proto` → PASS.
- [ ] **Step 5:** Commit: `feat(proto): agent address and Deliver request`.

### Task 3: `Deliver` in the daemon

**Files:**
- Create: `crates/cove-host/src/deliver.rs` (pure rules)
- Modify: `crates/cove-host/src/daemon.rs` (dispatch arm), `crates/cove-host/src/lib.rs`
- Test: `crates/cove-host/src/deliver.rs` (unit), `crates/cove-host/tests/daemon.rs`

**Interfaces:**
- Produces: `deliver::allowed(caller: &Caller, from: &AgentAddr) -> bool` — `Caller::Local` → true (the machine's owner can already do everything); `Caller::Tailnet { hostname }` → `from.host == hostname`.
- Produces: `deliver::prompt_text(from: &AgentAddr, text: &str) -> String` → `format!("From: {from}\n\n{text}")`.
- Dispatch arm: refused → `ErrorCode::Forbidden`; else `done(self.handle(&session)?.prompt(prompt_text(..), vec![]).await)`.

- [ ] **Step 1: Write failing unit tests** `tailnet_sender_must_name_its_own_host` (`Tailnet{hostname:"a"}` + from host `"b"` → false; `"a"` → true), `local_sender_is_trusted`, `prompt_text_has_one_from_line` (`"From: a/01JF\n\nhi"`).
- [ ] **Step 2: Write failing integration test** `deliver_queues_a_prompt_with_from_line` in `tests/daemon.rs`: create a session with the simulator, call `Request::Deliver { from: "other/01X".parse()?, text: "hi" }`, attach, assert a `EventKind::UserPrompt` with text `"From: other/01X\n\nhi"`; `Deliver` to an unknown session → `ErrorCode::NotFound`.
- [ ] **Step 3:** Run both → FAIL.
- [ ] **Step 4:** Implement.
- [ ] **Step 5:** `cargo test -p cove-host deliver` → PASS.
- [ ] **Step 6:** Update the spec: the `Deliver` handler trusts local callers (they already hold every local request), and a host without a node addresses itself by its machine name (`host_name`), since `--no-tailnet` leaves `node_name` unset (`cli.rs:238`). Commit: `feat(host): deliver messages from other agents as prompts`.

### Task 4: Peer directory and daemon config

**Files:**
- Create: `crates/cove-host/src/peers.rs`
- Modify: `crates/cove-host/src/daemon.rs` (`DaemonConfig`, `Daemon`, `DaemonHandle`), `crates/cove-host/src/cli.rs:231-239`, `crates/cove-host/tests/daemon.rs` (`start` helper)

**Interfaces:**
- Produces: `pub enum Discovery { Tailnet, Fixed(Vec<(String, Dialer)>) }` — `Fixed` is for tests and for hosts without a node.
- Produces: `DaemonConfig.discovery: Discovery`, `DaemonConfig.mcp_addr: Option<SocketAddr>` (`None` = no MCP endpoint, sessions get no MCP config).
- Produces: `Peers::hosts(&self) -> Vec<String>` (other cove hosts: `Fixed` names, or `Node::peers()` names starting `cove-host-` minus self; empty when the node is down); `Peers::control(&self, host: &str) -> Result<Arc<Control>, AgentError>` (one cached `Resilient` per host, `Dialer::Tailnet(node, host)` or the fixed dialer; `AgentError::Unreachable(host)` if no connection within 10 s).
- Produces: `Daemon::self_name(&self) -> String` — `Node::assigned_name()` when the node is up, else `node_name`, else `host_name`.
- Produces: `DaemonHandle::mcp_addr(&self) -> Option<SocketAddr>` (actual bound address, for tests binding port 0).
- `cli.rs`: `discovery: Discovery::Tailnet` (with `--no-tailnet`: `Discovery::Fixed(vec![])`), `mcp_addr: Some(([127,0,0,1], 7444).into())`.

- [ ] **Step 1:** Implement; existing tests use `Discovery::Fixed(vec![])`, `mcp_addr: None`.
- [ ] **Step 2:** `cargo test -p cove-host` → PASS (no behaviour change yet).
- [ ] **Step 3:** Commit: `feat(host): peer directory over the tailnet`.

### Task 5: The `agents` core

**Files:**
- Create: `crates/cove-host/src/agents.rs` (I/O: routing), `crates/cove-host/src/agents/render.rs` (pure: transcript/result text, wait predicate)
- Test: `crates/cove-host/tests/agents.rs` (two daemons A and B in one process, `Discovery::Fixed` pointing at each other's unix socket)

**Interfaces:**
- Consumes: `Peers`, `Daemon::self_name`, `Daemon::dispatch(&Caller::Local, Request)`, `Daemon` push broadcast, `Control::pushes()`.
- Produces: `pub struct Agents` (cheap `Clone`), built by the daemon. Every method routes one `Request` through `async fn call(&self, host: &str, req: Request) -> Result<Response, AgentError>` (self → local dispatch, else `Peers::control`).

| Method | Returns |
|---|---|
| `whoami(me: &AgentAddr) -> Value` | address, host, and the session's project id + title when `me.session` is set |
| `hosts() -> Vec<HostEntry { name, is_self, reachable }>` | |
| `projects(host) -> Vec<ProjectInfo>` | |
| `sessions(host, project: Option<ProjectId>, include_archived) -> Vec<SessionInfo>` | all projects when `None` |
| `create_session(host, project, title, mode) -> AgentAddr` | |
| `send(from: &AgentAddr, to: &AgentAddr, text) -> ()` | `to.session` required |
| `status(target) -> SessionInfo` | found through `ListProjects` + `ListSessions{include_archived:true}` |
| `wait(target, until: Vec<SessionStatus>, timeout: Duration) -> WaitOutcome { status, timed_out }` | subscribe to pushes first, then read `status`; default `until` = every status but `Running` |
| `result(target) -> String` | `render::last_result(&LoadBefore{before_seq:u64::MAX, turns:1})` |
| `transcript(target, turns: u32, before_seq: Option<u64>) -> Transcript { text, before_seq: Option<u64> }` | `render::transcript`; `before_seq` = oldest seq returned, for paging |
| `interrupt(target) -> ()` | |

`AgentError` variants: `Unreachable(String)`, `NotFound(String)`, `BadAddress(String)`, `Host(ErrorCode, String)`; `Display` is the message the tool shows.

- [ ] **Step 1: Write failing unit tests** in `render.rs`: `last_result_joins_text_after_last_prompt` (events `UserPrompt, Text "a", ToolUse, Text "b", Done` → `"a\nb"`), `transcript_labels_roles` (`UserPrompt "hi"` → line starting `user: hi`; `Text` → `assistant: `; `ToolUse` → `tool: <name>`), `reached` (`Idle` ∈ default until → true; `Running` → false).
- [ ] **Step 2: Write failing integration tests** in `tests/agents.rs`, each with daemons A and B:
  - `send_reaches_a_session_on_another_host`: A's `Agents::send(from A/s1, to B/s2, "hi")` → B/s2 attach shows `UserPrompt "From: A/s1\n\nhi"`.
  - `send_to_a_running_session_is_accepted_at_once`: B/s2 scripted with a long turn; `send` returns `Ok` in < 1 s and the prompt runs after the turn (Review Focus 2).
  - `wait_returns_when_the_turn_ends` and `wait_on_idle_returns_at_once` (Review Focus 3).
  - `wait_errors_when_the_peer_goes_away`: stop daemon B during `wait` → `Err`, within 10 s.
  - `unreachable_host_fails_fast`: `Fixed` entry with a socket path that does not exist → `send` is `Err(Unreachable)` within 10 s (Review Focus 1).
  - `result_and_transcript_read_a_remote_session`: scripted reply `"done: 42"` → `result` = `"done: 42"`; `transcript(turns:1)` contains `user: From:` and `assistant: done: 42`.
  - `hosts_lists_self_and_peer`: A sees `[A (self), B]`.
- [ ] **Step 3:** `cargo test -p cove-host --test agents` → FAIL.
- [ ] **Step 4:** Implement.
- [ ] **Step 5:** `cargo test -p cove-host` → PASS.
- [ ] **Step 6:** Commit: `feat(host): agents core for cross-host list, send, wait and read`.

### Task 6: HTTP MCP endpoint

**Files:**
- Create: `crates/cove-host/src/mcp.rs`
- Modify: `crates/cove-host/Cargo.toml` (`axum = "0.8"`; dev: `reqwest = { version = "0.12", default-features = false, features = ["json"] }`), `crates/cove-host/src/daemon.rs` (start/stop the listener when `mcp_addr` is set)
- Test: `crates/cove-host/tests/mcp.rs`

**Interfaces:**
- Consumes: `Agents`.
- Produces: `mcp::tools(agents: Agents, me: AgentAddr) -> SdkMcpServer` named `cove`, one `SdkTool` per row of Task 5 (tool names: `whoami, hosts, projects, sessions, create_session, send, status, wait, result, transcript, interrupt`), each with a JSON input schema; addresses are strings parsed with `AgentAddr::from_str`; every `AgentError` becomes `ToolResult::error(msg)`; successes are `ToolResult::from_value(json)`. `wait` takes `until: [status]`, `timeout_s` (default 60, max 600).
- Produces: `mcp::serve(addr: SocketAddr, agents: Agents, self_name: impl Fn() -> String) -> Result<(SocketAddr, JoinHandle<()>), std::io::Error>`. Routes: `POST /mcp` (me = host only), `POST /mcp/{session}` (me = host/session; 404 if the session does not exist). Body: one JSON-RPC message → `SdkMcpServer::handle`; a message without `id` (notification) → `202` empty; else `200` `application/json`. Keep one `SdkMcpServer` per route key in a map so `notifications/cancelled` reaches the in-flight call.

- [ ] **Step 1: Write failing tests** in `tests/mcp.rs` (daemon with `mcp_addr: 127.0.0.1:0`):
  - `lists_all_tools`: `initialize` then `tools/list` on `/mcp/<s>` → the 11 names above.
  - `send_through_mcp_stamps_the_session`: `tools/call send {to:"<self>/<s2>", text:"hi"}` on `/mcp/<s1>` → s2 gets `UserPrompt "From: <self>/<s1>\n\nhi"`.
  - `bare_endpoint_stamps_host_only`: same on `/mcp` → `"From: <self>\n\nhi"`.
  - `bad_input_is_a_tool_error` (Review Focus 4): `to:"nope"`, unknown session, unknown tool name → HTTP 200 with `result.isError == true` (unknown tool: JSON-RPC error `-32602`), never 500.
  - `notification_gets_202`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p cove-host --test mcp` → PASS.
- [ ] **Step 5:** Commit: `feat(host): serve agent tools over HTTP MCP on loopback`.

### Task 7: Sessions start with the cove MCP server

**Files:**
- Modify: `crates/cove-host/src/session.rs` (`HostCtx`, `SessionOptions` at the spawn site), `crates/cove-host/src/daemon.rs` (fill `HostCtx.mcp_base`)
- Test: `crates/cove-host/tests/daemon.rs` (capturing launcher)

**Interfaces:**
- Produces: `HostCtx.mcp_base: Option<String>` (e.g. `http://127.0.0.1:7444`).
- Spawn site: when `mcp_base` is set, `extra_args += ["--mcp-config", r#"{"mcpServers":{"cove":{"type":"http","url":"<base>/mcp/<session>"}}}"#]` and `allowed_tools += ["mcp__cove"]`.

- [ ] **Step 1: Write failing test** `sessions_get_the_cove_mcp_server`: a launcher that records `SessionOptions` and delegates to the simulator; after the first prompt, `extra_args` contains `--mcp-config` followed by JSON whose `mcpServers.cove.url` ends with `/mcp/<session id>`, and `allowed_tools` contains `mcp__cove`. With `mcp_addr: None`, neither is present.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test -p cove-host` → PASS; `cargo clippy --workspace --all-targets` clean.
- [ ] **Step 5:** Commit: `feat(host): give every session the cove agent tools`.

### Task 8: Real-surface check and README

**Files:**
- Modify: `README.md` (section "Agents talking to each other": tools, address format, `127.0.0.1:7444`, trust model, external MCP clients via `claude mcp add --transport http cove http://127.0.0.1:7444/mcp`)

- [ ] **Step 1:** Build and run the branch's `cove-host run` with a temporary state dir and `--no-tailnet` on this Mac (not the installed LaunchAgent). Create two sessions with the real `claude`, prompt session 1: "Call mcp__cove__whoami, then mcp__cove__send to <session 2> the text ping". Expected: session 2's transcript shows `From: <host>/<s1>` + `ping` and a reply turn; no permission prompt appeared. This also settles the spec's MEDIUM (plain JSON responses accepted by Claude Code's HTTP transport).
- [ ] **Step 2: GATE — ask the user** before installing the branch build on two tailnet hosts; then verify `mcp__cove__hosts` on host A lists host B, and a `send` from A reaches B with the cove app closed.
- [ ] **Step 3:** Update README; commit: `docs: agent messaging`.
