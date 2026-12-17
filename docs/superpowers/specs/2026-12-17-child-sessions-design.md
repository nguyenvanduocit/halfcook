# cove child sessions: fork and side chat — design

## Intent

The owner wants Claude Code web's side chat in cove, and more: from any session, open other conversations that
start from its context, several at once, running in parallel, without cluttering the session list. Agents get
the same ability through MCP. cove already has one idea for this, the session; so a fork and a side chat are
sessions too, **child sessions**, that remember their parent and the point they started from. One parameter,
`kind`, decides how cove treats them.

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
- Claude with no tools (`--tools "" --strict-mcp-config`, Opus 5.5), asked to run something, writes tool calls as
  plain text and repeats them until its output limit, fork or fresh session alike; an appended system prompt does
  not stop it. So every child runs with the full tool set.
- `--resume-session-at` is hidden from `claude --help`: a CLI update may change it.

## Goals

1. **Fork**: a child session from any assistant message of its parent, that can become a session of its own.
2. **Side chat**: a child session for asking about the parent's work, that always goes with its parent.
   Both have every tool and work in the parent's folder.
3. Many children per session, running at the same time.
4. Children stay out of the left sidebar; they open in the right panel of their parent.
5. Agents create and read children through the existing MCP session tools.

## Non-goals

- Live side questions (`side_question` on the parent's process).
- Worktrees or any isolation of a fork's files: a fork edits the same folder as its parent, as subagents do.
- Merging a fork's result back into the parent.
- Children in the left sidebar or the session search list.

## Anti-goals (a failure even if it works)

- A second session model: a child is a session; everything that works on a session (send, transcript, wait,
  interrupt, archive, rename) works on a child unchanged.
- The parent's conversation or log changing because a child exists or runs.

## Approaches considered

1. **Side chat via `side_question`, fork via a forked CLI** — instant and live, but two backends behind one model,
   no parallel side chats, depends on the parent's process. Not chosen.
2. **Both kinds are forked CLIs with every tool; `kind` decides only where the child lives** — one code path; a side
   chat is a snapshot that takes seconds to start and does not see the parent's later progress. **Chosen by the
   owner.**
3. Children as a separate object beside sessions — duplicates every session feature. Rejected.

## Design

### Data (cove-proto)

- `SessionInfo` gains `parent: Option<Parent>`, `Parent { session: SessionId, at: u64, kind: ChildKind }`,
  `ChildKind { Fork, SideChat }`. `at` is the `seq` of the parent's assistant message the child starts after. It
  never changes after creation.
- `Request::CreateSession` gains `parent: Option<Parent>` (kind and fork point). A child takes the parent's project;
  mode, model and effort default to the parent's.

### Recording fork points (cove-host)

- From now on the host records the Claude `uuid` of every assistant message it logs (the id `--resume-session-at`
  was verified with) and the Claude session id it belongs to. Only this id capture ships here; search, cost and file
  checkpointing stay in the history design's milestones.
- The default fork point is the parent's latest assistant message with a recorded uuid, mid-turn included, so a side
  chat or an agent forking itself sees the turn in progress. (Builder verifies a fork at an assistant message whose
  tool call has no result yet; if the CLI rejects it, the default falls back to the last finished turn.)
- Prompts sent into a running turn and an interrupted turn's partial output are not fork points.
- A message without a recorded uuid (everything logged before this ships) cannot be forked from; the UI does not
  offer it there. A session with no recorded uuid at all forks from its latest state with `--resume --fork-session`
  and no `--resume-session-at`. (Builder verifies this on a parent mid-turn; if the CLI rejects or corrupts it, those
  sessions show the action disabled.)

### Starting a child (cove-host)

- Creating a child refuses when the parent has no Claude session yet (nothing to fork).
- The child's first CLI start uses `--resume <parent claude id> --fork-session --resume-session-at <uuid>`; when
  `system/init` reports the child's own Claude session id, the host stores it as the child's `claude_session_id`,
  and later starts resume that, as any session does.
- Every child starts with the same tools, settings and cove MCP server as any session.
- A child's log starts with `EventKind::ForkedFrom { session, at, kind }` and then only its own turns. It does not
  copy the parent's turns (this replaces the history design's "copy turns 1..=N": the child is shown inside its
  parent, so a copy only duplicates search hits).
- Archiving or deleting a session does the same to its children, recursively; unarchiving a session unarchives all
  its children.
- **Move to sidebar** (forks only): drops the fork's `parent`, so it becomes a top-level session that its old parent
  no longer archives or deletes. The host first writes into the fork's log a copy of the parent's events up to `at`
  (renumbered, images copied, before the fork's own events), so the fork reads on its own afterwards. Side chats
  cannot be moved. MCP: `move_to_sidebar(session)`; app: an action in the child's heading.

### MCP (cove-host)

- `create_session` takes optional `parent_session`, `parent_at` (default: the latest forkable message) and `kind`
  (`fork` | `side_chat`).
- `query_sessions` returns `parent` for each session and takes a filter for one parent's children.
- `send`, `transcript`, `wait`, `result`, `interrupt`, `archive_session`, `delete_session` need no change.

### App (cove)

- Left sidebar: lists only sessions without a parent.
- Right panel icon bar (T-016): each open child of the current session gets an icon (fork and side chat icons
  differ) with the running dot agents have; clicking opens it as a chat with its own composer, reusing the session
  chat view. Its heading names the kind and links to the parent message it started from. On iPhone a child opens the
  way an agent does.
- Opening children: "New side chat" and "New fork" from the panel (side chat on ⌘;, as on the web) start from the
  latest forkable message; each assistant message's actions offer "Side chat from here" and "Fork from here".
- A list of the session's children (all, including closed tabs) is in the panel so a closed child can be reopened.

## Decisions the owner made

- Side chat and fork are both children: sessions with a parent link and the fork point, told apart by one `kind`
  parameter.
- Both run as forked CLIs with every tool.
- Children are not in the left sidebar; they open in the right panel like subagents.
- Several children, running in parallel; agents create and read them over MCP.
- A fork can be moved to the sidebar and then outlives its parent; side chats always go with their parent.

## Calls made by the designer (correct any)

- No worktrees for forks (owner's standing preference); a fork and its parent may edit the same files.
- Fork points are assistant messages, mid-turn included.
- Unarchive restores all children.
- Child logs reference the parent instead of copying its turns.
- Archive/delete cascades to children that were not moved to the sidebar.
- Children of children are allowed in the data and MCP; the app offers new children only from the session open in
  the main view.

## Left to the builder

- Icons, labels and the exact layout of the child list in the panel.
- Where the uuid is read from the stream (assistant event `uuid`) and which event field carries it in the log.
- How the right panel keeps which child tabs are open (per session, like agent tabs today).
