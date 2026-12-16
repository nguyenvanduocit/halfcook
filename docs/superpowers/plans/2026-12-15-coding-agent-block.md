# cove on chatcn's `coding_agent` block — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** cove's open-session screen becomes one `chatcn::blocks::coding_agent` mount, with every feature of today's screen kept and the block's workspace, queue, header and context meter fed with real data.

**Architecture:** Three layers in order. (1) shadcn-rs: general props/slots added to `coding_agent`, each pushed to `origin/master`. (2) cove-host + cove-proto: a live, unlogged `SessionLive` snapshot (queue, model, branch, context, changes) sent on attach and pushed on change. (3) cove client: a pure `Item → ChatcnMessage` adapter plus cove-owned tool renderers, then the screen swap.

**Tech Stack:** Rust; chatcn/shadcn/gui from `github.com/nguyenvanduocit/shadcn-rs` (local clone `~/projects/shadcn-rs-fix`, branch `master`); cove workspace crates `cove`, `cove-host`, `cove-proto`; `claude-code-agent` rev `248abbf`.

**Spec:** `docs/superpowers/specs/2026-12-15-coding-agent-block-design.md`

## Global Constraints

- One copy of the block: no fork of `coding_agent.rs` in cove; chatcn changes are general (no cove or Claude names in chatcn except tool-name lists that already hold other agents' names).
- shadcn-rs: follow its `AGENTS.md` (final shape, no backward compatibility, library code cannot panic); run `tools/check.sh <touched paths>` before each commit; commit and **push straight to `origin/master`**.
- cove: no `unwrap`/`expect`/`panic`; pure logic in pure functions with unit tests (`view.rs` pattern); `cargo clippy --workspace --all-targets` and `cargo test -p <crate>` green in touched crates before each commit.
- Queue, model, branch, context, changes are **live state, never `EventKind`s** (not written to the session log).
- During development cove may use `[patch."https://github.com/nguyenvanduocit/shadcn-rs"]` to the local clone; no cove commit contains that patch — cove commits pin the pushed rev.
- Other Claude sessions share the cove working copy: before editing a cove file with uncommitted changes you did not make, `SendMessage` its owner and wait (CLAUDE.md multi-session rule). Never stash, revert or commit their changes.
- Nothing on today's screen is lost (spec "Parity" table). Old cove renderers are deleted only after Task 15's on-screen check.

## Review Focus

1. **Approval for a tool call that is not loaded** (older than the last 20 turns, or `tool_use_id` is `None`): the card must still show and be answerable — adapter emits a standalone tool part for it. Test in Task 11.
2. **Project folder is not a git repo, git is missing, or the diff is huge/binary**: header shows no branch, Changes falls back to tool-derived files, the host never blocks a turn on git (timeout). Tests in Task 10.
3. **Host restarts with prompts queued**: the client shows an empty queue after reattach, never prompts that no longer exist. Test in Task 8.
4. **Two devices edit the queue at once** (edit/remove an id already sent): host answers `NotFound`, both clients show the host's queue. Test in Task 8.
5. **Prompt with images sent while a turn runs**: it queues with its images and the host's image limits still apply; images survive into the turn. Test in Task 8.

---

## Part 1 — shadcn-rs (`~/projects/shadcn-rs-fix`)

Tests go in `crates/chatcn/tests/it/blocks.rs`, using that file's helpers (`mount_sized`, `click`, `type_text`, `press`, `shows`, `has`), like `coding_agent_enter_queues_a_request_while_the_active_run_continues` (`blocks.rs:104`).

### Task 1: Attachments and error on `coding_agent`

**Files:** Modify `crates/chatcn/src/blocks/coding_agent.rs` (props ~48-90, `chat_surface` call ~497-512). Test `crates/chatcn/tests/it/blocks.rs`.

**Interfaces — Produces:** `CodingAgentProps::attachments(bool)` (default `false`), `CodingAgentProps::error(impl IntoValue<Option<String>>)`; both passed through to `ChatbotProps`.

- [ ] Write `coding_agent_sends_attachments_when_enabled`: mount with `.attachments(true)` and `on_send` capturing the `BlockPrompt`; attach a file through the composer's attach path the `chatbot` tests use; assert the captured prompt's `attachments.len() == 1`.
- [ ] Write `coding_agent_shows_the_error`: mount with `.error(Some("Host is not connected".into()))`; assert `shows(&s, "Host is not connected")`.
- [ ] Run `cargo test -p chatcn --test it coding_agent_` → both FAIL (no such setters).
- [ ] Add the two props; replace `.attachments(false)` with the prop; pass `error` into `ChatbotProps`.
- [ ] Run the tests → PASS. Run `tools/check.sh crates/chatcn` → clean.
- [ ] Commit `feat(chatcn): coding_agent takes attachments and an error`, `git push origin master`, confirm with `git log origin/master -1`.

### Task 2: Workspace recognises any agent's tool names and fields

**Files:** Modify `crates/chatcn/src/blocks/coding_agent.rs` `workspace()` (~271-327).

**Interfaces — Consumes:** `TOOL_BASH_NAMES`, `TOOL_FILE_EDIT_NAMES`, `TOOL_FILE_WRITE_NAMES` (`agents/tool_*.rs`), `loose_name` (`agents/renderers.rs:149`, make it `pub(crate)`).

- [ ] Write `coding_agent_workspace_reads_claude_code_tools`: messages with tool parts `Edit {file_path:"src/a.rs", old_string:"x", new_string:"y"}` (OutputAvailable), `Bash {command:"cargo test"}` with output `"ok"`, `TodoWrite {todos:[{content:"Write tests", status:"in_progress", activeForm:"Writing tests"}]}`; assert `shows(&s, "src/a.rs")`, `shows(&s, "Write tests")`; switch to Terminal tab, assert `shows(&s, "cargo test")`.
- [ ] Run → FAIL.
- [ ] Match names with `loose_name` against the renderer name lists plus `todowrite`/`updateplan`; read `file_path`, `old_string`/`new_string`, `content`; `TodoItem::from_todo_write` must accept Claude's `{content,status,activeForm}` (extend it if it does not).
- [ ] Run → PASS; `tools/check.sh crates/chatcn`.
- [ ] Commit `fix(chatcn): coding_agent workspace reads every agent's tool names`, push, confirm.

### Task 3: Caller-owned queue

**Files:** Modify `crates/chatcn/src/blocks/coding_agent.rs` (~373-420), `crates/chatcn/src/blocks/chatbot.rs` (`BlockChatActions` ~91), `crates/chatcn/src/planning/queued_messages.rs` (steer toggle).

**Interfaces — Produces:**
- `BlockChatActions.enqueue: Option<Callback<BlockPrompt, bool>>` (+ setter). When set, a send while busy calls it and the block neither stores the prompt nor delivers queued items on Ready; the caller's `queue` bind is the only truth, and the block forwards edits/removes/reorders through `on_queue_change`.
- `CodingAgentProps::steer(bool)` (default `true`); `false` hides the per-item Steer/After-run toggle in `queued_messages` (add `QueuedMessagesProps::modes(bool)` there if missing).

- [ ] Write `coding_agent_hands_busy_sends_to_enqueue`: busy status, `enqueue` capturing; type + Enter; assert captured text, and the block's own queue shows nothing until the caller's bind holds it.
- [ ] Write `coding_agent_does_not_deliver_a_caller_queue`: caller queue with one item, status goes Streaming → Ready; assert `send` was not called.
- [ ] Write `coding_agent_hides_steer_when_disabled`: `.steer(false)` with one queued item; assert no `Steer` label.
- [ ] Run → FAIL. Implement. Run → PASS; `tools/check.sh`.
- [ ] Commit `feat(chatcn): coding_agent queue can be owned by the caller`, push, confirm.

### Task 4: Slots — `before_thread`, `banner`, `side_panel`

**Files:** Modify `crates/chatcn/src/blocks/coding_agent.rs`, `crates/chatcn/src/blocks/chatbot.rs` (`ChatSlots` ~414: add `before_thread`; `banner` renders inside the existing `before_composer` column above the todo/queue/context dock).

**Interfaces — Produces:** `CodingAgentProps::{before_thread, banner, side_panel}: Option<BlockSlot>`; `CodingAgentProps::side_panel_open: Bind<bool>` (+ `default_side_panel_open`, `on_side_panel_open_change`). `side_panel` is a third `resizable_panel` after the workspace, shown while open; narrow layout gets a third tab button.

- [ ] Write `coding_agent_renders_its_slots`: each slot a named div; assert `has` for each; side panel hidden when `side_panel_open` false, shown when true.
- [ ] Run → FAIL. Implement. Run → PASS; `tools/check.sh`.
- [ ] Commit `feat(chatcn): coding_agent slots for thread top, banner and side panel`, push, confirm.

### Task 5: Permission mode while busy

**Files:** Modify `crates/chatcn/src/blocks/coding_agent.rs` (~426, ~439).

**Interfaces — Produces:** `CodingAgentProps::mode_while_busy(bool)` (default `false`): when `true`, the picker is not disabled and Shift+Tab cycles while busy.

- [ ] Write `coding_agent_changes_mode_while_busy_when_allowed`: Streaming status, `.mode_while_busy(true)`, focus composer, Shift+Tab; assert `on_permission_mode_change` fired with the next mode.
- [ ] Run → FAIL. Implement. Run → PASS; `tools/check.sh`.
- [ ] Commit `feat(chatcn): coding_agent lets the mode change during a run`, push, confirm.

### Task 6: Subagent card opens its run

**Files:** Modify `crates/chatcn/src/planning/subagent.rs`; test `crates/chatcn/tests/it/planning.rs`.

**Interfaces — Produces:** `SubagentProps::on_open(impl Into<Callback<()>>)`: when set, the card shows an "Open" button (named `subagent-open`) that calls it.

- [ ] Write `subagent_open_calls_back`: assert the callback fires on `click(&mut s, "subagent-open")`; without `on_open` the button is absent.
- [ ] Run → FAIL. Implement. Run → PASS; `tools/check.sh`.
- [ ] Commit `feat(chatcn): subagent card can open its run`, push, confirm.

## Part 2 — protocol and cove-host

### Task 6b: Edit a sent prompt

The block has no Edit on user messages (`blocks/chatbot.rs`, `chat_layouts/core.rs`: no edit action); cove has one
today (`message_actions.rs`: puts the prompt back in the composer).

**Files:** Modify `crates/chatcn/src/blocks/chatbot.rs` (`BlockChatActions`), the user-message action row in
`chat_layouts/core.rs`; reuse `conversation::message_edit` only if it fits the "put back in composer" flow.

**Interfaces — Produces:** `BlockChatActions.edit: Option<Callback<(String, String)>>` (message id, its text); when
set, user messages show an Edit action that calls it. `CodingAgentProps::draft(Signal<String>)`: the composer's
draft, so the caller can put the edited text back (the block already keeps one, `coding_agent.rs` `let draft`).

- [ ] Write `chatbot_user_message_edit_calls_back`: assert callback gets the id and text; without `edit` no button.
- [ ] Write `coding_agent_draft_is_the_callers`: set the caller's draft signal; assert the composer shows the text.
- [ ] Run → FAIL. Implement. Run → PASS; `tools/check.sh`.
- [ ] Commit `feat(chatcn): edit action on user messages`, push, confirm.

### Task 7: Protocol — `SessionLive`, queue requests, `tool_use_id`

**Files:** Modify `crates/cove-proto/src/msg.rs`. Test in the crate's existing serde round-trip tests (or `crates/cove-proto/src/msg.rs` `#[cfg(test)]`).

**Interfaces — Produces:**
```rust
pub struct QueuedPrompt { pub id: String, pub text: String, pub images: Vec<ImageId> }
pub struct ContextUse { pub used: u64, pub window: Option<u64> }
pub struct FileChange { pub path: String, pub patch: String, pub truncated: bool }
pub struct SessionLive {
    pub queue: Vec<QueuedPrompt>, pub model: Option<String>, pub branch: Option<String>,
    pub context: Option<ContextUse>, pub changes: Option<Vec<FileChange>>, // None: not a git repo
}
```
- `Response::Attached { ticket, live: SessionLive }`; `ControlPush::Live { session: SessionId, project: ProjectId, live: SessionLive }`.
- `Request::EditQueued { session, id, text }`, `Request::RemoveQueued { session, id }`, `Request::ReorderQueue { session, ids: Vec<String> }`.
- `EventKind::PermissionRequested` gains `tool_use_id: Option<String>` (`#[serde(default)]`).
- All new structs derive `Debug, Clone, PartialEq, Serialize, Deserialize, Default` where meaningful; `#[serde(default)]` on optional fields.

- [ ] Write `session_live_round_trips` and `permission_requested_without_tool_use_id_parses` (old JSON without the field → `None`).
- [ ] Run `cargo test -p cove-proto` → FAIL. Add types. Run → PASS. Bump the protocol revision constant if the crate keeps one (`Hello.revision`).
- [ ] Commit `feat(proto): session live state, queue edits, tool_use_id on permission requests` (after coordinating: `msg.rs` had uncommitted edits by another session).

### Task 8: Host queue as live state

**Files:** Modify `crates/cove-host/src/session.rs` (`Queued` ~154, queue ~381, `accept_prompt` ~583-620, Interrupt ~485), `crates/cove-host/src/daemon.rs` (request dispatch ~481-540). Test `crates/cove-host/tests/session.rs`.

**Interfaces — Consumes:** Task 7 types. **Produces:** `Session::live(&self) -> SessionLive`; every queue mutation calls `self.push_live()` which sends `ControlPush::Live`; `Queued` gets `id: String` (ulid); handle methods `edit_queued(id, text) -> Result<(), ErrorCode>`, `remove_queued(id)`, `reorder_queue(ids)` (`NotFound` for an unknown id; reorder keeps ids it does not name at the end in their order).

- [ ] Write in `tests/session.rs` (use the existing simulator harness): `queued_prompt_shows_in_live_state`, `edit_remove_reorder_queue`, `edit_of_sent_prompt_is_not_found` (Review Focus 4), `interrupt_clears_live_queue`, `queued_images_reach_the_turn` (Review Focus 5), `fresh_session_actor_has_empty_queue` (Review Focus 3: a new actor over an existing log reports an empty queue).
- [ ] Run `cargo test -p cove-host --test session` → FAIL. Implement; `Attach` returns `Response::Attached { ticket, live }`. Run → PASS.
- [ ] Commit `feat(host): the prompt queue is live state clients can edit`.

### Task 9: Host model and context

**Files:** Modify `crates/cove-host/src/session.rs` (where SDK events are mapped; `mapping.rs` stays event-only), test `crates/cove-host/tests/session.rs`.

**Interfaces — Produces:** `SessionLive.model` from the SDK `system/init` frame's `model` (`claude-code-agent` `protocol.rs:849`) and from `SetModel`; `SessionLive.context = ContextUse { used: input + cache_read + cache_creation of the last assistant message, window: context_window_size() }` (`protocol.rs:1673`). Push on change only.

- [ ] Write `init_frame_sets_live_model` and `assistant_usage_sets_live_context` with simulator frames carrying model and usage.
- [ ] Run → FAIL. Implement (if the SDK does not surface per-message usage or `init` to the host as an `AgentEvent`, stop and report `BLOCKED: claude-code-agent does not expose <x>` — do not parse raw frames around it).
- [ ] Run → PASS. Commit `feat(host): live model and context use`.

### Task 10: Host branch and changes from git

**Files:** Create `crates/cove-host/src/gitstate.rs` (pure parse + one async `read(path) -> GitState`), modify `crates/cove-host/src/lib.rs`, `session.rs` (call on attach and after each turn end). Test: unit tests in `gitstate.rs`; one test in `tests/session.rs` with a temp git repo.

**Interfaces — Produces:**
```rust
pub struct GitState { pub branch: Option<String>, pub changes: Option<Vec<FileChange>> }
pub fn parse_branch(stdout: &str) -> Option<String>          // detached HEAD ("HEAD") → None
pub fn split_patch(diff: &str, max_bytes: usize) -> Vec<FileChange>
pub async fn read(dir: &Path) -> GitState                    // git rev-parse --abbrev-ref HEAD; git diff HEAD; git ls-files --others --exclude-standard
```
Values: per-file patch cap `MAX_PATCH_BYTES = 64 * 1024` (truncate at a line boundary, `truncated: true`); whole-diff cap 2 MiB; each git command timeout 5 s; untracked files appear as added files with their content as `+` lines (binary → path only, empty patch). Any failure → `GitState { branch: None, changes: None }`.

- [ ] Write unit tests `branch_from_rev_parse` (`"main\n"` → `Some("main")`, `"HEAD\n"` → `None`), `patch_splits_per_file`, `patch_truncates_at_cap`, and `not_a_repo_gives_none` / `untracked_file_is_added` against temp dirs (Review Focus 2).
- [ ] Run → FAIL. Implement with `tokio::process::Command` + `tokio::time::timeout`. Run → PASS.
- [ ] Commit `feat(host): live branch and git changes per session`.

## Part 3 — cove client

Before starting Part 3: `ListAgents`, find the sessions owning the uncommitted changes in `crates/cove/src/{app,conversation,items,net,main}.rs`, `agent_pane.rs`, `session_details.rs`, `message_actions.rs`; `SendMessage` them that this work replaces the conversation screen and removes `items.rs::item_view`, and agree who lands first. Record the agreement in the task notes.

### Task 11: Adapter `Item → ChatcnMessage` (pure)

**Files:** Create `crates/cove/src/chat_parts.rs` (register in `main.rs`). Unit tests in the same file.

**Interfaces — Consumes:** `view::{Item, PendingCard, ToolResult}`, chatcn `ChatcnMessage, ChatcnPart, ToolPart, ToolState, Approval, Role`. **Produces:**
```rust
pub(crate) fn messages(items: &[Item]) -> Vec<ChatcnMessage>
pub(crate) const QUESTION_TOOL: &str = "AskUserQuestion";
pub(crate) const PLAN_TOOL: &str = "ExitPlanMode";
pub(crate) const ELICITATION_TOOL: &str = "mcp_elicitation";
pub(crate) const COST_PART: &str = "cove-cost";        // Data part, data: {"usd": f64}
pub(crate) const ERROR_PART: &str = "cove-error";      // Data part, data: {"kind": ErrorKind, "message": String}
pub(crate) const TRUNCATED_PART: &str = "cove-truncated";
```
Rules: a `User` item starts a user message (text part + one `File` part per image, `url = "cove-image:<id>"`); following non-user items join one assistant message, ids `u<n>` / `a<n>` by position; `Tool` → `ToolPart` (state `OutputAvailable`/`OutputError` from `result`, else `InputAvailable`; `children` as `output.children` JSON for the subagent renderer); `Pending::Permission` with `tool_use_id` → sets `ApprovalRequested` + `Approval::new(request_id)` on that tool part, without one (or tool not loaded) → standalone tool part named after `tool_name` in `ApprovalRequested`; `Pending::Question/Plan/Elicitation` → tool part named `QUESTION_TOOL`/`PLAN_TOOL`/`ELICITATION_TOOL`, `tool_call_id = request_id`, input = the card's fields, state `ApprovalRequested`.

`Item::Pending { request_id, card: Permission }` needs `tool_use_id`: add `tool_use_id: Option<String>` to `PendingCard::Permission` in `view.rs` and fill it in `Transcript::apply` (Task 7 field).

- [ ] Tests: `user_then_reply_is_two_messages`, `tool_result_sets_output_state`, `permission_marks_its_tool_call`, `permission_for_unloaded_tool_stands_alone` (Review Focus 1), `question_becomes_a_tool_part`, `cost_error_truncated_become_data_parts`, `images_become_file_parts`.
- [ ] Run `cargo test -p cove chat_parts` → FAIL. Implement. Run → PASS.
- [ ] Commit `feat(client): transcript items as chatcn messages`.

### Task 12: Client live state

**Files:** Modify `crates/cove/src/net.rs` (`Note` ~62-91, push handling ~319, Attach reply), `crates/cove/src/app.rs` (`State` ~63: add `live: Signal<SessionLive>`, cleared on open), queue commands via existing `Cmd::Send { host, req }`.

**Interfaces — Produces:** `Note::Live { host, session, live }` from both `Response::Attached` and `ControlPush::Live`; `State.live` holds the open session's; `pub(crate) fn edit_queue(app: &App, next: Vec<QueuedMessage>)` in a new `crates/cove/src/queue.rs` that diffs the block's new list against `State.live.queue` and sends `RemoveQueued` / `EditQueued` / `ReorderQueue` (pure diff `fn queue_ops(old: &[QueuedPrompt], new: &[(String, String)]) -> Vec<QueueOp>` with unit tests `removed_item_is_remove`, `edited_text_is_edit`, `moved_items_is_reorder`).
- [ ] Write the `queue_ops` tests → FAIL → implement → PASS.
- [ ] Wire `Note::Live`; build; run cove against a dev host and confirm with a log line that a live push arrives on attach.
- [ ] Commit `feat(client): session live state from the host`.

### Task 13: cove's tool renderers

**Files:** Create `crates/cove/src/renderers.rs` (register in `main.rs`).

**Interfaces — Consumes:** Task 11 names; chatcn `ToolRenderers::all()`, `runs::questionnaire`, `planning::plan`, `planning::subagent` (+ Task 6 `on_open`), `conversation::system_notice`. **Produces:** `pub(crate) fn renderers(app: &App) -> ToolRenderers` = `ToolRenderers::all()` plus:
- `QUESTION_TOOL` → `questionnaire` from `present::questions`; submit → `Request::AnswerQuestion` with `present::answers`.
- `PLAN_TOOL` → `plan` with approve/reject → `Request::AnswerPlan`.
- `ELICITATION_TOOL` → small card (server, message, url) with accept/decline → `Request::AnswerElicitation`.
- `Task`/`Agent` → `subagent` over `output.children`, `on_open` → `State.agent_open.set(Some(tool_call_id))`.
- Data parts `COST_PART` (right-aligned `$0.0123`, 4 decimals as today), `ERROR_PART` (message + `present::error_action` hint), `TRUNCATED_PART` (today's italic line) — registered the way `message_parts.rs` says data parts are registered.
- [ ] Build; open a session that has each kind (simulator or a real host) and check each renders and answers. Screenshot each for the Task 15 record.
- [ ] Commit `feat(client): renderers for questions, plans, MCP requests and subagents`.

### Task 14: Mount the block

**Files:** Modify `crates/cove/src/conversation.rs` (open-session view ~148-245, composer ~334-445), `crates/cove/Cargo.toml` (bump shadcn-rs rev to the Task 6 push; drop any `[patch]`).

**Interfaces — Consumes:** everything above. Wiring:
`coding_agent(CodingAgentProps::default()`
`.messages(chat_parts::messages(items))` · `.status(SessionStatus → StreamStatus: Running→Streaming, else Ready; last Error item → Error)` · `.title(session title)` · `.branch/.model(State.live)` · `.context(ContextMeterProps { limit: window, used, .. })` when `live.context` has a window · `.workspace(CodingWorkspace { files: live.changes mapped through parse_patch, ..Default })` (None → block derives) · `.queue(Bind over State.live.queue → QueuedMessage).on_queue_change(queue::edit_queue)` · `.steer(false)` · `.mode_while_busy(true)` · `.permission_modes(present::MODES → PermissionModeOption)` · `.permission_mode(bind → set_open_mode)` · `.attachments(true)` with `BlockPrompt.attachments` → `attach_images` checks → `ImageInput` · `.actions(send → send_prompt, enqueue → send_prompt (host queues), stop → Interrupt, approve/deny → AnswerPermission, regenerate → message_actions retry rule, edit → put text in the composer draft)` · `.error(undelivered/last error text)` · `.before_thread(load earlier button)` · `.banner(undelivered_banner)` · `.side_panel(agent_pane or session_details, as today at ~236) .side_panel_open(bind)` · `.tool_renderers(renderers::renderers(&app))` · `.empty_title("No messages yet").empty_description("Ask Claude something below.")` · `.full_height(true)`.
- [ ] Build, run cove (`run` skill), open a live session, send a prompt, watch a turn; confirm header, thread, workspace, queue, context meter.
- [ ] Commit `feat(client): the conversation screen is chatcn's coding agent block`.

### Task 15: Parity check, then delete what the block replaced

**Files:** Delete `crates/cove/src/items.rs`, `crates/cove/src/message_actions.rs`, and `crates/cove/src/diff.rs` if `rg 'diff::' crates/cove/src` shows no caller left; remove the old composer code in `conversation.rs`.

- [ ] Walk the spec's Parity table row by row on the running app (each row: do it, screenshot). Every row must pass; a failing row is fixed before any deletion.
- [ ] Delete the files; `rg 'item_view|message_actions|items::' crates/cove/src` → no matches (agent_pane moved to the block's renderers per the Part 3 agreement).
- [ ] `cargo clippy --workspace --all-targets` and `cargo test --workspace` in cove → green.
- [ ] Commit `refactor(client): remove renderers the block replaced`.
