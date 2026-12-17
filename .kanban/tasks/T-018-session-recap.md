# T-018: Session recap in Details
> When the user comes back to a session that worked while they were away, the Details side tab shows a short recap: the goal, where it stands, the next action
- **priority**: high
- **effort**: M

## Criteria
- [x] Scenario: a recap waits for the user's return
  - Given a session that finished a turn while the user was not looking at it (window unfocused or another session shown) for 3+ minutes
  - When the user opens that session
  - Then the Details side tab shows a recap of under 40 words made by the CLI's `/recap`, with when it was made
  - Proof: 2026-12-17, cove Dev A (working tree) + host from the working tree: session 01MA039QNCK5G0PP763JH73S5Y turn done 18:54:44Z while not shown; Dev A sent `Recap`; log seq 6 `{"t":"recap",…}` at 18:57:49Z; Details showed "Recap · just now" with that text (screenshot /tmp/recap-real.png)
- [x] Scenario: the recap is not a chat message
  - Given a recap was made
  - When the user reads the conversation
  - Then no recap prompt or reply appears in it, and the session's status never showed Running for it
  - Proof: same run: the log has no status_changed or text event between seq 5 (idle, 18:54:44) and the recap (seq 6); the conversation in Dev A shows only the prompt and the answer
- [x] Scenario: an older recap stays, marked
  - Given a session with a recap
  - When a new prompt is sent to it
  - Then Details keeps the recap, dimmed, labeled "Recap · <age> ago · before the last prompt", until a newer recap replaces it
  - Proof: 2026-12-17, cove Dev A reinstalled from the working tree: session 01MA039QNCK5G0PP763JH73S5Y after a second prompt shows "Recap · 4m ago · before the last prompt" with the text muted (screenshot /tmp/recap-stale.png)
- [ ] Scenario: no new work, no new recap
  - Given a session whose recap is newer than its last turn
  - When the user leaves and comes back again
  - Then no new recap request is made
  - Proof:
- [ ] Scenario: the owner asks for a recap
  - Given an idle session that finished a turn, with or without a running CLI
  - When the user presses the ↻ button next to "Recap" in Details
  - Then the button spins and the label reads "Recap · making a new one…"; then a new recap replaces the old text, with the CLI started first if none ran
  - Proof:

## Next
Prove "no new work, no new recap": leave and come back to the same session without a new turn; the log must get no second recap (`Actor::start_recap` returns early when the last turn already has one). Code: `Request::Recap` (cove-proto msg.rs), `Actor::start_recap`/`on_recap_event` (cove-host session.rs), `recap_if_still_away` in `status_changed` (cove app.rs), the Recap field in session_details.rs.

Evidence for the CLI behavior: capture of Claude Code 2.1.348 (run1 seq 3, run2 seq 13): `/recap` over the SDK returns one assistant message with model `<synthetic>` then a result.
