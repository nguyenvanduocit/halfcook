# T-013: File attachments
> Prompts and agent messages carry any file; the host stores it and Claude reads it by path.
- **priority**: high
- **effort**: M

Spec: docs/superpowers/specs/2026-12-16-self-improve-design.md · Plan: docs/superpowers/plans/2026-12-16-self-improve.md (Tasks 1-3)

## Criteria
- [x] Scenario: a prompt with a file reaches Claude as a path
  - Given a session on a host built from this change
  - When a prompt is sent with the file `report.txt` containing "hello"
  - Then the file is stored under the session's `files/` folder and Claude's message ends with `Attached files:` and that path
  - Proof: test prompt_with_files_stores_them_and_names_them_to_claude PASS (ad6180e, 2026-12-16)
- [x] Scenario: send attaches files across hosts
  - Given sessions on two hosts
  - When one calls `mcp__cove__send` with `files: [<path>]`
  - Then the receiver's prompt lists the stored copy with the same bytes
  - Proof: test send_with_files_reaches_the_other_host PASS (dc95b5c); real host: mcp send with Cargo.toml → agent replied "[workspace]" (2026-12-16)
- [x] Scenario: the app attaches, shows and saves files
  - Given the dev app connected to an updated host
  - When the user attaches `Cargo.toml` through the chooser and sends
  - Then the bubble shows a file chip, and the agent can read the file
  - Proof: cove Dev A devtools screenshot shows the `Cargo.toml 1.5 KB` chip under the message and the reply `[workspace]` (a30f262, 2026-12-16). Not driven: the macOS chooser and save dialogs (osascript, need a person).

- **completed**: 2026-12-16

## Next
Done.
