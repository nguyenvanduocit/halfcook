# cove history: search, branch, import, cost — design

## Intent

The owner wants cove's conversation history to be the best of any agent app, while keeping cove's design: cove
owns its history (`sessions/<id>.jsonl`) and never reads Claude Code's transcript to show a conversation. A survey
of 17 agent apps in `docs/references/` (2026-12-16) found no app that does all of: never lose an event, open any
conversation instantly, search every conversation on every host, rewind and fork without losing a branch, import
sessions started in the plain `claude` CLI, and total cost by session/project/account/day. cove already does the
first two. This design adds the other four.

## Goals

1. **Search** every conversation on every host the client knows: prompts, replies, thinking, tool names and inputs,
   tool results, errors. Results jump to the turn.
2. **Branch**: rewind a session to before a turn (later turns stay stored, hidden), and fork a new session from a
   turn. Both continue the Claude conversation from that point.
3. **Import** a session started in the plain `claude` CLI on a host into a cove project, then continue it in cove.
4. **Cost**: cost and tokens per turn, session, project, account and day.

## Non-goals

- Reading Claude Code's transcript to show a conversation, ever. Import reads it once.
- Syncing history between hosts. Each host keeps its own; the client fans out.
- Semantic / embedding search. Full-text first.
- Moving events out of the jsonl logs.

## Anti-goals (a failure even if it works)

- The index becomes something that cannot be deleted. Deleting `index.db` must lose nothing: the host rebuilds it
  from the logs and `state.json`.
- An append waits on the index. The log stays the only write on the event path; a slow or broken index never
  delays or drops an event.
- A rewind deletes anything. Rewound turns stay in the log and in search, marked hidden.

## Constraints

- Rust, workspace lints (`clippy unwrap_used/expect_used/panic = deny`, `forbid(unsafe_code)` in our crates).
  `rusqlite` with the `bundled` feature is fine: the unsafe is inside the dependency.
- The log format is a contract: `SessionEvent { seq, at, kind }`, one per line, appended and fsynced before
  broadcast (`crates/cove-host/src/eventlog.rs:1,17-21,95-112`). New information goes in as new fields with
  `#[serde(default)]` or new `EventKind` variants, never by rewriting old lines.
- Wire protocol changes are additive (as `mode`, `model`, `effort` were: `crates/cove-proto/src/msg.rs`).
- A host may be offline; the client must show partial search results and say which hosts did not answer.

## Approaches considered

- **A — logs stay the truth, plus one derived SQLite index per host (picked by the owner, 2026-12-16).** Full-text
  search (FTS5), cost totals and session lists come from `index.db`, built by reading the logs. Deleting it loses
  nothing. Adds the `rusqlite` dependency.
- B — everything in SQLite, events included (t3code, goose). One transactional store, but every existing log must
  be migrated and the append-only file that cannot be half-rewritten is gone.
- C — files only: scan logs on each search, compute stats on demand. No new dependency; search slows past a few
  hundred sessions and cross-host search means scanning remote disks per query.

## Design

### 1. The index (`<state dir>/index.db`)

- Derived only. Sources: every `sessions/<id>.jsonl` and `state.json`.
- **Metadata stays in `state.json` as the source of truth** (my call — see "Calls made" below). The index keeps a
  mirror of projects and sessions so queries can join and filter by project, archived, model, account.
