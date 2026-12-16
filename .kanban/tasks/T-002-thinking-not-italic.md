# T-002: Thinking block renders upright, not italic
> The Thinking fold's label and body render in italic; long thinking paragraphs in italic are hard to read. Render them upright, keep the muted color as the "this is thinking" cue.

- **priority**: low
- **effort**: XS

## Criteria
- [ ] Scenario: Show an upright label
  - Given a session with a Thinking fold
  - When the fold is collapsed
  - Then its label is upright and muted
- [ ] Scenario: Keep long paragraphs readable
  - Given a multi-paragraph Thinking block in the running app
  - When the user expands the fold
  - Then the label and body are upright and muted, with 13px body text

## Notes
- Current look:

  ![Thinking in italic](assets/T-002-thinking-italic.png)
- Code: `crates/cove/src/items.rs:162` (label `.italic(true)`) and `items.rs:163` (body `.italic(true)`) — drop both.
- `Item::Truncated` at `items.rs:179` is also italic; it is a one-line notice, out of scope unless the user wants consistency.

## Next
Render a headless mockup with a multi-paragraph Thinking block for approval before editing items.rs. Keep the truncation notice unchanged.
