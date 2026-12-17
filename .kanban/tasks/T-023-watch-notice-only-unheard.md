# T-023: A watch notice carries only what the watcher has not heard yet
> A watched session that already messaged its watcher this turn ends with a one-line notice, and an attached outcome is the turn's closing answer, not every line it wrote on the way.

- **priority**: medium
- **effort**: M

## Criteria
- [x] Since the watcher's last notice (or the watch's start), the watched session sent the watcher a message with `send` that succeeded → the notice is `<target> finished. It already messaged you; `result` on <target> gives its last turn's text.` with nothing attached
- [x] It did not → the notice attaches how the span's last turn closed: the assistant text after that turn's last tool call, then that turn's errors (`error: …`). A turn queued ahead of the watcher's is not attached
- [x] `Failed` and `Back(Idle)` follow the same two rules; `NeedsAnswer`, `Stopped`, `Lost` stay one line
- [x] The `result` and `transcript` tools are unchanged: they stay the full pull for a watcher that wants more
- [x] Checked with two real daemons and the simulated CLI (`crates/cove-host/tests/integration/agents.rs`): reply by `send` → one line (`send_with_watch_after_a_reply_by_send_is_one_line`, which fails with today's duplicate text when detection is switched off); text-only answer and a queued turn ahead → closing text of A's turn (`send_with_watch_notifies_when_the_turn_ends`, `send_with_watch_to_a_busy_session_waits_for_its_queue`)
- [ ] Checked on the real surface, two sessions on different hosts (needs the laptop host on a build with this change):
  - A asks B with `send` + `watch`, B replies with `send` and then writes a summary for its own user → A receives B's reply once, then the one-line notice
  - A asks B with `send` + `watch`, B answers only in its turn's text → A's notice carries B's closing text and none of B's mid-turn narration

## Notes

### Seen 2026-12-17
This session sent a research question to `compass-macmini-kiot/01M9ZQSG2MF29A3A155XTXXMSD` with `watch: true`. B answered with `send` (TL;DR + 8 files). When its turn ended, the watch delivered `… finished.` followed by every text block of the turn: mid-turn narration ("The evidence is complete. Writing the report:", "The run13 hook log was overwritten…") and a second full summary of the same findings, written for B's own user ("I've sent the notifications report to cove agent …"). A paid for the report twice, and spent a turn re-reading it.

### Each party's view
- **The watcher (A)** wants each answer once and the conclusion, not the work log. It must never lose an answer: when B did not message it, the notice is the only place B's answer arrives. It can always pull more with `result` / `transcript`, so the notice can be lean if it says where the rest is.
- **The watched agent (B)** cannot avoid the duplicate. It does not know it is watched (the delivered prompt carries only the `From:` line, by design: memory *mechanism-not-policy*), and its closing text has a real reader: its own user in cove. Telling B "you are watched, don't repeat yourself" would be policy in prose and a second header line. The fix belongs to the mechanism that forwards B's text.
- **The person** reads both transcripts. The duplicate is noise in A's transcript and tokens on their bill.
- **The host** that runs the watch is A's host, and B's event log already records everything needed: every prompt, tool call (`ToolUse` with its `input`), tool result (`is_error`) and error (`EventKind`, `crates/cove-proto/src/msg.rs:1160-1200`), persisted on disk. The decision can be made from that log alone.

### Design
The notice covers **what happened in B since the watcher's last notice** (or since the watch began), not "B's last turn". "Last turn" is the wrong window in cove, verified in code:
- Turns are cut at every `UserPrompt` (`crates/cove-host/src/eventlog.rs:100-103`). A steered prompt (`priority: next`) logs a `UserPrompt` mid-turn (`session.rs:1328`), so it splits B's work in two.
- B stays `Running` through queued prompts and launched subagents and goes `Idle` only when nothing follows (`session.rs:1926-1931`). One `Finished` can therefore close several turns: the one that answered A and a later one from someone else.
- A turn Claude Code starts by itself (task notification) logs no `UserPrompt` (`eventlog.rs:104-108`), so it is glued to the turn before it.

Steps:
1. `run_watch` (`crates/cove-host/src/agents.rs`) keeps a local `seen: u64`: B's last event seq when the watch began. For `send` + `watch` it is read before A's prompt is delivered, so the window includes A's prompt. It is a variable inside the watch task, not shared state: no lock, no reset rule, no cross-connection race.
2. On a notice that carries an outcome, `notify` loads B's events after `seen` (pages of `LoadBefore` from the end until a page reaches `seen`; `Request::LoadBefore` is the only range request, `crates/cove-proto/src/msg.rs:493`), then moves `seen` to the window's last seq.
3. One pure fn in `crates/cove-host/src/agents/render.rs`: `notice_outcome(window, watcher: &SessionId) -> Option<String>`.
   - `None` when the window has a successful `mcp__cove__send` to `watcher` (a `ToolUse` whose `to` names A's session, with a `ToolResult` that is not `is_error`). Session ids are ULIDs, unique across hosts, so the session part of either form of `to` is enough (`crates/cove-proto/src/addr.rs`).
   - Else how the window's last turn closed: assistant text after that turn's last `ToolUse`, then that turn's `Error`s. Bounded by the window's last `UserPrompt`, so a turn queued ahead of A's (another prompt, one `Finished` for both) is not attached; found by the existing integration test, where the fake CLI's turns have no tool calls.
4. `notice::Outcome { Sent, Closing(String) }`; `Notice::text` gives the one-line text with the `result <target>` pointer for `Sent`. The `send`/`watch` tool descriptions (`crates/cove-host/src/mcp.rs`) and `docs/agent-tools.md` say what a notice carries. `turn_outcome` (`render.rs:24`) has one caller (`agents.rs:875`) and goes.
5. Verified on the real surface (criteria above). One unit test on the pure fn, for the case the surface cannot produce on demand: a `send` to A that failed (`is_error`) still attaches the closing text.

Rejected: marking "B messaged A" in `Watches` from the `Deliver` handler (`daemon.rs:1381`). Shared state reset per turn, request handling coupled to the watch registry, and a race: B's `Running` push and B's reply travel on different connections.

### Cases
| Case | What the window holds | Notice |
|---|---|---|
| B replies with `send`, then summarizes for its user | A's prompt … send to A … summary | one line |
| B answers only in text | A's prompt … closing text | closing text |
| Someone steers B (`priority: next`) after B replied to A | send to A, the steered prompt, more work | one line (the send is still in the window) |
| A's prompt queued behind another prompt; B runs both, one `Finished` | the other turn and A's turn | decided over both: one line if B sent to A, else the closing text of the last one |
| B's turn ends by itself starting a follow-up turn (task notification) | both, glued | same rule, closing text is the latest |
| B interrupted (Stop) | work up to the stop | send found → one line; else what it wrote, with the error |
| B's `claude` exits mid-turn, or is resumed on another account (`session.rs:1934`, replay `session.rs:1921`) | the events up to the exit, `error: Claude Code exited during the turn` (`session.rs:1975`), then the resumed run | same rule; events live in B's event log, so nothing in the window is lost |
| B's host restarts (macOS/Linux keep `claude` running; Windows ends it) | the log is on disk; A gets `Lost`, then `Back(status)` | `Back(Idle)` carries the window, same rule |
| Watch with no send (`watch` tool, open span), several turns | everything since the previous notice | each notice covers only what is new |

### Edges accepted
Every miss below costs a duplicate or one `result` call; none loses an answer silently.
- B messages A mid-turn with a question, keeps working, and puts the real answer only in its closing text. A gets the one-liner and has to pull `result <B>`. The pointer in the notice is what makes that cheap. Losing the answer silently would be worse; repeating every reply every time is what this task removes.
- A subagent of B (`Subagent` events) sends to A: not counted, B's closing text is attached.

### Simulation 2026-12-17 (`/tmp/t023/sim.py`, both algorithms in Python over real logs)
Corpus: 211 session logs from this laptop and the kiot Mac mini, 66,905 events (forks dropped: they copy the parent's log).
- Structure the design relies on, counted: 218 turns started with no `user_prompt` (self-started), 97 idles that close more than one turn, ~234 prompts logged inside an open turn (steers, e.g. this session's seq 138).
- Real notices: 13 carried an outcome; 4 of them repeated a reply B had already sent A (11,299 chars). 6 could be replayed with B's log at hand: the 3 duplicates become one line, the 3 others keep their answer (a rate-limit error, "pong from kiot", a 4 KB analysis B never sent). No answer lost.
- 15 synthetic cases (reply+summary, narration, link-form `to`, failed send, send to someone else, steer, queued before/after A, self-started turn, interrupt, `claude` exit, account replay, host restart, mid-turn question, subagent send): proposed matches the expectation in all but the two accepted edges. Today's rule leaks another prompt's turn text to A when a prompt queued after A's runs before idle ("OTHER RESULT").

### Out of scope (watch gaps found while checking, for their own card)
- The watcher's host restarts: `Watches` is an in-memory map (`crates/cove-host/src/agents.rs:115-118`) and `restart.rs` does not carry watches, so the watch ends without a notice and A waits for nothing.
- The watched session is deleted: `run_watch` returns on `NotFound` without telling A (`agents.rs`, the `SessionsChanged` and `Back` arms).
