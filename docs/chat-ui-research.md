# Chat UI of coding-agent clients — shared design

Research date: 2026-12-15. Sources: shallow clones in `docs/references/` (gitignored; re-clone from the URLs in the
table). Every `file:line` below is relative to `docs/references/<repo>/`. Per-repo findings came from 7 read-only
research agents; a sample of citations was re-read by hand (opencode permission dock, emdash 48px threshold, paseo
tool grouping, paperclip turn summary — all matched).

## 1. Which repos have a structured chat

| Repo | Stack | Structured chat | Character |
|---|---|---|---|
| paseo (getpaseo/paseo) | Expo / React Native + RN Web | yes | richest: outline rail, find, rewind, fork, queue, track bar |
| opencode (anomalyco/opencode) | **Rust + Rune (own GPU UI)**, desktop + WASM web | yes | closest stack to cove; composer-slot approvals, steer/queue, smoothed streaming |
| orca (stablyai/orca) | Electron + React | yes, as a cover over a PTY pane | dense; journal or transcript-file "bridge" mode |
| t3code (pingdotgg/t3code) | React + TanStack, LegendList | yes | revert/fork, line comments on diffs, minimap |
| emdash (generalaction/emdash) | Electron; SolidJS transcript + React composer | yes | DOM-free row-height layout, quiet tool log, permission band |
| kandev (kdlbs/kandev) | React + dockview | yes | IDE workbench; every tool/permission is a row |
| multica (multica-ai/multica) | React (web + Electron) | yes | minimal; one "process" fold per run; no approvals (runs bypassPermissions) |
| paperclip (paperclipai/paperclip) | React 19 + Lexical | yes (chat = task thread) | turn row becomes its summary; tool taxonomy table |
| goose (aaif-goose/goose) | Electron + React 19 | yes | generic tool rows; edit/fork user message; quote selection |
| agentes-chat | React 19 + Hono | yes (Slack-style) | no token streaming; replies appear whole |
| cmux (manaflow-ai/cmux) | Swift app + `agent-chat/` web sidecar | yes (sidecar) | one normalized `AgentEvent`; terminal-as-chat mirroring |
| Codeman | vanilla JS + xterm/tmux | thin opt-in overlay | text only; dialogs go to the terminal |
| agentapi (coder/agentapi) | Next.js single page | minimal | screen-scraped text; raw-key control tab |
| zedra, muxy | Rust + GPUI | **no** (terminal only) | status from hooks / OSC / screen-scrape rules |
| herdr, vibetunnel | — | not examined (no chat UI code found) | |

## 2. The shared design (consensus)

The count is how many of the 11 structured chats (paseo, opencode, orca, t3code, emdash, kandev, multica, paperclip,
goose, agentes, cmux) do it.

### Layout skeleton (11/11)
Session list on the left · one centred column: header → transcript → composer docked at the bottom · optional right
panel for diff/files/terminal/details. Most put **no cost / model / branch in the header**; those live in the
composer footer or a details panel (paseo, orca, multica, paperclip, agentes, emdash, t3code).

### Transcript
- **Stick-to-bottom that only the reader's own scroll breaks**, plus a "jump to latest" button (11/11). 48px is the
  common threshold (emdash `packages/chat-ui/src/**/stick-to-bottom.ts:7`, orca, paperclip).
- **Older history loads in pages** on scroll-up (paseo, orca, kandev, multica, paperclip, t3code).
- **Virtualized** list (paseo, opencode, orca, t3code, emdash, multica, cmux>24 turns); the rest trim or show all.

### Turn and tool grouping — the strongest pattern (9/11)
A turn's tool calls (and usually its thinking) **collapse into one summary row** named by what happened:
- paseo "edited N files, M commands, K reads" (`packages/app/src/tool-calls/detail-level/grouping.ts:73-80`)
- opencode "Edited 2 files · 3 reads"; cmux one-line activity counts; orca header sentence with fail counts
- paperclip "✓ Worked · 38s · 3 tools · +34 −3 · 12.3k tokens" (`ui/src/components/task-chat/TaskChatTurn.tsx:32`)
- multica "process" fold; emdash collapsed tool groups; t3code work groups; kandev "N tool calls"

