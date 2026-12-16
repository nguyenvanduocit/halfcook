# Background agents Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A session reads `Running` while its subagents run, and any background agent opens in the right pane with its live transcript and a Stop button.

**Architecture:** The host tracks the SDK's task list plus `task_started` (for `tool_use_id`), holds `Running` while a subagent/workflow task is live, and stops tasks on Interrupt or on a new `StopTask` request. The client swaps the Session details pane for an agent view that renders the matching tool card's `children`.

**Tech Stack:** Rust, `claude-code-agent` @248abbf (simulator for tests), cove `gui`/`shadcn`.

**Spec:** `docs/superpowers/specs/2026-12-15-background-agents-design.md`

## Global Constraints

- Background bash/monitor tasks never hold the status `Running`, but every non-ambient task still holds the Claude process alive (`tests/session.rs` `idle_stop_waits_for_background_tasks`).
- Subagent kinds are SDK `task_type` `local_agent` and `local_workflow`.
- No new `SessionStatus` variant.

## Review Focus

- A bash task alone after the turn: status goes `Idle`, process stays alive.
- A subagent finishes while the user already sent the next prompt: status stays `Running` for that turn.
- `task_started` arrives after (or without) the `background_tasks_changed` listing the task: the row shows but is not clickable until the id is known.
- Stop with no turn and live subagents: every subagent gets `stop_task`; status ends `Idle` once the list empties.
- The opened agent's card is not in the loaded page of history (older events): the pane says so instead of showing nothing.

---

### Task 1: Host holds Running while subagents run

**Files:** Modify `crates/cove-proto/src/msg.rs` (`TaskInfo`), `crates/cove-host/src/mapping.rs`, `crates/cove-host/src/session.rs`; Test `crates/cove-host/tests/session.rs`.

**Interfaces — Produces:** `TaskInfo { id, description, status, kind: TaskKind, tool_use_id: Option<String> }`; `enum TaskKind { Agent, Workflow, Shell, Other }` (`#[serde(default)]` → `Other`); `TaskKind::holds_turn(self) -> bool` (Agent | Workflow).

- [ ] Test `status_stays_running_while_a_subagent_runs`: turn 1 emits `task_started {task_id:t1, tool_use_id:tu1, task_type:local_agent}` and `background_tasks_changed [t1 local_agent]`, then ends; assert last status after `done` is `Running` and the `BackgroundTasks` event carries `tool_use_id == Some("tu1")`, `kind == Agent`. Turn 2 emits an empty list; assert status `Idle`.
- [ ] Test `bash_task_does_not_hold_running`: same with `local_bash`; assert `Idle` after turn 1.
- [ ] Implement: actor keeps `tasks: Vec<BackgroundTask>` and `task_tools: BTreeMap<task_id, tool_use_id>` (from `System{subtype:"task_started"}`, pruned to live ids on each list). `tasks_running` stays (idle timer). Status at turn end and on each list update = `Running` if `turn_running || subagents_running()`, else `Idle` (through `refresh_status`). Emit `BackgroundTasks` from the actor (needs `task_tools`) instead of `map_event`.
- [ ] Run `cargo test -p cove-host --test session`; commit.

### Task 2: Stop reaches background agents

**Files:** `crates/cove-proto/src/msg.rs` (`Request::StopTask { session, task_id }`), `crates/cove-host/src/daemon.rs`, `crates/cove-host/src/session.rs`; Test `tests/session.rs`.

**Interfaces — Produces:** `SessionHandle::stop_task(&self, task_id: String) -> Result<(), SessionError>`.

- [ ] Test `interrupt_stops_running_subagents`: after turn 1 leaves `t1` running, `interrupt()` → simulator report shows a `stop_task` control for `t1`.
- [ ] Implement `Cmd::StopTask`, and in `Cmd::Interrupt` call `stop_task` for each live task whose kind holds the turn.
- [ ] Run tests; commit.

### Task 3: Agent pane in the client

**Files:** `crates/cove/src/app.rs` (`State.agent_open: Signal<Option<String>>`, tool_use_id; cleared when `open` changes), `crates/cove/src/session_details.rs`, new `crates/cove/src/agent_pane.rs`, `crates/cove/src/items.rs` (open button on Agent/Task cards), `crates/cove/src/view.rs` (`Transcript::tool(id) -> Option<&Item>`).

- [ ] `view.rs` test `tool_finds_nested_card`.
- [ ] Task rows with a `tool_use_id` are buttons setting `agent_open`; others plain text.
- [ ] `agent_pane`: header (Back, description, status dot), Stop (`Request::StopTask`) while the task is live, children via `item_view` with key prefix `agent/{id}`; "Not in the loaded history" when `tool(id)` is `None`.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`, run the app and open a real background agent; commit.
