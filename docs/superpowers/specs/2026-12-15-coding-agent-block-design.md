# cove conversation screen on chatcn's `coding_agent` block — design

Date: 2026-12-15 · Status: draft for approval

## Intent

cove's conversation screen becomes chatcn's `blocks::coding_agent`: header with run status, thread, workspace pane
(changed files + diff, terminal, todos), composer with permission mode and a visible queue. The user wants the whole
block and wants it complete: nothing cove shows today may be lost, and what the block lacks gets implemented
(user: "phải implement thêm cho nó đầy đủ hết"). Background: the research in `docs/chat-ui-research.md` §2/§5 found
this block is the design 11 coding-agent clients converge on.

## Goals
- cove's open-session view is one `coding_agent(...)` mount.
- Every feature of today's screen survives (list in "Parity" below).
- The block's workspace pane, run status, todo list and context meter show real data for Claude Code sessions.
- The prompt queue lives on cove-host (survives client close, same on every device) and the block shows and edits it.
- Header shows branch and model; context meter shows real token use.

## Non-goals
- New agent features beyond the block (rewind/checkpoint, fork, branch navigator, `/` and `@` pickers, model and
  effort pickers). They are later work on top of this.
- Steering a running turn (inject at the next step). Claude Code's SDK path in cove-host runs one prompt per turn;
  queued prompts wait for the turn to end. The block's per-item steer toggle is hidden or disabled (see open items).
- Sidebar, settings, start page (no session open): unchanged.

## Anti-goals (a failure even if it compiles)
- cove forks a copy of the block. One source: shadcn-rs.
- cove-specific names or Claude-specific behaviour inside chatcn. chatcn gains general slots and options; Claude
  knowledge stays in cove.
- A queue that exists twice (client and host) and can disagree.

## Constraints
- chatcn lives in `github.com/nguyenvanduocit/shadcn-rs` (local clone `~/projects/shadcn-rs-fix`, branch `master`,
  at `0397f51`, the rev cove pins in `crates/cove/Cargo.toml:22-24`). Its `AGENTS.md` principles apply there: final
  shape, no backward compatibility, library code cannot panic, crate graph `chatcn → shadcn → primitives → gui`.
- cove: Rust, `view.rs` is a pure core (`Transcript::apply`), UI in `items.rs`/`conversation.rs`; repo lints ban
  `unwrap`/`expect`/`panic`.
- 6 other Claude sessions currently work in the cove repo (`conversation.rs` shifted 6 lines while this doc was written, so cove line numbers here are approximate); `conversation.rs`, `items.rs`, `net.rs`, `app.rs`,
  `msg.rs`, `daemon.rs` had uncommitted edits at session start. Implementation must coordinate with their owners
  before editing those files.

## Approaches considered
- **A. Extend the block in shadcn-rs; cove adapts its data and mounts it** — chosen. One copy of the block; cove
  bumps its shadcn-rs rev; spans two repos (three crates in cove).
- B. Copy the block into cove and edit it — rejected: it is built on `pub(crate)` internals (`chat_surface`,
  `ChatSlots`, `blocks/chatbot.rs:414`), so shadcn-rs changes anyway, and cove would own a 700-line drifting copy.
- C. Rebuild the layout in cove from public chatcn components — rejected by the user (component-by-component path).

Queue location: **host queue shown in the block** — chosen over the block's built-in client queue (lost on close,
invisible to other devices).

## Design

### Part 1 — shadcn-rs: what `coding_agent` gains

Gaps found by reading `crates/chatcn/src/blocks/coding_agent.rs` at `0397f51`:

