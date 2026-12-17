# T-029: The host reports terminal memory, so idle suspend can be shown
> T-020 acceptance 7 (idle terminals leave memory) stayed partial: idle screens went to disk and came back, but the host's RSS did not drop, because freed memory is not returned to the OS.

- **priority**: medium
- **effort**: S

## Criteria
- [ ] Scenario: Status counts terminals in memory and on disk
  - Given a host with 20 terminals, 15 of them idle past the suspend time
  - When an agent or the app asks the host's status
  - Then it reports terminals in memory, terminals on disk, and the bytes their screens hold in memory
- [ ] Scenario: Suspend lowers the count
  - When idle terminals are written to disk
  - Then the in-memory bytes drop by their screens' size, and rise again when one is opened
- [ ] Scenario: T-020 acceptance 7 is shown
  - Given 20 terminals open on an updated host
  - When they go idle past the suspend time
  - Then the in-memory bytes in status fall to about zero for them, recorded as proof on T-020

## Notes
- Counter, not a heap probe: a probe pauses a live host.
- Suspend code: `crates/cove-host/src/terminal/suspend.rs`, registry `crates/cove-host/src/terminal/registry.rs`.