The row is **live while running** (shimmer / spinner / latest step), **collapses when the turn ends**. Plan and
question calls are never folded (paseo `grouping.ts:79`).

### Tool rows (11/11)
Icon + verb + target (mono) + status (running / ok / failed) · expand for detail · **per-tool renderers** for shell
(command + output + exit code), edit/write (diff with +N/−M), read (line range), search (hit count). Only goose,
multica and agentapi fall back to a generic JSON row. Many keep wording in one table (paperclip `tool-taxonomy.ts`,
orca tool-icon map, kandev ordered matcher registry).

### Thinking (10/11)
Collapsed by default; "Thinking…" with live tail while streaming → "Thought for Ns" when done; adjacent thoughts merge.

### Streaming text
Paced/smoothed reveal and **holding back half-written markdown** (paseo `text-reveal.ts`, `streaming-stabilize.ts`;
opencode `line_reveal.rs`; orca paced markdown); highlight code only after its fence closes (emdash, cmux).

### Approvals and questions
Card with Deny / Allow once / **Allow always** (10/11 that have approvals). Placement splits — see §3.

### Composer
- Auto-growing editor; Enter sends, Shift+Enter newline (11/11).
- **Send becomes Stop** while running (11/11).
- `/` commands and `@` file mentions with fuzzy picker (10/11).
- Image paste / drop / attach (11/11).
- **Model + effort + permission-mode pickers in the composer footer** (9/11).
- **Context-window ring / meter + cost** beside Send or in the footer (paseo, orca, kandev, opencode, goose, paperclip).
- **Draft persisted** per session (10/11).
- **↑/↓ recalls earlier prompts** (paseo, orca, opencode, goose, kandev search).

### Follow-ups while the agent works (10/11)
A visible **queue** of pending prompts above the composer: edit, reorder, remove, **send now**. Most distinguish
**steer** (inject into the running turn) from **queue** (wait for the turn) — opencode Enter=steer / ⌘⏎=queue,
agentes Enter=steer / ⌘⏎=interrupt, orca and paseo "send now" = steer or interrupt.

### Working indicator (11/11)
"Working · 1m 05s" with live elapsed time; becomes "Worked for Ns" / "Interrupted" / "Failed" at turn end.

### Message actions
Copy everywhere. User message: **rewind/revert to here** (paseo, t3code, opencode, orca), edit (goose).
Assistant/turn: **fork into a new session** (paseo, t3code, opencode, orca, kandev, goose, cmux). Retry is less common
than fork.

### Subagents
Shown as a row that opens the subagent's own read-only transcript (sheet, tab or nested); often a pill/track above the
composer listing running subagents (paseo, opencode, t3code).

### Todos / plan
Todo list as a **pill above the composer** that opens the full list (paseo, orca, opencode, kandev); plan shown as a
card with an Implement / approve action.

## 3. Where they diverge

| Decision | Option A | Option B | Option C |
|---|---|---|---|
| Approval placement | **replaces the composer** (opencode `packages/desktop/crates/session-view/src/dock/permission.rs:1-8`, orca, paperclip, emdash band, t3code) | inline card in transcript (kandev on the tool row, goose, agentes; paseo pins it under the newest message) | answer in the terminal (cmux, Codeman, muxy, zedra) |
| Tool detail | dense, every call a row (kandev, opencode, paseo) | folded, never auto-opens (emdash, multica, t3code) | |
| Transcript source | typed event stream from an SDK (paseo, opencode, t3code, emdash) | tail the CLI's JSONL transcript (cmux terminal mode, orca bridge, Codeman) | screen-scrape (agentapi, muxy) |
| Streaming | token stream + paced reveal | whole message on completion (agentes, Codeman) | |
| Row heights | measured from DOM | computed without DOM, cached per finished turn (emdash) | |

## 4. cove against the consensus

cove today (read 2026-12-15): `crates/cove/src/view.rs:22` (`Item`), `items.rs:66`, `conversation.rs:153-215,334`,
`message_actions.rs:1-30`, `session_details.rs:1-2`.

