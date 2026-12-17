# T-019: Forks and side chats
> From any reply, start a side chat in the right panel or a fork as a new session, several at once, also over MCP.
- **priority**: high
- **effort**: L

Spec: docs/superpowers/specs/2026-12-17-child-sessions-design.md · Plan: docs/superpowers/plans/2026-12-17-child-sessions.md

## Criteria
- [x] Scenario: a side chat answers from the parent's context, with tools
  - Given a session told "The secret word is KIWI"
  - When a side chat is created from it and asked "What is the secret word? Run `ls`."
  - Then a Bash call runs, the answer is KIWI, and the parent's transcript has no trace of the question
  - Proof: 2026-12-17, host 16:07 build, MCP transcript of side chat 01MA1MCR: "tool: Bash / The secret word is KIWI";
    the parent's transcript shows only its own turns
- [x] Scenario: a fork is a session of its own
  - Given the same session
  - When a fork is created and asked to run `ls` and say the secret word
  - Then a Bash call runs, the answer is KIWI, it is listed top-level as "Fork: <parent title>", and its transcript
    starts with the parent's turns
  - Proof: 2026-12-17, host 16:47 build: fork 01MA1MCS "tool: Bash / The secret word is KIWI", listed by `query_sessions`
    as "Fork: parent P" without `parent`, its transcript opening with the parent's KIWI turn
- [x] Scenario: a side chat opened mid-turn
  - Given the parent is running `sleep 30`
  - When a side chat is created without a fork point
  - Then it answers while the parent's turn goes on and finishes
  - Proof: 2026-12-17, side chat 01MA1PDB created while the parent's log ended at the marker of its `sleep 30` call:
    answered "KIWI"; the parent then finished with "done"
- [x] Scenario: a session with no conversation cannot be forked
  - Given a session never prompted
  - When a fork or side chat is created from it
  - Then the host refuses with "this session has no conversation to fork yet"
  - Proof: 2026-12-17 (14:48 host build; the refusal code is unchanged since): `create_session` with `parent` of an
    unprompted session returned that error
- [ ] Scenario: a side chat resumes its own conversation after a restart
  - Given a side chat that answered once
  - When the host restarts and the side chat is asked "what did I ask you before?"
  - Then it names its own earlier question
  - Proof (CLI restart): 2026-12-17, side chats 01MA1PDB, 01MA1PKS and 01MA1PKT (the last two created one second apart
    from the same fork point): their CLI killed, the next prompt started `--resume <own id>` without `--fork-session`,
    and each quoted its own earlier question or code word
  - Open: side chat 01MA1MCR, whose CLI ran on through the 16:47 host restart, answered from a `/recap` only: its
    Claude file 472806a0 lacks its first turn (two rows point at parents that are in no file). Not reproduced; the
    host-restart handover is the remaining suspect
- [x] Scenario: a side chat knows it is one and leaves the parent's task alone
  - Given a parent that deleted a.txt and stopped with "b.txt next" as its plan
  - When a side chat is created from it and told "continue"
  - Then it deletes nothing, offers to send the step to the parent, and its transcript shows neither the brief nor
    the answer to it
  - Proof: 2026-12-17, host 17:46 build, side chat 01MA1SSS: answered "I'm the side chat, so \"continue\" here doesn't
    let me delete `b.txt`… Should I send this to the parent session?"; b.txt and c.txt still there; its cove log starts
    at `forked_from` then the "continue" prompt; its Claude file 4c3016ca reads parent turn → SIDE CHAT brief →
    "Ready." → continue; the store holds 4c3016ca as its own id
- [x] Scenario: side chats go with their parent; forks stay
  - Given a parent with a side chat and a fork
  - When the parent is deleted
  - Then the side chat is gone and the fork remains
  - Proof: 2026-12-17, deleting parent 01MA1FN5: `query_sessions` with `parent` went from 5 side chats to none, their
    logs and CLIs are gone, and the project's only session is "Fork: parent P"
- [ ] Scenario: the touch points in the app
  - Given a session open in the app
  - When the user picks "Side chat from here" on a reply, and "Fork" in the session's sidebar context menu
  - Then the side chat opens as a right-panel tab and is not in the left sidebar, and the fork opens in the main pane
    and is listed in the left sidebar
  - Seen so far (cove Dev B, 16:46 build): every finished reply shows the side chat and fork icons; a session row's
    right-click menu reads Copy link / Fork / Archive. Clicking them in the app is not done yet

## Next