- Tables (names are the builder's; content is fixed):
  - `indexed(session, through_seq)`: how far each log has been read.
  - `turns(session, turn, first_seq, last_seq, at, hidden, cost_usd, input_tokens, output_tokens,
    cache_read_tokens, cache_write_tokens, model, account, duration_ms)`.
  - An FTS5 table over searchable text: `(session, seq, turn, field, text)` where `field` is one of prompt, reply,
    thinking, tool (name + input), result, error.
  - Session/project mirror rows.
- **Write path:** after `EventLog::append` returns, the session actor sends `(session, event)` to one index writer
  task on a channel. The writer upserts by `(session, seq)`, so replaying an event is harmless (idempotent). If the
  channel is full or the writer is down, the event is skipped; catch-up fixes it.
- **Catch-up:** at host start, and whenever the writer sees a gap, it reads each log from `through_seq + 1` using
  the log's existing offset index. A missing or corrupt `index.db` is deleted and rebuilt the same way. Schema
  version in `PRAGMA user_version`; a mismatch rebuilds.
- Metadata changes (`Store::update_session`, create, delete) also notify the writer.

### 2. Search

- New request `Search { query, project: Option<ProjectId>, include_hidden: bool, limit }` →
  `Response::SearchHits { hits: Vec<SearchHit> }`, where a hit has session, project, title, turn, seq, field, a
  snippet with match ranges, and `at`.
- The client sends it to every connected host at once, merges by rank then recency, groups by session, and lists the
  hosts that failed or timed out.
- Opening a hit opens the session at that turn: `LoadBefore`/`Attach` already page by turn; the client loads
  enough turns to include `seq` and scrolls to it.
- The agents' MCP surface gets a `search` tool over the same request (mechanism, not policy).

### 3. Cost

- Extend `EventKind::Done` with the turn's usage the SDK already reports in `TurnResult`
  (claude-code-agent ea6c64e `src/agent.rs`, `TurnResult`): input/output/cache tokens, `model_usage`, `duration_ms`,
  `num_turns`. All new fields `#[serde(default)]`. `mapping.rs:66,94` fills them.
- Old logs have only `cost_usd`; totals show tokens as unknown for those turns.
- New request `Usage { group_by: Session | Project | Account | Day | Model, since, until, project,
  utc_offset_minutes }` → rows of totals, answered from `turns`. `at` is stored in UTC; `Day` groups by the
  client's local day using `utc_offset_minutes`, so every host cuts days the same way. The client sums across
  hosts.

### 4. Branch: rewind and fork

- **Record Claude's message ids from now on**, because `--resume-session-at <message id>` needs them
  (claude-code-agent ea6c64e `src/session.rs:292-299`) and old logs cannot get them back. `UserPrompt` gains
  `claude_uuid: Option<String>` (the prompt's `UserMessage.uuid`, set by cove when it sends). Whatever else
  `--resume-session-at` needs to cut cleanly between turns (for instance the last assistant message id of a turn) is
  recorded on `Done`. **The builder must confirm with the real CLI which message id `--resume-session-at` expects
  and whether it keeps that message; this design only fixes that the ids are captured at the time they happen.**
- This capture ships in the first milestone, before rewind and fork exist, so sessions made from then on can branch.
- **Rewind to before turn N:** append `EventKind::Rewound { to_turn: N, by }`. The turn view hides turns ≥ N (kept
  in the log, searchable with `include_hidden`). If Claude is running for the session, the host stops it; the next
  prompt starts Claude with `resume` + `resume_session_at` at the end of turn N−1. Refused while a turn runs. A
  rewind may be undone by another `Rewound` that points later.
- **Fork from turn N:** create a new session in the same project whose log starts with
  `EventKind::ForkedFrom { session, turn }` and a copy of turns 1..=N, renumbered from seq 1; images those turns
  reference (`sessions/<id>/`) are copied too. Its first prompt
  starts Claude with `resume` + `resume_session_at` + `fork_session`. `SessionInfo` gains
  `forked_from: Option<(SessionId, u32)>`.
- Sessions without recorded ids cannot rewind or fork; the UI says so instead of offering the action.
- **Files:** rewind also restores the files Claude changed since turn N, through the SDK's
  `rewind_files(user_message_id, dry_run)` (claude-code-agent ea6c64e `src/session.rs:1147-1155`), which takes the prompt's uuid, the same
  `claude_uuid` milestone 1 records. The UI first shows the `dry_run` result (which files change) and asks to
  confirm. Fork does not touch files: the fork continues in the same folder as it is.
- **Checkpointing must be on before the edits happen.** Claude Code 2.1.337 contains
  `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING` and `CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING` (found in the binary's
  strings), which suggests checkpointing is off by default under the SDK (MEDIUM: inferred from the names). Milestone
  1 sets `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=1` in the env cove passes to `claude` and confirms with a real
  edit + `rewind_files(dry_run: true)` that the file is listed.

### 5. Import

- New request `ListImportable { project: ProjectId, limit }`: the host lists Claude transcripts whose recorded `cwd`
  is the project's path, newest first, with Claude's title (`custom-title` / `ai-title` / `summary` lines),
  first prompt, last activity, and whether cove already imported it (match on `claude_session_id`).
  Reference implementations: paseo `providers/claude/agent.ts:2117-2151`, muxy `agent_sessions/parse.rs:129-139`.
- New request `Import { project, claude_session_id }`: the host converts the transcript once into a new cove log
  (`UserPrompt`, `Text`, `Thinking`, `ToolUse`, `ToolResult`, `Subagent`, `Done` per turn, `claude_uuid` filled
  from the transcript), creates the session record with `claude_session_id` set, and indexes it. The next prompt
  resumes it with `resume`.
- Lines the converter does not know are skipped and counted; the import result reports the count.
- A transcript already open in another `claude` process is imported but marked so the first prompt reports the
  existing "open in another Claude Code process" error (`crates/cove-host/src/session.rs:731-737`).

## Milestones (order is my proposal)

1. Index + search, plus id capture, file checkpointing on, and the extended `Done` (all cheap, and every day
   without them is history that can never be rewound, forked or costed).
2. Import.
3. Cost view.
4. Rewind and fork.

## Left to the builder

- Table and column names, FTS tokenizer settings, snippet length, ranking weights.
- Channel size and batching of the index writer.
- UI layout of search, cost and import (use the `mockup` skill before UI code).
- How far back `ListImportable` scans and how it caches.

## Calls made (not discussed with the owner)

- `state.json` stays the metadata source of truth; the index only mirrors it. When proposing approach A, I said
  metadata would move into the index file; that would break "deleting the index loses nothing", so it stays.
- Fork copies turns into the new log rather than referencing the parent's log, so a fork stays readable if the parent
  is deleted.
- Rewind hides turns instead of truncating, and stays searchable behind `include_hidden`.
- Milestone order above.
- Fork copies the parent's images with the turns.
- Rewind stops a running Claude and is refused mid-turn.
- Day totals use the client's UTC offset, sent in the request.

- Rewind restores files as well as the conversation (the owner skipped the question; picked because the goal is
  to beat every app, and Claude Code's own `/rewind` does both).
