# Child sessions (fork + side chat) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** From any cove session, open forks and side chats as child sessions (both with every tool) that live in the parent's right panel, many at once, also over MCP.

**Architecture:** A child is an ordinary session record with `parent: Option<Parent>`. The host records each Claude assistant message's uuid as a log marker; a child's first CLI start forks the parent's Claude session at that uuid (`--resume --fork-session --resume-session-at`); `kind` decides only whether the child can leave its parent. The app hides children from the sidebar and opens them as right-panel tabs reusing the session chat view.

**Tech Stack:** Rust 2024 workspace (cove-proto, cove-host, cove), claude-code-agent SDK (owner's crate, `~/projects/claude-code-agent`), shadcn-rs GUI.

**Spec:** `docs/superpowers/specs/2026-12-17-child-sessions-design.md`

**Peers read:** opencode forks "a child session with this session's history before a message"
(`docs/references/opencode/packages/core/src/plugin/skill/opencode/api/session/fork.md:3-8`); kandev forks only completed
turns (`docs/references/kandev/apps/backend/internal/orchestrator/conversation_fork.go:68-72`); orca copies the transcript
through an entry id (`docs/references/orca/src/main/claude/transcripts/claude-conversation-fork-worker-entry.ts:21-29`).

## Global Constraints

- Owner's working rules: no TDD and minimal tests: verify on the real surface (real CLI, cove MCP tools, the dev app). Add a test only where a task says so. Edit the main checkout, no worktrees.
- Cargo goes through `scripts/cargo` (AGENTS.md:60): while iterating `scripts/cargo check -p <crate>`; once at the end `scripts/cargo clippy --workspace --all-targets` and `scripts/cargo nextest run --workspace`.
- Install the host with `scripts/install-host.sh`; the app with `scripts/install-app.sh dev` (AGENTS.md:63-64).
- UI changes start with a mockup the owner agrees to (AGENTS.md "UI changes", `/mockup` skill) before UI code.
- Kanban card **T-019** tracks this work (format AGENTS.md:21-37); commits reference `T-019` and happen only when the owner asks.
- Publishing claude-code-agent to crates.io is outward-facing: ask the owner before `cargo publish`.
- Every child, side chat included, starts with the full tool set and cove's MCP server.
- Fork flags, verbatim: SDK `resume: Some(<parent claude id>)`, `fork_session: true`, `resume_session_at: Some(<uuid>)` (`$SDK/session.rs:289-299`).

## Review Focus

1. A parent that has never been prompted (no Claude session id): creating a child is refused with "this session has no conversation to fork yet". Checked in Task 5.
2. A child after its CLI restarts (Restart CLI, or host restart) resumes its own conversation, not its parent's. Checked in Task 5.
3. A fork made mid-turn, at an assistant message whose tool call has no result yet: the child starts and answers. If the CLI rejects it, the default fork point falls back to the last `Done`. Checked in Task 5.
4. Deleting a parent while a child runs: the child's CLI stops and its log and folder are gone; a child moved to the sidebar survives. Checked in Task 5.
5. A session logged before this ships (no markers): "New side chat" forks from its latest state; "from here" is not offered on its old messages. Checked in Tasks 5 and 8.

---

### Task 1: SDK reports the assistant message uuid

**Files:**
- Modify: `~/projects/claude-code-agent/src/agent.rs:22` (enum `AgentEvent`), `:541-570` (`to_events`)
- Modify: `~/projects/claude-code-agent/Cargo.toml` (version `0.17.2`), CHANGELOG if the repo has one
- Modify: `/Users/me/projects/cove/Cargo.toml` `[patch.crates-io]` (temporary path patch), `crates/cove-host/Cargo.toml:21,31` (version)

**Interfaces:**
- Produces: `AgentEvent::Message { uuid: String }`: emitted once per main-thread assistant frame that carries a `uuid`, **after** that frame's block events. Not emitted for subagent frames (`parent_tool_use_id` set). `AgentEvent` is already `#[non_exhaustive]`, so this is a minor change.

- [ ] **Step 0:** Create `.kanban/tasks/T-019-child-sessions.md` (format AGENTS.md:21-37) with one Gherkin scenario per Task 5 step and Task 8 Step 1 flow, add it to `.kanban/board.md` under Doing.
- [ ] **Step 1:** Add the variant with a doc comment ("The CLI's id for the assistant message whose blocks came just before; `--resume-session-at` takes it."). In `to_events`, for `InboundMessage::Assistant(a)` with `a.parent_tool_use_id.is_none()` and `a.uuid == Some(u)`, append `AgentEvent::Message { uuid: u }` after the block events.
- [ ] **Step 2:** In the SDK repo: `cargo clippy --all-targets` and `cargo test`. Expected: pass.
- [ ] **Step 3:** In cove `Cargo.toml` `[patch.crates-io]` add `claude-code-agent = { path = "../claude-code-agent" }` with a comment "until 0.17.2 is published", and set both cove-host deps to `0.17.2`. Run `scripts/cargo check -p cove-host`. Expected: fails only on the non-exhaustive match if any (none expected); fix by ignoring the variant until Task 3.
- [ ] **Step 4:** Before the final commit (Task 8), ask the owner to publish 0.17.2, then remove the path patch.

### Task 2: Protocol and store carry the parent link

**Files:**
- Modify: `crates/cove-proto/src/msg.rs:46-65` (SessionInfo), `:291-303` (CreateSession), `:881-915` (EventKind), Request enum (new MoveToSidebar)
- Modify: `crates/cove-host/src/store.rs:196-226` (create_session)
- Modify: struct literals at `crates/cove-host/src/store.rs:216`, `crates/cove-host/src/agents/query.rs:239`, `crates/cove/src/app.rs:1756`

**Interfaces:**
- Produces (cove-proto):
  - `pub enum ChildKind { Fork, SideChat }` (serde `snake_case`: `fork`, `side_chat`)
  - `pub struct Parent { pub session: SessionId, pub at: u64, pub kind: ChildKind }`
  - `SessionInfo.parent: Option<Parent>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`
  - `Request::CreateSession { …, #[serde(default)] parent: Option<NewChild> }` where `pub struct NewChild { pub session: SessionId, pub at: Option<u64>, pub kind: ChildKind }` (`at: None` = latest fork point; the host resolves it into `Parent.at`)
  - `Request::MoveToSidebar { session: SessionId }`
  - `EventKind::ClaudeMessage { uuid: String, claude_session: String }` (a fork-point marker; the app does not render it)
  - `EventKind::ForkedFrom { session: SessionId, at: u64, kind: ChildKind }`
- Produces (store): `Store::create_session(&mut self, project, title, mode, model, effort, parent: Option<Parent>) -> Result<SessionRecord, StoreError>`; `Store::children(&self, id: &SessionId) -> Vec<SessionRecord>` (direct children only).

- [ ] **Step 1:** Add the types and fields above; existing callers pass `parent: None`.
- [ ] **Step 2:** Make the app's event-to-item code ignore `ClaudeMessage` and `ForkedFrom` for now (Task 7 uses them).
- [ ] **Step 3:** `scripts/cargo check -p cove-proto -p cove-host -p cove`. Expected: clean.

### Task 3: Host records fork points and starts children

**Files:**
- Modify: `crates/cove-host/src/mapping.rs:13-15` (map `AgentEvent::Message`)
- Modify: `crates/cove-host/src/session.rs:1176-1296` (spawn_claude), `:1557-1590` (event loop, where `map_event` is called)
- Modify: `crates/cove-host/src/daemon.rs:688` (ListSessions), `:707-726` (CreateSession), `:745` (ArchiveSession), `:748-764` (DeleteSession), new MoveToSidebar arm
- Create: `crates/cove-host/src/children.rs`: the fork-point lookup and the move-to-sidebar log rewrite, kept out of session.rs and daemon.rs

**Interfaces:**
- Consumes: Task 1 `AgentEvent::Message`, Task 2 types.
- Produces:
  - `children::fork_point(log: &EventLog, at: Option<u64>) -> Result<Option<(u64, String, String)>, StoreError>`: `(seq, uuid, claude_session)` of the `ClaudeMessage` at `at`, or the latest one when `at` is `None`. `Ok(None)` when the log has no marker (old session).
  - `children::move_to_sidebar(store, child: &SessionId) -> Result<(), StoreError>`: refuses while the child runs.

- [ ] **Step 1: Markers.** The session event loop turns `AgentEvent::Message { uuid }` into `EventKind::ClaudeMessage { uuid, claude_session }` using the session's current Claude id (`remember_claude_id` path, `session.rs:1679-1690`). It is logged like any event but not pushed as visible content.
- [ ] **Step 2: CreateSession with `parent`.** In daemon.rs: the parent must exist and have a `claude_session_id`, else reply with the error "this session has no conversation to fork yet". Resolve `at` with `fork_point` (`None` marker = fork the latest state: store `at` = the parent log's last seq). Project, mode, model and effort default to the parent's. Write `EventKind::ForkedFrom { session, at, kind }` as the child's first event, then spawn it as any session.
- [ ] **Step 3: spawn_claude for a child.** When the record has `parent` and no `claude_session_id`: `resume = marker.claude_session` (or the parent's `claude_session_id` when there is no marker), `fork_session = true`, `resume_session_at = Some(marker.uuid)` only when a marker exists. When `parent.kind == SideChat` (every start): `tools = Some(vec![])`, `strict_mcp_config = true`, and leave out the cove MCP `--mcp-config` and `allowed_tools` (`session.rs:1264-1276`). The child's own id is stored by the existing `system/init` path (`session.rs:1557-1567`).
- [ ] **Step 4: Cascade.** ArchiveSession and DeleteSession apply to the session, then recursively to `store.children(..)`, each through its own handle (delete: `shutdown`, remove, `delete_session`). One `SessionsChanged` at the end.
- [ ] **Step 5: MoveToSidebar.** `children::move_to_sidebar`: refuse unless `kind == Fork` and the child is idle. Rewrite the child's log as the parent's events with `seq <= at` (and the images they reference copied into the child's folder), then the child's own events from `ForkedFrom` on, renumbered from 1 and written as temp file + rename. Then clear `parent`. `SessionsChanged`.
- [ ] **Step 6:** `scripts/cargo check -p cove-host` and `scripts/cargo test -p cove-host`. Expected: existing tests pass.

### Task 4: MCP tools for children

**Files:**
- Modify: `crates/cove-host/src/mcp.rs:163-197` (query_sessions schema), `:229-246` (create_session), new `move_to_sidebar` tool next to `:258-270`
- Modify: `crates/cove-host/src/agents.rs:511-534` (create_session), `:468` (query), `crates/cove-host/src/agents/query.rs:101` (SessionQuery)

**Interfaces:**
- Produces: `create_session` args gain `parent_session` (session address), `parent_at` (integer seq, optional), `kind` (`fork` | `side_chat`, default `side_chat` when `parent_session` is given). `AgentApi::create_session(&self, host, project, title, mode, parent: Option<NewChild>)`. `query_sessions` gains `parent` (session address): only that session's direct children. By default `query_sessions` lists only top-level sessions, as the sidebar does. `move_to_sidebar { session }`.

- [ ] **Step 1:** Add the args and the tool. A child's project comes from its parent, so with `parent_session` the `project` arg is ignored.
- [ ] **Step 2:** `scripts/cargo check -p cove-host`. Expected: clean.

### Task 5: Verify host behaviour on the real CLI

No new tests; this task is the proof for Tasks 1-4 and Review Focus 1-4.

- [ ] **Step 1:** `scripts/install-host.sh`; confirm with the `mcp__cove__hosts` tool that the host is up.
- [ ] **Step 2:** With the cove MCP tools on a scratch project: create session P, send "The secret word is KIWI. Reply ok." and wait. `create_session` child with `kind: side_chat`; send "What is the secret word? Run `ls`." Expected: it answers KIWI and runs `ls`. P's transcript has no trace of the question.
- [ ] **Step 3:** Fork with `kind: fork`; send "Run `ls` and tell me the secret word." Expected: a Bash call ran and the answer is KIWI.
- [ ] **Step 4 (Review Focus 3):** Send P "Run `sleep 30` with Bash, then say done." While it runs, create a side chat with no `parent_at`. Expected: the child answers and P's turn finishes with "done". If the CLI rejects the fork at the pending tool call, change `fork_point`'s default to the last marker before the latest `Done`, and record that in the spec.
- [ ] **Step 5 (Review Focus 1, 2):** `create_session` child of a never-prompted session. Expected: the error from Task 3 Step 2. `restart_host`, then ask the side chat from Step 2 "what did I ask you before?". Expected: it names its own earlier question (it resumed its own conversation).
- [ ] **Step 6 (Review Focus 4):** Move the Step 3 fork to the sidebar. Expected: `query_sessions` lists it top-level and its transcript starts with P's KIWI turn. Delete P while the Step 2 side chat runs a turn. Expected: P and the side chat are gone (`query_sessions` with `parent` returns nothing) and the moved fork remains.
- [ ] **Step 7 (Review Focus 5):** On a session created before the install (no markers), create a side chat. Expected: it answers about that session's conversation.

### Task 6: Mockup gate for the UI

- [ ] **Step 1:** Use the `/mockup` skill to show the right-panel rail with child icons (fork and side chat), an open side chat tab with heading (kind, "from message …", "Move to sidebar" on forks), the panel's children list, the "New side chat / New fork" entries, and "Side chat from here / Fork from here" in a reply's footer.
- [ ] **Step 2:** The owner agrees, or changes it. Update this plan's Task 7 with any change before coding.

### Task 7: App: children in the right panel

**Files:**
- Modify: `crates/cove/src/app.rs:34,483-506` (split sessions into top-level and children), `:196` (Pane), `:1108-1117` (open/show_in for a child pane)
- Modify: `crates/cove/src/sidebar.rs:327-348` (list top-level only)
- Modify: `crates/cove/src/side_tabs.rs:16` (SideTab), `:51` (SideTabs keeps open children per session, like `agents`), `:143-205` (rail icons), `:256-300` (heading)
- Create: `crates/cove/src/child_pane.rs`: a child session's tab: heading plus `conversation(app, child_pane)`
- Modify: `crates/cove/src/view.rs:38` (Item::Assistant), `crates/cove/src/chat.rs:37,433-467` (ChatActions, answer footer), `crates/cove/src/conversation.rs:336`

**Interfaces:**
- Consumes: Task 2 types; Task 4 is not used by the app (the app speaks `Request` directly).
- Produces: `SideTab::Child(SessionId)`; `Item::Assistant { markdown, fork_at: Option<u64> }` (the seq of the `ClaudeMessage` marker that follows the reply, set when the marker arrives); `ChatActions.fork: Option<Rc<dyn Fn(u64, ChildKind)>>`.

- [ ] **Step 1:** `ProjectView.sessions` keeps only sessions without `parent`; children are kept per parent for the panel.
- [ ] **Step 2:** Each open child gets its own `Pane` (created when its tab opens, dropped when closed) shown by `child_pane`, which reuses `conversation`. The rail shows one icon per open child (distinct fork and side chat icons, running dot as agents at `side_tabs.rs:182-197`).
- [ ] **Step 3:** Panel entries "New side chat" (⌘;) and "New fork" send `Request::CreateSession { parent: Some(NewChild { session, at: None, kind }) }` and open the new child's tab. The reply footer shows "Side chat from here" and "Fork from here" when `fork_at` is `Some` (Review Focus 5: absent on old messages).
- [ ] **Step 4:** The children list in the panel lists all of the session's children, including closed tabs, and reopens one on click. The child heading names the kind, links to the parent message, and on forks offers "Move to sidebar" (`Request::MoveToSidebar`).
- [ ] **Step 5:** `scripts/cargo check -p cove`. Expected: clean.

### Task 8: Verify in the app and close out

- [ ] **Step 1:** `scripts/install-app.sh dev`; drive it through the devtools socket (AGENTS.md:65). Open a side chat with ⌘; and with "Side chat from here", ask a question, and take a screenshot. Open a fork, run a tool, and take a screenshot. Check that neither child appears in the left sidebar. Move the fork to the sidebar and check that it appears there. Do the same flows on the iPhone layout (narrow window).
- [ ] **Step 2:** `scripts/cargo clippy --workspace --all-targets` and `scripts/cargo nextest run --workspace`. Expected: zero warnings, all pass.
- [ ] **Step 3:** Fill T-019's scenarios with Proof lines (screenshots, Task 5 transcripts) and mark it Done.
- [ ] **Step 4:** Ask the owner to publish claude-code-agent 0.17.2 (Task 1 Step 4), drop the path patch, re-run `scripts/cargo check --workspace`, then commit with `T-019` when the owner asks.
