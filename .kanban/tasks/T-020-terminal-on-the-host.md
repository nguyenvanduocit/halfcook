# T-020: Terminal on the host
> A login shell on the host, opened from a project, shown as its own page; comes back exactly as it was and survives a cove-host restart
- **priority**: high
- **effort**: L
- **verify**: on the iPhone app against an updated host: open one terminal on the Mac and the iPhone, type on the iPhone and check the shell's size follows it until the Mac types (acceptance 4); `cat` a 50 MB file with the iPhone on a throttled link and check the Mac's view stays live (acceptance 5). On a Linux host: `vim` open, `cove-host reload`, vim still there and takes keys.

Spec: `docs/superpowers/specs/2026-12-17-terminal-design.md`. Plan: `docs/superpowers/plans/2026-12-17-terminal.md`. Research: `docs/terminal-research.md`.
Evidence: `.superpowers/sdd/2026-12-17-terminal/task-10-evidence/` (the "ev/" below). Hosts on f8a4380: this Mac, kiot, Windows desktop.

## Criteria
- [x] Scenario: open a terminal from a project
  - Given a project on a connected host
  - When the user picks "New terminal" in the project's "+" menu
  - Then a page shows a shell prompt in the project's folder on that host within 1 s on a LAN, and a terminal row appears under the project's sessions
  - Proof: 2026-12-17, f8a4380, cove Dev B → kiot over the tailnet: prompt `firegroup@Mac t10-scratch %` and the zsh row in the screenshot taken 1.1 s after the click (ev/a1-open-1s.png); Windows cmd.exe in its folder (ev/10-win-open.png)
- [x] Scenario: the screen comes back exactly
  - Given `top` running in a terminal
  - When the user switches to a chat and back, or opens the same terminal on another app
  - Then the screen is the same as before and keeps updating
  - Proof: 2026-12-17, kiot: top (pid 99354) at 23:10:42, switched to a chat (ev/a3-chat.png), back at 23:11:03 with the same layout and new numbers (ev/a3-top-before.png, ev/a3-top-back.png)
- [x] Scenario: the shell survives a host restart
  - Given `vim` open at line 5 in a terminal
  - When `scripts/install-host.sh` replaces and restarts cove-host
  - Then the page shows vim at line 5 and it still takes keys
  - Proof: 2026-12-17, kiot (`cove-host reload`, the step install-host.sh ends with): vim pid 1458 and top pid 99354 alive after, log "claude and the shells keep running across the restart sessions=1 terminals=2", vim cursor line 5 before and after, `jj` moved it to line 7; top kept updating in the app at 23:14:55 (ev/a6-kiot-before.txt, ev/a6-kiot-after.txt, ev/a6-top-after-restart.png)
- [ ] Scenario: a slow app does not slow the others
  - Given the same terminal open on the Mac and on a throttled iPhone
  - When `cat` prints a 50 MB file
  - Then the Mac's view stays live
  - Proof:
- [x] Scenario: ports are reachable from the Mac
  - Given `python3 -m http.server 8123` running in a terminal
  - When the user clicks 8123 in the Ports tab
  - Then the Mac's browser shows the directory listing through cove's forward
  - Proof: 2026-12-17, kiot: Ports lists "8123 :: · Python (10386)" (ev/a8-ports.png); the click opened the browser and added "Forwarded 8123 → http://localhost:8123", the server logged the GET (ev/a8-forwarding.png); `curl 127.0.0.1:8123` on the Mac returned "Directory listing for /" (ev/a8-forward-curl.html)
- [x] Scenario: one answer per terminal query
  - Given a terminal with and without an app attached
  - When a program runs `printf '\e[6n'`
  - Then it receives exactly one cursor-position answer
  - Proof: 2026-12-17, kiot, a raw-mode script that sends ESC[6n and counts replies for 1.8 s: "DSR answers: 1" with no app (agent terminal_screen) and "DSR answers: 1" with cove Dev B attached (ev/a11-dsr-attached.png)

## Proof (spec acceptance 1–12, 2026-12-17, hosts on f8a4380)
1. PASS: see the first scenario.
2. PASS (htop not installed on kiot): `git status --short` and `ls --color=always -la` in colour (ev/a2-ls-git.png), vim on the alternate screen (ev/a2-vim.png); hiding the Details panel took Windows from 118 to 82 columns in `mode con` (ev/10-win-resize.png).
3. PASS: see the second scenario.
4. UNVERIFIED: needs the iPhone app; see **verify**.
5. UNVERIFIED: needs a throttled iPhone; see **verify**.
6. PASS on kiot: see the third scenario. Mac update with `scripts/install-host.sh` kept its 3 running Claude sessions (ev/mac-before.txt, ev/mac-after.txt). Linux UNVERIFIED: no Linux host.
7. PARTIAL: 20 agent terminals idle 5 min on kiot: 21 screens moved to `.snap` files and one reopened with its last lines `2999 3000 idle-7` (ev/a7-suspended-screen.txt). Resident memory stayed 287 MB, and stayed there after all 20 closed too, so RSS does not show what the allocator freed; the drop is not measured.
8. PASS: see the ports scenario.
9. PASS: a dropped `my upload file.bin` (12345 bytes) appeared at the prompt quoted, `ls -l` shows 12345 on kiot and `dir` shows 12,345 on Windows (ev/a9-drop-ls.png, ev/10-win-upload.png); right-click `dl-test.txt`, "Download dl-test.txt" saved `~/Downloads/dl-test.txt` with its content (ev/a9-downloaded.png). Pasting files was not run (the clipboard stays untouched).
10. PASS on Windows (desktop-vseeq86): ConPTY cmd.exe opens, `dir` lists, 118→82 columns follow the page, an upload named with spaces lands and `dir` shows its size, `exit` shows "Exited with code 0" with a grey icon, close removed the record and the host logged `terminal closed … by="cove-duocnvs-macbook-air-dev-b" why="a close request"` (ev/10-win-*.png, ev/10-win-close-log.txt).
11. PASS: see the last scenario.
12. PASS: Task 8 measured a full 200×50 redraw at a 4.2–4.7 ms median on a quiet machine (shadcn-rs ADR-0057). Re-run today at load 12–15: median 6.4 ms, 10 of 20 frames under 8.3 ms (`cargo test --release -p gui --test grid_cells`).

Also: a kiot terminal opened from this Mac's app ran `ls -la`, came back the same after a detach and reattach, and closed (ev/kiot-*.png, ev/kiot-close-log.txt). A 1 MB paste (10 000 lines, agent terminal_input) into `cat > big2.txt` with echo on, cove Dev B attached: the file had 1 000 000 bytes within 5 s and typing after it answered at once (ev/paste-1mb-after.png). No zombie shells under cove-host on kiot or this Mac after each restart.

## Notes
- Downloading a relative path fails in zsh after a `cd`: zsh does not report its folder (no OSC 7), so the host resolves the name in the folder the shell started in. Right-click `inner.txt` after `cd src` gave "cannot download inner.txt: No such file or directory" (ev/zsh-relative-download.png). fish reports its folder; an absolute path works in every shell.
- The host logs each terminal it closes with the caller and the reason: `terminal closed … by=<caller> why="a close request" | "its project was deleted"`, `the terminal's shell exited … code=…`, a restart that does not keep terminals logs each one, and an agent's close_terminal logs `an agent closes a terminal … agent=<address>` (ev/mac-close-log.txt).

## Next
On an iPhone and a Linux host, run the checks in **verify**; then move the card to Done.
