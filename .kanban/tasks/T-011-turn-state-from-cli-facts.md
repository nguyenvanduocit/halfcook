# T-011: Turn state from the CLI's own facts

Status: Doing — host rewrite builds and passes tests; real-surface check waits for a host reinstall.

## Goal
cove-host knows exactly when a session's turn runs, from what the Claude CLI reports.

## Protocol facts (raw stream, claude 2.1.348, `--replay-user-messages`)
- Every turn opens with `system/init` and ends with one `result`.
- A host prompt is echoed (`type:user`, `isReplay:true`, `uuid`) when its turn starts. A prompt sent
  mid-turn is merged; the single `result` lists every uuid it answered in `user_message_uuids`.
- An interrupted turn's `result` (`error_during_execution`) still names its prompt.
- A resumed CLI's first `result` names the new prompt.
- A turn the CLI starts itself carries `result.origin` (`task-notification`, `peer`) and no uuids.
- Repro scripts: /tmp/cc-echo/{run,run2,interrupt,resume}.py.

## Design (crates/cove-host/src/session.rs)
`turn: Option<Turn>`:
- `Turn::Prompted(uuids)` — set when the host sends a prompt; a steered prompt adds its uuid.
  Ends when results have answered every uuid.
- `Turn::Own` — opened by `system/init` with no turn running.
- A result that answers none of the uuids in flight and has no `origin` is dropped with a warning.
- A failure with no result frame ends the turn.

Library: claude-code-agent 0.17.0 adds `TurnResult::user_message_uuids`.

## Remaining
1. Point crates/cove-host/Cargo.toml at claude-code-agent 0.17.0 once the release is published.
2. Reinstall cove-host (restarts the host and ends every session under it: coordinate first).
3. Verify on the real surface: background-task notification while idle (cove-48 saw Idle mid-turn),
   peer message while idle, message sent mid-turn, interrupt — Running then Idle each time.
4. Follow-up: show a peer prompt in the transcript from `AgentEvent::IncomingPrompt` (0.16.0+).

## Related uncommitted edit
`crates/cove/src/chat.rs:213` scroller anchor flag false (send no longer pins the prompt to the top).