| Gap | Where | Change (general, not cove-specific) |
|---|---|---|
| Attachments forced off | `coding_agent.rs:500` `.attachments(false)` | Prop `attachments` (default off) passed to `chat_surface`; `BlockPrompt.attachments` already carries them (`chatbot.rs:57-66`). cove supplies images through it. |
| Workspace only recognises exact names `bash`, `edit_file`, `todo_write`… | `coding_agent.rs:271-320` | Match names the way `ToolRenderers` does (`loose_name`, `agents/renderers.rs:149`), reuse the renderer name lists (`TOOL_BASH_NAMES`, `TOOL_FILE_EDIT_NAMES`, …, plus `TodoWrite`/`todo_write`), and read Claude's input fields (`file_path`, `old_string`/`new_string`, `content`, `todos`). Callers can still pass `workspace` explicitly. |
| Queue owned by the block | `coding_agent.rs:373-420` | Controlled queue: when `queue` is bound by the caller, the block does not deliver on Ready and does not enqueue itself; `send` while busy calls a new `actions.enqueue` (or the caller's `on_queue_change`) and the caller's state is the truth. Uncontrolled behaviour stays for other users. Steer toggle off via prop. |
| No error | `CodingAgentProps` has no `error` | Prop `error` passed to `ChatbotProps.error`. |
| No slot above the thread / at its top | — | Slot `before_thread` (load-earlier button) and `banner` (above the composer, e.g. undelivered-prompt retry). |
| No side panel | — | Slot `side_panel` (+ open/close bind) beside the workspace, for cove's session details and the background-agent pane (`crates/cove/src/agent_pane.rs`, in progress in another session). Header actions already exist (`header_actions`). |
| Subagent card cannot open anything | `planning::subagent` | General `on_open(tool_call_id)` callback on the subagent renderer, so cove opens the agent pane from the card. *(my call)* |
| Permission mode disabled while busy | `coding_agent.rs:426,439` | Option to keep the picker and Shift+Tab enabled while a turn runs; cove sets it, since today's select is never disabled. *(my call: "nothing lost")* |
| Approvals beyond tool permission (question, plan, MCP elicitation) | thread renders only message parts | No new slot: cove maps them to tool parts (`AskUserQuestion`, `ExitPlanMode`, an `mcp-elicitation` name) and registers renderers via the existing `tool_renderers` prop, built from `runs::questionnaire`, `planning::plan` and a small elicitation card. If a renderer cannot reach approve/deny (needs answers, not allow/deny), add `actions.answer: Callback<(tool_call_id, Json)>`. |
| Header shows only branch · model text | `coding_agent.rs:626-640` | Keep; cove fills branch and model. Context meter already in the dock (`context` prop). |

Each change lands in shadcn-rs with its own test per that repo's rules, is committed and **pushed straight to
`origin/master`** (user's decision), then cove bumps its pinned rev in `crates/cove/Cargo.toml:22-24`. During
development cove may point at the local clone with a temporary `[patch]`; the patch is removed before cove commits.

### Part 2 — cove client

- **Adapter (pure, new file beside `view.rs`)**: `fn messages(items: &[Item], header: &Header) -> Vec<ChatcnMessage>`.
  - `Item::User` → user message, text part + file parts for images.
  - `Item::Assistant` → text part; `Item::Thinking` → reasoning part; consecutive non-user items join one assistant
    message (one turn).
  - `Item::Tool` → tool part: name, input, output from `ToolResult`, state from result/is_error/pending.
    `children` (subagent events) → nested output the `Task`/`Agent` renderer shows (renderer: `planning::subagent`).
  - `Item::Pending(Permission)` → the matching tool part gets `ApprovalRequested` + approval id = `RequestId`.
  - `Item::Pending(Question|Plan|Elicitation)` → tool parts as in Part 1.
  - `Item::Cost` → feeds the context meter / turn footer, not a part. `Item::Error` → `error` prop for the latest
    turn, a `system_notice`-style data part for older ones. `Item::Truncated` → a data part.
  - Unit tests on the adapter only (pure core).
- **Screen**: `conversation.rs`'s open-session view mounts `coding_agent` with: messages (adapter), status (from
  `SessionStatus`), actions (`send` → `Request::Prompt`, `stop` → `Interrupt`, `approve`/`deny` →
  `AnswerPermission`, answers → `AnswerQuestion`/`AnswerPlan`/`AnswerElicitation`), permission mode bound to
  `SetPermissionMode` (cove's 4 modes as `PermissionModeOption`s), queue bound to the host queue, attachments to
  cove's image flow (`attach_images.rs`), `before_thread` = load earlier, `banner` = undelivered retry, `side_panel` =
  `session_details`, title from the session.
- **Removed from cove** once replaced: `items.rs` renderers, `diff.rs` diff building if chatcn's diff model covers it,
  composer code in `conversation.rs`, `message_actions.rs` (block actions cover copy/retry). Delete only after parity
  is verified on screen.

### Part 3 — cove-host and protocol

**Live state, not log events** *(my call)*. Queue, model, branch, context and changes are the session's current
state. They are not `EventKind`s: every `EventKind` is written to the session log and replayed
(`cove-host/src/session.rs:1192-1199`), the client loads only the last 20 turns (`cove/src/net.rs:19`), and the host
queue is in memory (`session.rs:381`), so a logged queue would replay prompts that no longer exist after a host
restart. Instead, one `SessionLive { queue, model, branch, context, changes }` snapshot is sent with the attach
reply and pushed (not logged) whenever a field changes, the way status is today.

- **Queue**: the host's `VecDeque<Queued>` becomes `SessionLive.queue: Vec<QueuedPrompt { id, text, images }>`;
  new requests `EditQueued { session, id, text }`, `RemoveQueued { session, id }`, `ReorderQueue { session, ids }`.
  `Interrupt` still clears it (`session.rs:485`). It stays in memory, as today.
- **Model**: from the SDK `system/init` frame's `model` (`claude-code-agent` `protocol.rs:849`) and `SetModel`.
- **Context**: how full the window is now *(my call)*: the last assistant message's usage (input + cache tokens) over
  the SDK's `context_window_size()` (`protocol.rs:1673`). The turn result's usage sums every call in the turn and
  would overcount. Per-turn cost stays in the thread as a line at the end of each turn (today's `Item::Cost`).
- **Branch**: `git rev-parse --abbrev-ref HEAD` in the project folder on attach and after each turn; `None` outside
  a git repo.
- **Changes** (user's decision: real git diff): after each turn and on attach, the host runs `git diff HEAD` (plus
  untracked files as added) in the project folder and sends files + patches; the client passes them as the block's
  `workspace.files` via `parse_patch`. Outside a git repo the pane falls back to the block's own derivation from tool
  calls. Size cap per patch, like `MAX_TOOL_TEXT`, with a "truncated" mark.
- **Matching approvals to tool calls**: `PermissionRequested` gains `tool_use_id` (`CanUseToolRequest.tool_use_id`,
  `claude-code-agent` `protocol.rs:1332`), so the adapter sets `ApprovalRequested` on the right tool part.
- `view.rs` keeps the transcript; the client holds `SessionLive` beside it and feeds the block from both.

### Parity — what today's screen does, and where it goes

| Today | File | In the block |
|---|---|---|
| Header with session title on the window's title row | `conversation.rs:248` | block header (`title`); title-row integration is a builder decision (see below) |
| Session details panel (status, host, account picker, tasks, rate limit, last error) | `session_details.rs` | `side_panel` slot |
| Load earlier messages (button + scroll to top) | `conversation.rs:158-199` | `before_thread` slot |
| Empty state | `conversation.rs:203-212` | block `empty_title` / `empty_description` |
| Composer: images (picker + ⌘V paste with host limits) | `conversation.rs:275-339`, `attach_images.rs` | `attachments` prop |
| Permission mode select | `conversation.rs:385-405` | block `permission_mode` (+ Shift+Tab) |
| Stop | `conversation.rs:~424` | block Send/Stop |
| Undelivered prompt + retry | `conversation.rs:446` | `banner` slot |
| User / assistant / thinking / tool / diff / subagent children | `items.rs` | message parts + tool renderers |
| Permission / question / plan / elicitation cards | `items.rs:272,351` | approval state + registered renderers |
| Cost per turn | `view.rs:29` | line at the end of each turn (data part) |
| Background-agent pane (in progress, another session) | `agent_pane.rs`, `conversation.rs:236` | `side_panel` slot, opened from the subagent card |
| Error card with action hint (`present::error_action`) | `items.rs:95-102` | `error` prop / notice part |
| Truncated marker | `items.rs:103` | data part |
| Copy / edit / retry under messages | `message_actions.rs` | block message actions (`regenerate`); edit-to-composer kept if the block lacks it (see open items) |

## Left to the builder
- Order of shadcn-rs changes and their tests; exact prop names.
- How the block header sits with cove's unified title bar (`TitleBar::Unified`, shadcn-rs `0397f51`): keep the block
  header below the title row, or let `full_height`/a header slot merge them.
- Which renderer draws `children` of an `Agent`/`Task` call.
- Whether `diff.rs` survives (chatcn `code::diff` may replace it).

## Open items to settle during planning (not blocking approval)
- Steer: hide the block's steer toggle, or show it disabled with a reason.
- "Edit" under a sent prompt (puts text back in the composer): the block may not have it; add to chatcn's message
  actions or drop.
- Coordination with the other cove sessions before touching shared files, in particular the owner of
  `agent_pane.rs` (it renders with `items.rs::item_view`, which this work removes).
