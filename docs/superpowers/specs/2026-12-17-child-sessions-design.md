# cove forks and side chats — design

## Intent

The owner wants Claude Code web's side chat in cove, and a fork beside it: from any session, start another
conversation that knows its context up to a chosen reply. Several can run at once. Agents get the same ability
through MCP. Both are sessions started by forking the parent's Claude conversation; one parameter, `kind`, decides
how cove treats the result:

- A **fork** is a session of its own in the left sidebar. Its transcript holds the parent's conversation up to the
  fork point, then its own turns.
- A **side chat** sits beside its parent: it opens in the parent's right panel, is hidden from the left sidebar, and
  is archived and deleted with its parent.

## What Claude Code web does (reverse-engineered 2026-12-17)

- claude.ai/code: right panel, New tab → Side chat (⌘;). Each question is sent to the session's running CLI as
  `{"type":"control_request","request":{"subtype":"side_question","question":"…","history":[{"question","response"}]}}`;
  the browser keeps the history and resends it every time.
- Local CLI 2.1.348 answers with `control_response.response.response` (text): mid-turn without interrupting, with
  the session's whole context, with no tools; the main conversation never sees it.
- cove does **not** use `side_question`: the owner chose forks for both kinds (one code path, real sessions that
  can run in parallel and be driven over MCP).

## Verified CLI behaviour this design rests on (CLI 2.1.348, 2026-12-17)

- `claude --resume <parent claude id> --fork-session --resume-session-at <assistant message uuid>` starts a new
  Claude session that knows the conversation up to that message and nothing after; the parent is untouched.
- It works while the parent's own CLI is alive and mid-turn; the parent's turn finishes normally.
- Claude with no tools (`--tools ""`, Opus 5.5) does not answer usefully from a forked working session: asked to run
  something it writes tool calls as plain text until its output limit, and asked a question mid-task it plans a
  check, has nothing to run it with and ends the turn with only thinking. So forks and side chats run with every
  tool.
- `--resume-session-at` is hidden from `claude --help`: a CLI update may change it.

## Goals

1. **Fork** from the latest reply (left sidebar context menu) or from any reply (its actions): a new session in the
   sidebar.
2. **Side chat** from any reply (its actions): a conversation in the parent's right panel that always goes with its
   parent.
3. Both have every tool and work in the parent's folder; many can run at the same time.
   A side chat is told what it is in a brief (`children::side_chat_brief`) that the host sends as its first turn,
   right after the fork point, and leaves out of the session's log: help the user understand the parent's work,
   change nothing, and offer to `send` anything that should be done to the parent. Forks get no brief.
4. Agents create and read both through the existing MCP session tools.

## Non-goals

- Live side questions (`side_question` on the parent's process).
- Worktrees or any isolation of a fork's files: a fork edits the same folder as its parent, as subagents do.
- Merging a fork's or side chat's result back into the parent.

## Anti-goals (a failure even if it works)

- A second session model: a fork and a side chat are sessions; send, transcript, wait, interrupt, archive and
  rename work on them unchanged.
- The parent's conversation or log changing because a fork or side chat exists or runs.

## Design

### Data (cove-proto)

- `SessionInfo.parent: Option<Parent>`, `Parent { session, at }`: set on a side chat only. `at` is the `seq` in the
  parent's log its conversation ends at. It never changes.
- `ChildKind { Fork, SideChat }`, `NewChild { session, at: Option<u64>, kind }`.
- `Request::CreateSession { parent: Option<NewChild> }` starts a fork or side chat of `session`; project is the
  parent's, and mode, model and effort default to the parent's.
- `EventKind::ClaudeMessage { uuid, claude_session }`: a fork point, logged after each main-thread assistant message.
- `EventKind::ForkedFrom { session, at, kind }`: the first event of a fork's or side chat's own.

### Fork points (cove-host)

- The host logs `ClaudeMessage` after every assistant message of the main thread (the SDK's `AgentEvent::Message`),
  with the Claude session id it belongs to.
- The default fork point is the parent's latest marker, mid-turn included. A session with no marker (logged before
  markers shipped) forks from its latest state with `--resume --fork-session` and no `--resume-session-at`.
- Creating either kind refuses when the parent has no Claude session yet.

### Starting one (cove-host)

- The first CLI start uses `--resume <claude id> --fork-session --resume-session-at <uuid>`; once `system/init`
  reports its own Claude session id, that is stored and later starts resume it, as any session does.
- A fork's log is a copy of the parent's events up to the fork point (images and files copied too), then
  `ForkedFrom`, then its own turns: it reads as a session of its own. A fork with no title is named
  "Fork: <parent title>".
- A side chat's log is `ForkedFrom` then its own turns; it is shown beside its parent, so it does not copy it.
- Archiving, unarchiving or deleting a session does the same to its side chats, recursively.

### MCP (cove-host)

- `create_session` takes optional `parent` (a session address), `parent_at` (default: the latest fork point) and
  `kind` (`side_chat`, the default, or `fork`).
- `query_sessions` returns `parent` on side chats and takes `parent` to list one session's side chats.

### App (cove)

- Left sidebar: lists sessions without a parent, forks included. A session row's context menu has **Fork**, from the
  latest point; the fork opens in the main pane.
- Each finished reply's actions: **Side chat from here** and **Fork from here**, on replies with a fork point.
- A side chat opens in its parent's right panel with its own chat and composer; the right bar shows an icon per
  side chat with the running dot agents have, and its heading has Delete. A side chat's own replies offer neither
  action.

## Decisions the owner made

- Side chat and fork share one mechanism (a forked CLI), told apart by `kind`.
- Both have every tool.
- Fork: in the left sidebar's context menu and in each reply's actions; it opens as a new session.
- Side chat: only in each reply's actions; it opens in the right panel. The right bar has no button to start one.
- Several at once; agents create and read them over MCP.

## Calls made by the designer (correct any)

- No worktrees for forks (owner's standing preference); a fork and its parent may edit the same files.
- Fork points are assistant messages, mid-turn included.
- A side chat forked mid-turn inherits the parent's unfinished step; with every tool it may carry on with that work.
