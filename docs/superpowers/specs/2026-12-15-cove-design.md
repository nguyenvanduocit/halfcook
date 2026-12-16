# cove: a minimal Paseo-style chat for Claude Code — design

Date: 2026-12-15 · Status: approved by the owner (transport revised to the Rex model the same day)

## Intent

The owner wants Claude Code (the real `claude` CLI, with their own config, hooks, skills, MCP servers and subscription) as the agent engine, shown through a Paseo-style chat interface. cove keeps only: projects, sessions in a project, chat, and a host/client split so one desktop client drives agents on the owner's machines. The host/client and Tailscale design follows Rex (Superlogical), which the owner uses daily.

Assumption (not confirmed by the owner): the reason for a separate app is that Paseo carries far more than the owner uses; cove optimises for a small, fast, fully-Rust tool that behaves like the CLI.

## Goals

1. Create a project on a host: a name plus an absolute directory on that host.
2. Create, list, open, rename, archive and delete sessions in a project. A session is one Claude Code conversation.
3. Chat: stream assistant text and thinking, show tool calls with their results, subagent activity, cost at the end of a turn; send prompts, interrupt a turn, answer permission requests, AskUserQuestion and plan approval, switch permission mode and model.
4. A session lives on its host, not in the client: closing the client or losing the network does not stop the agent. Reopening shows the full conversation and any turn still running.
5. Host/client over the owner's tailnet. Login is Tailscale's browser login, embedded in both programs.
6. Several clients may attach to the same session at once; all see the same events.
7. Know without watching: a macOS notification when a session needs an answer, finishes a turn, or stops with an error, while the client window is not showing that session.
8. Paste or drop images (screenshots) into a prompt.
9. Read file edits as diffs, not raw tool input.
10. Open a long session fast: the newest turns first, older ones on scroll.
11. Sessions name themselves from the first prompt.
12. Type Vietnamese (macOS Telex/VNI input methods) in the composer.

## Non-goals

In v1: `/` and `@` autocomplete, a folder picker, importing terminal sessions, rewind/fork, context-usage display, search, keyboard switcher (all wanted later). Never: plugins, schedules, heartbeats, worktrees/workspaces, git UI, terminals, file panels, other agent providers, mobile or web clients, multi-user sharing, a self-describing API, synced host lists, ssh endpoints.

## Anti-goals (a failure even if it works)

- The agent behaves differently from the `claude` CLI on that host (different environment, config, missing hooks/skills/MCP).
- A session or its history is lost because a client disconnected or the host restarted.
- cove kills work the user started: the idle stop never ends a session that still has background tasks (a dev server, a long build) or a pending request.
- A session hangs silently: every state that needs the user (permission, question, plan, MCP sign-in) reaches the MacBook as a card and a notification.
- Anything reachable from outside the tailnet.
- Heavy resident processes on the host: one small Rust daemon plus the `claude` processes it supervises.

## Decided by the owner

