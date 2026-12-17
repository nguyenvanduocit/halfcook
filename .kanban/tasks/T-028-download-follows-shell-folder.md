# T-028: Download of a relative path follows the shell's current folder
> Right-click → Download on a relative path resolves it against the folder the terminal started in, so after `cd` in zsh (which sends no OSC 7) the download fails.

- **priority**: medium
- **effort**: S

## Criteria
- [ ] Scenario: Relative path after cd
  - Given a zsh terminal on a macOS host that ran `cd sub` and printed `ls` output with `file.txt`
  - When the user right-clicks `file.txt` and picks Download
  - Then `~/Downloads/file.txt` holds the file from `sub/`
- [ ] Scenario: Any shell, no shell integration
  - Given bash, fish or zsh with no OSC 7 setup
  - Then the same works on macOS and Linux
- [ ] Scenario: Windows uses the start folder
  - Given a cmd.exe terminal on a Windows host that ran `cd sub`
  - When the user downloads a relative path
  - Then it resolves against the folder the terminal started in, as today

## Notes
- Approach (owner plan, 2026-12-17): the host reads the cwd of the terminal's foreground process, found with the existing `tcgetpgrp` on the PTY master.
  - macOS: `proc_pidinfo` PROC_PIDVNODEPATHINFO through a safe crate such as `libproc`; `lsof -a -p <pid> -d cwd` if no crate builds under `#![forbid(unsafe_code)]` in our crate.
  - Linux: read the `/proc/<pid>/cwd` link.
- Unverified (MEDIUM): `libproc` builds and passes the repo's lints.
- The spec (`docs/superpowers/specs/2026-12-17-terminal-design.md:105`) says folder = last OSC 7, else start folder; update it to put the foreground process cwd first.
