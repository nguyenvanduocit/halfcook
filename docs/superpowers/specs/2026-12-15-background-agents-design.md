# Background agents: running status and opening one

## Intent

A turn can end while the subagents it launched keep working. Cove shows that session as `idle`, which is wrong, and gives no way to look inside one of those agents. The user wants the session to read as running until its agents are done, and to open any background agent to watch it work.

## Goals

- A session is `Running` while its turn runs **or** any of its subagent/workflow tasks runs. It turns `Idle` (and fires the "finished" notification) only when both are over.
- Clicking a task in Session details → Background tasks opens that agent in the right pane: its description, its live transcript, a Stop button, and Back to the details.
- The `Agent` tool card in the chat opens the same pane.
- Stop stops everything the session is doing: the turn and every running subagent task.

## Non-goals

- No new session status. `Running` covers "turn running" and "agents running" alike (user's pick).
- Background bash/monitor tasks (dev servers, watchers) never hold the session `Running`; they stay listed in Background tasks but cannot be opened.
- No time limit on a stuck task: the CLI's `background_tasks` list is authoritative (replace semantics) and a stopped Claude process clears it.
- No separate storage of subagent transcripts.

## Approaches

**Status while agents run** — considered: (A) keep `Running`; (B) a new `Background` state, as t3code, Paseo, kandev do. **Picked A**: one fewer state across the wire format, sidebar, and notify rules; the notification still fires at the right moment because it keys on `Running → Idle`.

**Opening an agent** — considered: (A) scroll to and unfold its card in the chat; (B) a right pane replacing Session details, as t3code and kandev do; (C) a sheet over the chat, as orca and Paseo do. **Picked B**: the list already lives in that panel, and the main chat stays readable while several agents run in parallel.

## Design

**Host (`cove-host`)**
- Track tasks from the SDK: `BackgroundTasks` (replace semantics) for the live set, `System { subtype: "task_started" }` for `task_id → tool_use_id` and the task type.
- `subagents_running` = any live task that is not `ambient` and whose type is a subagent or workflow (`local_agent`, `local_workflow`). It decides the status only. The idle timer still waits for every non-ambient task: stopping `claude` would kill a background build or dev server with it.
- At turn end (`session.rs` Done/Error handling) the status goes `Idle` only when `subagents_running` is false; otherwise it stays `Running`, and the `BackgroundTasks` update that empties the set moves it to `Idle`.
- `Cmd::Interrupt`: interrupt the turn if one runs, then `stop_task` every running subagent task.

**Wire (`cove-proto`)**
- `TaskInfo` gains `tool_use_id: Option<String>` and a kind (subagent / workflow / shell / other), filled from what the host tracked.

**Client (`cove`)**
- A task row whose `tool_use_id` is known is clickable; so is the `Agent` tool card.
- The right pane switches between Session details and an agent view. The agent view renders the matching tool's `children` with the existing `item_view`, so new `Subagent` events stream in live, plus the description, a status line, a Stop button for that task, and Back.
- Per-task Stop needs a new request to the host carrying `task_id`, answered with `stop_task`.

## Left to the builder

- Exact name and placement of the Back control and the card's "open" affordance.
- Whether the agent view stays open (showing it finished) after its task completes, or returns to details; default: stays open.
- Matching the SDK `task_type` strings by reading `claude-code-agent` at the pinned rev.
