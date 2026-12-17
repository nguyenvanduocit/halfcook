# Forks and side chats Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** From any cove session, start a side chat (in the right panel) or a fork (a new session in the sidebar) from any reply, both with every tool, many at once, also over MCP.

**Architecture:** The host records each Claude assistant message's uuid as a log marker. A fork's or side chat's first CLI start forks the parent's Claude session at that uuid (`--resume --fork-session --resume-session-at`). `kind` decides what the result is: a fork is a top-level session whose log starts with a copy of the parent's events; a side chat keeps `parent: Some(Parent)`, is hidden from the sidebar, opens as a right-panel tab and is archived and deleted with its parent.

**Tech Stack:** Rust 2024 workspace (cove-proto, cove-host, cove), claude-code-agent SDK (owner's crate, `~/projects/claude-code-agent`), shadcn-rs GUI.

**Spec:** `docs/superpowers/specs/2026-12-17-child-sessions-design.md`

**Peers read:** opencode forks "a child session with this session's history before a message"
(`docs/references/opencode/packages/core/src/plugin/skill/opencode/api/session/fork.md:3-8`); kandev forks only completed
turns (`docs/references/kandev/apps/backend/internal/orchestrator/conversation_fork.go:68-72`); orca copies the transcript
through an entry id (`docs/references/orca/src/main/claude/transcripts/claude-conversation-fork-worker-entry.ts:21-29`).

## Global Constraints

- Owner's working rules: no TDD and minimal tests: verify on the real surface (real CLI, cove MCP tools, the dev app). Edit the main checkout, no worktrees.
- Cargo goes through `scripts/cargo` (AGENTS.md:60). With `COVE_SHADCN_PATH` set, run clippy as `RUSTC_WORKSPACE_WRAPPER="$(rustup which clippy-driver)" scripts/cargo check …` and tests with `scripts/cargo test`: `cargo clippy` and `cargo nextest` are external subcommands and drop the wrapper's path patch.
- Install the host with `scripts/install-host.sh` (restarts every session on the Mac: message peers first); the app with `scripts/install-app.sh dev`.
- Kanban card **T-019** tracks this work; commits reference `T-019` and happen only when the owner asks.
- Publishing claude-code-agent to crates.io is outward-facing: ask the owner before `cargo publish`.
- Forks and side chats start with the full tool set and cove's MCP server.

## Review Focus

1. A parent that has never been prompted: creating either kind is refused with "this session has no conversation to fork yet". Checked in Task 5.
2. A side chat after its CLI restarts resumes its own conversation, not its parent's. Checked in Task 5.
3. A side chat made mid-turn, at an assistant message whose tool call has no result yet: it starts and answers. Checked in Task 5.
4. Deleting a parent: its side chats' CLIs stop and their logs and folders are gone; its forks remain. Checked in Task 5.
5. A session logged before markers shipped: a fork from the sidebar forks its latest state; "from here" is not offered on its old replies. Checked in Tasks 5 and 8.

---

### Done (Tasks 1-4, 6, 7)

- [x] SDK `AgentEvent::Message { uuid }` (claude-code-agent 0.17.2, path patch in cove `Cargo.toml`).
- [x] Protocol: `Parent { session, at }` on side chats, `ChildKind`, `NewChild`, `CreateSession.parent`, `ClaudeMessage`, `ForkedFrom`.
- [x] Host: markers; `children::fork_point`; `children::copy_history` for a fork's log; fork start flags; side chat cascade on archive/delete; forks named "Fork: <parent title>".
- [x] MCP: `create_session` `parent`, `parent_at`, `kind`; `query_sessions` `parent`.
- [x] Mockup agreed by the owner (2026-12-17): Fork in the sidebar context menu; "Side chat from here" and "Fork from here" in each reply's actions; side chat tab with Delete; no start button on the right bar.
- [x] App: `Item::ForkPoint`, `Turn.fork_at`, `ChatActions.fork`, sidebar "Fork", `SideTab::Child` with `child_pane`, rail icons for side chats.

### Task 5: Verify host behaviour on the real CLI

- [ ] **Step 1:** `scripts/install-host.sh`; confirm with `mcp__cove__hosts` that the host is up.
- [ ] **Step 2:** On a scratch project: create session P, send "The secret word is KIWI. Reply ok." and wait. Create a side chat; send "What is the secret word? Run `ls`." Expected: a Bash call and KIWI; P's transcript has no trace of the question.
- [ ] **Step 3:** Create a fork; send "Run `ls` and tell me the secret word." Expected: a Bash call, KIWI, listed top-level as "Fork: <P's title>", its transcript starting with P's KIWI turn.
- [ ] **Step 4 (Review Focus 3):** Send P "Run `sleep 30` with Bash, then say done." While it runs, create a side chat with no `parent_at`. Expected: it answers and P's turn finishes with "done".
- [ ] **Step 5 (Review Focus 1, 2):** Create a side chat of a never-prompted session. Expected: the refusal. `restart_host`, then ask the Step 2 side chat "what did I ask you before?". Expected: it names its own question.
- [ ] **Step 6 (Review Focus 4):** Delete P. Expected: P and its side chats are gone (`query_sessions` with `parent` returns nothing) and the Step 3 fork remains.
- [ ] **Step 7 (Review Focus 5):** On a session created before markers shipped, create a fork. Expected: it answers about that session's conversation.

### Task 8: Verify in the app and close out

- [ ] **Step 1:** `scripts/install-app.sh dev`; drive it through the devtools socket (AGENTS.md:65). "Side chat from here" on a reply: it opens in the right panel and is not in the left sidebar. "Fork" in a session row's context menu and "Fork from here" on a reply: each opens in the main pane and is listed in the left sidebar. Same flows on the iPhone layout (narrow window).
- [ ] **Step 2:** Clippy and tests on the workspace (see Global Constraints). Expected: no warnings in this work's files, all pass.
- [ ] **Step 3:** Fill T-019's scenarios with Proof lines and mark it Done.
- [ ] **Step 4:** Ask the owner to publish claude-code-agent 0.17.2, drop the path patch, re-run `scripts/cargo check --workspace`, then commit with `T-019` when the owner asks.