- Rust. Client UI: `shadcn-rs` (https://github.com/nguyenvanduocit/shadcn-rs). Agent driver: `claude-sdk-rs`, crate `claude-code-agent` 0.14 (https://github.com/nguyenvanduocit/claude-sdk-rs).
- Network and login: Tailscale embedded in the programs via the official `tailscale` crate 0.8 (tailscale/tailscale-rs, experimental).
- Transport: the Rex model — WebSocket over TCP on the tailnet, one control connection for RPC plus one data connection per attached session.
- Platforms: macOS on Apple silicon. The host is deployed on mac-mini; the client runs on the owner's MacBook.

## Approaches considered (transport)

1. **WebSocket over tailscale-rs TCP, Rex model — chosen.** tailscale-rs's `TcpStream` implements `tokio::io::AsyncRead/AsyncWrite` and exposes `remote_addr()` (crates/net/overlay/ts_netstack_smoltcp/src/netsock/tcp/stream.rs), and the crate ships an axum integration (src/axum.rs), so a standard HTTP + WebSocket stack runs on it unchanged. WireGuard already encrypts and authenticates every packet, so no TLS layer is added. Rex carries live terminal traffic this way (observed: `GET /api/control` → 101, subprotocol `rex.control.v1`; data via `data.connect` tickets and `rex.data.terminal.v1`).
2. QUIC (`web-transport-quinn`) over tailscale-rs UDP. Needs a hand-written poll-based UDP adapter (tailscale-rs UDP exposes only async `send_to`/`recv_from`) and self-signed certificates with pinning (tailscale-rs issues no certificates); its only gain, no head-of-line blocking, does not matter at chat volume. Not chosen.
3. System tailscaled instead of an embedded node. Not chosen: the owner wants the programs to carry their own Tailscale login.

## Architecture

One Cargo workspace at `~/projects/cove`:

| Crate | Kind | Responsibility |
|---|---|---|
| `cove-proto` | lib, pure | Wire messages (serde), JSON codec, API revision. No I/O. |
| `cove-net` | lib | Embedded Tailscale node; the HTTP/WebSocket server on two listeners (tailnet TCP, local unix socket) with caller identification; the client side (control connection, data connections with tickets, reconnect). |
| `cove-host` | bin | The daemon: project/session store, Claude Code supervision, event log, fan-out to attached clients; its CLI talks to the running daemon over the unix socket. |
| `cove` | bin | The desktop client (shadcn-rs). |

Every crate: `#![forbid(unsafe_code)]`; clippy `unwrap_used`/`expect_used`/`panic` deny.

### Tailscale node and login (as Rex)

- One node per program: the host daemon as `cove-host-<machine>`, the client as `cove-<machine>`. Node state in `~/Library/Application Support/cove/<role>/tailscale/` (0600).
- The host daemon owns its node. `cove-host status` shows node state, tailnet name and a pending sign-in URL; `cove-host login` asks the running daemon for the sign-in URL and waits until authorised; `cove-host login --auth-key-file PATH|-` enrolls a headless node from a file or stdin, never argv, used only for first enrollment; `cove-host logout` forgets the node. These commands reach the daemon over its unix socket, like `rex server tailscale …`.
- The client shows a sign-in screen with "Open browser" until its node is authorised.
- The sign-in URL is also written to the daemon log.

### Listeners and caller identity

- **Tailnet**: HTTP on port 7443 of the host's tailnet IPv4 (plain HTTP inside WireGuard). A caller is admitted when `peer_by_tailnet_ip(remote_addr)` returns a node whose `tailnet` equals the host's own; its identity is that node's hostname. tailscale-rs does not expose the owning user (Rex admits only the node owner by default; cove cannot yet), so on the owner's single-person tailnet "same tailnet" means "the owner".
- **Local**: unix socket `~/Library/Application Support/cove/host/cove.sock`, mode 0600, so only the same user can connect; identity `local`. Used by the `cove-host` CLI and by tests.

### Connections (Rex model)

- **Control**: `GET /api/control`, WebSocket subprotocol `cove.control.v1`. Each WebSocket text message is one JSON message. Requests carry an `id`; responses echo it. Host-wide notifications (session list or status changes) are pushed on this connection.
- **Data**: `Attach{session, from_seq}` on the control connection returns a ticket. The client opens `GET /api/data?ticket=…`, subprotocol `cove.data.events.v1`; the host first replays the event log from `from_seq`, then streams live events. A ticket is single-use, valid 30 seconds, bound to the caller identity, the session and the subprotocol (Rex refuses a ticket used for a different subprotocol).
- One data connection per attached session keeps a long replay or a burst of tool output in one session from delaying RPC replies or other sessions.
- Max WebSocket message 16 MiB; a larger event is stored and sent with its oversized fields truncated and marked.
- Client reconnect: backoff from 0.5 s doubling to 10 s; re-open control, re-attach each open session from its last seen seq + 1.

### Protocol (cove-proto)

`Hello{api_revision}` first. It succeeds when the client's revision is within the host's supported range (`min_supported..=revision`, both 1 in v1), as Rex reports "revision 37 (supports 0 to 37)"; otherwise it is refused naming the client revision and the range.

Requests: `Hello{api_revision}`, `ListProjects` (each project carries `missing: bool` when its folder is gone), `CreateProject{name, path, create_dir}`, `DeleteProject`, `ListSessions{project, include_archived}`, `CreateSession{project, title?}`, `RenameSession`, `ArchiveSession`, `DeleteSession`, `Attach{session, from: Seq(n) | Tail{turns}}` → ticket, `LoadBefore{session, before_seq, turns}` → events (older history, on the control connection), `GetImage{session, image_id}` → bytes, `Prompt{session, text, images: [ImageInput{media_type, data}]}`, `AnswerElicitation{session, request_id, action: Accept{content}|Decline|Cancel}`, `Interrupt{session}`, `AnswerPermission{session, request_id, decision: Allow|AllowAlways|Deny{message}}`, `AnswerQuestion{session, request_id, answers}`, `AnswerPlan{session, request_id, approve, mode_after?}`, `SetPermissionMode{session, mode}`, `SetModel{session, model}`, and for the local CLI only: `NodeStatus`, `NodeLogin{auth_key?}`, `NodeLogout`.

Session events (each with a per-session monotonically increasing `seq`): a cove-owned mirror of `claude_code_agent::AgentEvent` (Text, Thinking, ToolUse, ToolResult, Subagent{parent_tool_use_id, event}, Done{cost}, Error), plus `UserPrompt`, `PermissionRequested{request_id, tool_name, input, decision_reason, suggestions}`, `QuestionRequested{request_id, questions}` (AskUserQuestion), `PlanRequested{request_id, plan}` (ExitPlanMode), `ElicitationRequested{request_id, server, message, url?, schema?}` (an MCP server asks for input or a sign-in link), `RequestResolved{request_id, by}`, `BackgroundTasks{tasks}` (mirror of `AgentEvent::BackgroundTasks`), `RateLimited{resets_at?}`, `StatusChanged{idle|running|waiting_for_user|stopped}`. `UserPrompt` carries `images: [image_id]`. `Error{message, kind}` with `kind` one of `generic | auth_expired | rate_limited | disk | project_missing | open_elsewhere`, so the client can show the fix. A field larger than 1 MiB is cut and the event carries `truncated: true`. One event is live only and never logged: `Draft{block: text|thinking, offset, text}`, a piece of the block Claude is writing, carrying the seq of the last logged event. It lasts until `UserPrompt`, `Text`, `Thinking`, `Done` or `Error` is logged (the whole `Text`/`Thinking` replaces it). A client attaching mid-block gets the draft so far as one `Draft` at offset 0.

Control pushes: `SessionsChanged{project}` (list, titles) and `StatusChanged{session, status}` for every session on the host, whether or not the client is attached; notifications are driven by these. cove-proto defines its own types so an SDK upgrade cannot change the wire format silently.

### Host: projects, sessions, storage

- Store: one `state.json` (projects and session metadata), written atomically (temp + rename).
- Project: `{id, name, path}`. `path` must be absolute and exist (or be created when `create_dir`).
- Session: `{id, project_id, title, title_source: auto|user, claude_session_id, created_at, status, archived}`. A new session takes its title from the first line of its first prompt, cut to 60 characters; a rename by the user wins and is never overwritten.
- Images: a pasted image is stored once at `sessions/<id>/images/<sha256>.<ext>` and sent to Claude as an image content block; PNG, JPEG, GIF or WebP, at most 5 MiB each and 10 per prompt.
- Event log: `sessions/<id>.jsonl`; every event is appended with its seq before fan-out; it is the only source of history for clients. A turn starts at a `UserPrompt`; `Attach{Tail{turns}}` and `LoadBefore` count turns this way. The host keeps a per-session index of turn-start seqs so a tail read does not scan the whole file.
- Same-as-CLI environment: at startup the daemon captures the user's login-shell environment (`$SHELL -lc 'env -0'`, refreshed by `cove-host reload`) and spawns `claude` with it. cove adds only the flags the SDK needs for stream-json and permission routing; settings sources are user + project + local; the starting permission mode is whatever the user's settings say. `cove-host doctor <project-path>` prints the CLI's init report (version, MCP servers, tools, model).
- Claude process: spawned on the first prompt with `cwd = project.path`; `resume = claude_session_id` when the session has one.
- Idle stop: after 5 minutes (`--idle-minutes`, default 5) with no running turn, no pending request and no running background task in the last `BackgroundTasks` event, the claude process stops; the next prompt resumes it. Status shows `idle` either way.
- MCP elicitation: the session's `OnElicitation` handler emits `ElicitationRequested` and waits like a permission request; a URL in it opens in the MacBook's browser from the card. First answer wins.
- Open elsewhere: before spawning with `resume`, the host looks for another running `claude` process whose arguments contain the same `claude_session_id`; if one exists the prompt fails with `Error{kind: open_elsewhere}` naming its PID. The client shows the terminal command for the session (`claude --resume <id>`, run in the project folder) with this warning.
- Failure kinds: the SDK's `authentication_failed` → `auth_expired` ("run `claude login` on <host>"); `rate_limit_event` → `RateLimited` with the reset time; a failed log append (disk full) → the session stops with `disk`, the daemon keeps running and other sessions continue; a missing project folder → `project_missing` and no retry loop.
- Host restart: sessions come back `stopped`; the next prompt resumes with Claude's context.
- Prompt during a running turn: queued FIFO across clients, sent when the turn ends; `UserPrompt` is emitted when sent.
- Permission, question and plan requests go to every attached client; the first answer wins, the rest see `RequestResolved`. No timeout (as the CLI). AskUserQuestion answers return through `ToolDecision::allow_with_input` with `answers` set; plan approval returns `allow()` then sets the chosen mode; "Always allow" returns the request's suggestions via `allow_and_remember`.
- Archive hides a session and stops its process; prompting un-archives. Delete session/project removes cove's records only (project delete refused while a turn runs). cove never deletes the project directory or Claude Code transcripts.
- macOS LaunchAgent via `cove-host install`; `cove-host run` for foreground.
- Tailscale key expiry: the host node's key expires after the tailnet's default (180 days) and the host then drops off the tailnet, where no client can reach it to say so. `cove-host status` and the README tell the owner to disable key expiry for `cove-host-<machine>` in the Tailscale admin console.

### Client UI

```
┌──────────────┬──────────────────────────────────────────────┐
│ ▾ mac-mini│  fix-login · ~/code/app        [mode ▾] [■]  │
│   ▾ app       │ ─────────────────────────────────────────── │
│     fix-login │  you: why does login redirect twice?         │
│     refactor  │  claude: Looking at the router…              │
│   + project   │   ▸ Read src/router.ts                       │
│ + host        │   ▸ Bash  rg "redirect" src   ✓              │
│               │  ┌ Allow Edit src/router.ts? ─────────────┐  │
│               │  │ [Allow] [Always] [Deny]                │  │
│               │  └────────────────────────────────────────┘  │
│ ● signed in   │ ┌──────────────────────────────────────────┐ │
│               │ │ message…                          [send] │ │
└──────────────┴──────────────────────────────────────────────┘
```

- Sidebar: hosts → projects → sessions with status dots; "+ project" (name + path on host + create checkbox); "+ host" (a host's Tailscale name, e.g. `cove-host-mac-mini`; tailscale-rs offers `peer_by_name` but no peer listing yet).
- Notifications: the client keeps a control connection to every known host while it runs (closing the window keeps the app in the Dock; ⌘Q quits). On `StatusChanged` to `waiting_for_user` (also elicitation), `running → idle` (turn finished) and `stopped` with an error, it posts a macOS notification naming the session and the reason, unless that session is open in a focused window. Clicking it opens the session.
- Images: ⌘V of an image on the clipboard or drop of image files adds thumbnails above the composer; each can be removed before sending. Sent images show in the user's message (fetched with `GetImage`).
- Diffs: Edit and MultiEdit render as a unified diff of `old_string` → `new_string` with the file path; Write renders as a new-file listing; when the tool result carries a structured patch, that is used instead.
- History: opening a session attaches with `Tail{turns: 20}`; scrolling to the top loads 20 more turns with `LoadBefore`.
- Status in the header: background tasks still running (count, names), rate-limit reset time, and an action line for each error kind.
- Text input: the composer must accept macOS input methods (preedit and commit), checked with Vietnamese Telex.
- Conversation: collapsible tool-call cards, subagent groups nested under their Agent/Task call, markdown, cost per turn; Permission card (Allow / Always / Deny); Question card (options, multi-select, "Other"); Plan card (Approve + mode / Keep planning); composer with send, Stop and mode select.
- Components: `shadcn` for every part of the window: chrome, conversation (message, bubble, trace, code block, message scroller), markdown and composer. cove pins a shadcn-rs `main` commit; shadcn-rs needs Rust ≥ 1.99.
- The client keeps no history; it remembers hosts and the last open session.

## Constraints and risks

- tailscale-rs is experimental (pre-1.0): pin the exact version. Peers may be reached through DERP relays (one peer is relayed today).
- The UI libraries are memory-heavy to build: build the client on the MacBook; on mac-mini build only `cove-host`.
- `claude-code-agent` drives the CLI in stream-json mode: TUI-only slash commands are unavailable; prompts starting with `/` pass through as text and work for skills/custom commands.

## Verified capabilities this design relies on

- claude-code-agent: image content blocks in the protocol (`protocol.rs`, `"image"`), `OnElicitation`, `AgentEvent::BackgroundTasks`, `rate_limit_event` and `authentication_failed` handling (`agent.rs`).
- shadcn-rs gui: macOS input-method events (`Ime::Preedit` / `Ime::Commit` in `compositor/input_log.rs`); the composer (`gui::text_input`) receives them.

## Left to the builder

Exact versions of non-pinned crates; the notification crate (`notify-rust` or `mac-notification-sys`) and clipboard crate (`arboard`) if shadcn-rs has no image clipboard; how the open-elsewhere process scan is done (`sysinfo` expected); module layout; HTTP framework details (axum with tailscale-rs's axum integration is expected); reconnect jitter; visual details within shadcn's default style; logging (tracing to a file in the state dir).