| Pattern | cove | Evidence |
|---|---|---|
| Layout: list left, centred column, details right | have | `conversation.rs:1-2`, `session_details.rs:1-2` |
| Stick-to-bottom + load older | have (8px threshold, button + scroll-to-top) | `conversation.rs:158-199` |
| Jump-to-latest button | missing | no match in `src/` |
| User bubble right, assistant markdown, thinking fold | have | `items.rs:66-95` |
| Tool row with icon, diff for edits, nested subagent children | have | `items.rs:45,163,201-231` |
| Per-tool renderers for shell / read / search | missing: non-edit tools show raw JSON + result text | `items.rs:211-224` |
| **Turn tool-grouping summary row** | missing: each tool is its own row | `items.rs:66` dispatch has no grouping |
| Approval / question / plan / MCP cards | have, inline in transcript | `items.rs:272,351` |
| Working indicator with elapsed time | missing in UI | `Working` only in `net.rs` |
| Queue visible / editable, steer vs queue | missing: host queues silently | `conversation.rs:349` comment |
| Model / effort pickers in composer | missing (permission mode only) | `conversation.rs:385-405` |
| Context / cost meter | partial: `Cost { usd }` row per turn | `view.rs:29` |
| `/` and `@` pickers | missing | no match in `conversation.rs` |
| Draft persisted, ↑ prompt recall | missing | no `draft` match in `src/` |
| Copy / edit / retry actions | have | `message_actions.rs:1-2` |
| Fork / rewind | missing | no match in `src/` |
| Undelivered prompt with retry | have (only opencode and paperclip match this) | `conversation.rs:446` |

Ranked by how many references do it × how cheap it is given cove's `Item` model (MEDIUM — a judgement, not measured):
1. Turn tool-grouping summary row (9/11) — pure transform over `Vec<Item>`, fits `view.rs`'s pure core.
2. Working indicator with elapsed time (11/11).
3. Jump-to-latest button (11/11).
4. Visible queue + steer/queue (10/11) — needs protocol support from `cove-host`.
5. Per-tool renderers for Bash / Read / Grep (8/11).
6. Model / effort pickers and context meter in the composer footer (9/11).

Closest references for a Rust implementation: **opencode** (`packages/desktop/crates/session-view/src/`, Rune) and the
terminal-only **zedra/muxy** (GPUI) for status detection.

## 5. The same design in chatcn (chatcn.dev and the `chatcn` crate cove already depends on)

cove depends on `chatcn` from shadcn-rs (`crates/cove/Cargo.toml:24`, rev `0397f51`), the Rust port of chatcn.dev. Paths
below are under `~/.cargo/git/checkouts/shadcn-rs-*/0397f51/crates/chatcn/src/`; each description comes from the file's
`//!` header (HIGH for what the header says; behaviour not run).

cove uses 4 of its pieces today: `composer::prompt_input`, `content::markdown`, `conversation::message_actions`,
`theme::install` (`rg 'chatcn::' crates`).

