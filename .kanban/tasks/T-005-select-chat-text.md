# T-005: Select chat text
> Drag to select part of a message and copy the selected text.
- **priority**: high
- **effort**: M

## Criteria
- [ ] Scenario: Copy a selection
  - Given a sent prompt and an assistant reply
  - When the reader drags across part of either message and presses Cmd+C
  - Then the selected text is highlighted and only that text is copied

## Next
Check drag selection in the headless transcript.
