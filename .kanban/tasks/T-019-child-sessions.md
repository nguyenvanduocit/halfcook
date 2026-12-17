# T-019: Child sessions: fork and side chat
> From any session, open forks and side chats as child sessions in its right panel, several at once, also over MCP.
- **priority**: high
- **effort**: L

Spec: docs/superpowers/specs/2026-12-17-child-sessions-design.md · Plan: docs/superpowers/plans/2026-12-17-child-sessions.md

## Criteria
- [ ] Scenario: a side chat answers from the parent's context
  - Given a session told "The secret word is KIWI"
  - When a side chat is created from it and asked "What is the secret word? Run `ls`."
  - Then it answers KIWI, and the parent's transcript has no trace of the question
- [ ] Scenario: a fork has tools
  - Given the same session
  - When a fork is created and asked to run `ls` and say the secret word
  - Then a Bash call runs and the answer is KIWI
- [ ] Scenario: a side chat opened mid-turn
  - Given the parent is running `sleep 30`
  - When a side chat is created without a fork point
  - Then it answers while the parent's turn goes on and finishes
- [ ] Scenario: a session with no conversation cannot be forked
  - Given a session never prompted
  - When a child is created from it
  - Then the host refuses with "this session has no conversation to fork yet"
- [ ] Scenario: a child resumes its own conversation after a restart
  - Given a side chat that answered once
  - When the host restarts and the side chat is asked "what did I ask you before?"
  - Then it names its own earlier question
- [ ] Scenario: children go with their parent; a moved fork stays
  - Given a parent with a running side chat and a fork moved to the sidebar
  - When the parent is deleted
  - Then the side chat is gone and the moved fork remains top-level, its transcript starting with the parent's turns
- [ ] Scenario: children live in the right panel
  - Given a session open in the app
  - When the user presses ⌘; and asks a question, and opens a fork from a reply's "Fork from here"
  - Then both open as right-panel tabs, neither shows in the left sidebar, and "Move to sidebar" puts the fork there

## Next