### chatcn ships the consensus design as one block
`blocks/coding_agent.rs` ("Coding thread, workspace, permission modes and turn queue"; docs:
https://chatcn.dev/docs/components/coding-agent):
- Header: title, branch, model, run status, context meter.
- Thread: messages, collapsible reasoning, grouped file reads, tool calls, inline approvals.
- Workspace pane: changed files + diff viewer, terminal tab, pinned todo list; side by side from 768px with a
  draggable divider, tabs below.
- Composer: prompt input, permission-mode selector (Shift+Tab cycles), visible queue, Send/Stop.
- Input: `CodingAgentProps { messages: Vec<ChatcnMessage>, status: StreamStatus, workspace, queue, context, … }`
  (`blocks/coding_agent.rs:48`). `ChatcnMessage` is the AI SDK `UIMessage` shape: parts `Text`, `Reasoning`,
  `Tool(ToolPart)` with `ToolDisplayState` (`InputStreaming … ApprovalRequested … OutputError`), sources, files
  (`contract.rs:23,81-120,226`).

### Pattern → chatcn component → cove today

| Consensus pattern (§2) | chatcn component | cove today |
|---|---|---|
| Transcript stick-to-bottom, keeps place on load-older | `conversation/conversation.rs` | own `ScrollHandle` logic, `conversation.rs:153-175` |
| Jump-to-latest with missed count | `conversation/scroll_to_bottom.rs` | missing |
| Turn tool-grouping summary ("Read 6 files", live line → summary) | `agents/trace_group.rs`, `agents/trace.rs`, `conversation/message_parts.rs` | missing |
| Tool card through its whole life (streaming input → approval → running + elapsed → output) | `agents/tool_call.rs` | own `tool_card`, `items.rs:163` |
| Per-tool renderers + registry | `agents/renderers.rs` (`ToolRenderers::all`), `tool_bash`, `tool_file_read`, `tool_file_edit`, `tool_file_write`, `tool_search_code`, `tool_web_fetch`, `tool_web_search`, `tool_mcp`, `tool_fallback` (fields, then "Show JSON") | icon map + diff + raw JSON, `items.rs:45,201-231` |
| Thinking: "Thinking" + live timer → "Thought for 12 s" | `agents/reasoning.rs` | own fold, `items.rs:83-88` |
| Wait before first token | `conversation/thinking_indicator.rs`, `conversation/streaming_caret.rs` | missing |
| Working timer / run status | `agents/step_timer.rs`, `agents/run_status.rs`, `agents/session_state_badge.rs` | missing in UI |
| Subagent one-line HUD → own trace | `planning/subagent.rs` | children nested under tool, `items.rs:226-229` |
| Approvals (allow once / always / deny with note) | inside `agents/tool_call.rs`; `runs/approval_inbox.rs` for many | own `pending_card`, `items.rs:272` |
| Questions | `runs/questionnaire.rs` (stepper, Other, Skip, summary) | own `question_card`, `items.rs:351` |
| Plan approve / edit / reject | `planning/plan.rs` | plan card inside `pending_card` |
| Todo list with "3 of 7" | `planning/todo_list.rs` | `TodoWrite` gets an icon only |
| Diffs | `code/diff.rs` (model), `code/diff_viewer.rs`, `code/changed_files.rs`, `code/inline_hunk_review.rs` | own `diff.rs` + `diff_view`, `items.rs:233` |
| Visible queue, steer vs queue | `planning/queued_messages.rs`, `composer/steer_input.rs` | missing (host queues silently) |
| Permission mode (Shift+Tab cycles) | `runs/permission_mode.rs` | shadcn `select`, `conversation.rs:385-405` |
| Model / effort pickers | `composer/model_picker.rs`, `composer/reasoning_effort.rs` | missing |
| Context meter / cost | `planning/context_meter.rs`, `code/session_cost_footer.rs`, `composer/token_estimate.rs` | `Item::Cost` row |
| `/` and `@` pickers | `composer/slash_menu.rs`, `composer/mention_menu.rs`, `composer/context_chips.rs` | missing |
| Errors with fix (retry, countdown, switch model) | `conversation/message_error.rs` | own error card, `items.rs:95-102` |
| Compaction / model-switch dividers | `conversation/compaction_marker.rs`, `conversation/system_notice.rs` | missing |
| Rewind / edit / versions | `conversation/checkpoint.rs`, `conversation/message_edit.rs`, `conversation/branch_navigator.rs` | edit puts text back in composer |
| Empty state with suggestions | `conversation/empty_state.rs` | own, `conversation.rs:203-212` |
| Header, sidebar, thread list, search | `shell/chat_header.rs`, `shell/chat_sidebar.rs`, `shell/thread_list.rs`, `shell/chat_search.rs`, `shell/chat_layout.rs` | own `sidebar.rs`, `conversation.rs:248` |

### What this means for cove
- Every consensus pattern from §2 has a chatcn component; most of cove's own renderers in `items.rs` re-implement one.
- The gap is the data shape: chatcn reads `ChatcnMessage` parts; cove reads `view::Item`. The meeting point is one pure
  function `Vec<Item> → Vec<ChatcnMessage>` beside `view.rs` (Functional Core). Items with no `ChatcnPart` equivalent
  (`Pending::Question/Plan/Elicitation`, `Cost`, `Error`, `Truncated`, subagent `children`) map to the standalone
  components above or to `data` parts with registered renderers (MEDIUM: `message_parts.rs` says data parts "draw what
  the caller registers"; not tried).
