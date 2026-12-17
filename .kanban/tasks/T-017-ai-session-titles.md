# T-017: AI session titles
> A new session gets a short name from Claude Code's own title generator, not the first 60 characters of its prompt
- **priority**: high
- **effort**: S

## Criteria
- [x] Scenario: the first prompt names the session
  - Given a new session whose title the user never set
  - When its first prompt is sent
  - Then the title shows the first line at once, and within seconds becomes the noun phrase the CLI's `generate_session_title` control request returns (Haiku, Claude Code's naming prompt), in every client's session list
  - Proof: 2026-12-17, host built from the working tree (cove-5d install, 01:37): session 01MA0387W90ZVC9SENFE8XJMJ1, first prompt "Test session for T-017/T-018, made by cove-40. Read crates/cove-proto/src/codec.rs and tell me…" → `status` title "Auto_title in codec.rs", title_source auto
- [ ] Scenario: a title the user set stays
  - Given a session the user renamed before the generated title arrives
  - When the generated title arrives
  - Then the user's title stays
  - Proof:
- [ ] Scenario: no title, no harm
  - Given the CLI refuses or fails `generate_session_title`
  - When the first prompt is sent
  - Then the first-line title stays and the turn runs as before
  - Proof:

## Next
Prove the other two scenarios (rename before the title arrives; a CLI that refuses). The code: `Actor::generate_title` in crates/cove-host/src/session.rs calls `Session::control({"subtype":"generate_session_title","description":<first prompt>,"persist":false})` from `Actor::start_turn` in crates/cove-host/src/session.rs and store the result with `Store::set_auto_title`.

Evidence for the CLI behavior: capture of Claude Code 2.1.348 (run1 seq 5/6).
