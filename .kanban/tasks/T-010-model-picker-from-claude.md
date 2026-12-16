# T-010: Model picker lists what each host's Claude Code offers
> The composer's model picker shows the models a host's Claude Code reports, the models its settings.json names and custom IDs; effort follows the model.
- **priority**: high
- **effort**: M
- **verify**: cove Dev on this Mac: start a session, then open the model picker and Custom model…

## Criteria
- [ ] Scenario: Models come from the host's Claude Code
  - Given a host whose Claude Code listed its models (at host start, at a session start, or on a scan)
  - When the model picker opens on that host
  - Then it lists the current models by name (Opus 5.5, Fable 5.2, Sonnet 5.5, Haiku 5.5) under Claude, older versions under Older, and the trigger names the selected model
- [x] Scenario: settings.json models appear
  - Given `~/.claude/settings.json` on the host sets `model` or `env.ANTHROPIC_MODEL` / `ANTHROPIC_DEFAULT_*_MODEL`
  - When the picker opens
  - Then each such ID is listed in the picker
  - Proof: 2026-12-16, live dev.cove.host (pid 54241) answered list_projects with `opus[1m]` "From settings.json model", the value in this Mac's settings.json.
- [x] Scenario: The host's model list can be re-scanned
  - Given Settings → a host
  - When the user presses the re-scan button next to Models
  - Then the row reads "Checking…", then "{count} · Checked just now"
  - Proof: 2026-12-16, headless cove against the live dev.cove.host (pid 79319): "14 · Checked 1m ago" from the startup probe → click #scan-models → "14 · Checking…" → "14 · Checked just now".
- [ ] Scenario: A custom model is used once or saved
  - Given the picker open
  - When the user picks "Custom model…", types an ID and chooses Use once, or Save on this host
  - Then the session switches to that ID; a saved ID is listed on every pane of that host after a restart, and can be removed
- [ ] Scenario: Effort follows the model
  - Given a model whose Claude entry lists only some effort levels
  - When it is picked
  - Then the effort picker offers only those levels plus Default

## Next
Implemented. Checked so far (2026-12-16): the parser on Claude Code 2.1.337's real initialize answer gave Default (Opus 5.5), Opus 5.5, Fable 5.2, Sonnet 5.5, Haiku 5.5 with their efforts; the live host saved, trimmed, deduplicated and removed ids in state.json; headless renders showed the picker and the Custom model dialog. Left: in cove Dev, start a session so the host keeps Claude's list, then check the picker, a custom id, and the effort list.
