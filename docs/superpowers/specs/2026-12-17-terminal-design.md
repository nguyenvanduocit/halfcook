# Terminal on the host — design

Date: 2026-12-17. Research behind it: [docs/terminal-research.md](../../terminal-research.md). Mockup:
`mock_terminal` in `crates/cove/src/terminal_page.rs`.

## Intent

Sometimes the user wants to run a command themselves. cove is host-centric: Claude Code runs on the host, in the
project's folder, so the useful shell is a shell on the host, in that folder, reachable from the Mac and from the
iPhone. A terminal has no link to any chat session. It is a peer of a session: it lives under a project, opens as its own
page like a session does, and keeps running on the host while no app looks at it.

The owner wants the final version built now, not a first cut: the terminal must already behave like a real one
(vim, htop, colors, resize), come back exactly as it was, survive a cove-host restart, and stay light on the host.

## Goals

1. From a project in the sidebar, open a terminal: a login shell on the project's host, in the project's folder.
2. The terminal is a page of its own, shaped like a session's page: a top row, the terminal, and the right-hand icon bar
   with a side panel (Details, Processes, Ports).
3. Full-screen programs work (vim, htop, less, tmux): colors, cursor, alternate screen, mouse reporting, bracketed paste,
   resize.
4. The shell keeps running while no app is attached. Opening it again, from any app, shows the current screen and
   scrollback exactly, then the live output.
5. The Mac and the iPhone can have the same terminal open at once; a slow or lost connection on one never slows the
   other.
6. The shell survives a cove-host restart (update, `restart_host`) on macOS and Linux.
7. An idle terminal costs the host little memory: its screen goes to disk until it has output or an app attaches.
8. The side panel shows the processes running in the terminal and the TCP ports they listen on, and the folder the
   shell is in.
9. Dropping a file on the terminal uploads it to the host and types its path; a file on the host can be downloaded.
10. Terminals work on Windows hosts too (ConPTY).
11. On the iPhone the terminal page has a key bar over the keyboard (esc, tab, ctrl, arrows, `|`, `~`, `/`).

## Non-goals (this version)

- Command blocks (OSC 133), search across history, an iPhone block view.
- Anything about the commands Claude runs: no read-only view of agent commands, no `run_in_terminal` tool for agents.
- Restoring terminals after a machine reboot or a cove-host crash (Rex-style restore with resume rules). A crash ends
  the shells; their rows show as ended.
- Sharing a terminal with other users; a terminal that is not under a project.

## Anti-goals (failures even if it works)

- Replacing or wrapping the shell's line editor (Warp's most-voted complaints come from that, see research).
- Garbled screens after reattach (zedra's cut byte backlog).
- A program getting two answers to one terminal query (host and app both answering).
- `unsafe` in cove's crates, or a PTY layer that hides errors.
- Chat and terminal sharing state: closing or archiving a session does nothing to terminals, and the other way round.

## Constraints

- Rust; `unsafe_code = "forbid"` in every cove crate (`Cargo.toml:25`). Dependencies may contain unsafe.
- Transport stays WebSocket over tailscale-rs; control messages stay JSON (memory: transport decision). Terminal data
  goes in binary WebSocket frames on the same connection.
- The app's UI is shadcn-rs; a missing capability (a terminal grid) is built in shadcn-rs, not worked around in cove.
- One cove crate for desktop and iPhone; layout by size.
- Any UI change follows the mockup the owner agreed to.

## Approaches considered

How the app sees the right screen when it opens a terminal:

1. **Raw byte backlog, replayed** (zedra). Host stays dumb. A backlog cut at its oldest end starts inside an escape
   sequence or a full-screen redraw: the screen comes back garbled. Rejected.
2. **The host keeps a live screen and sends a snapshot, then the live stream** (paseo, orca, Rex). Correct screen every
   time, small reply. **Chosen.**
3. **The host renders and sends cell grids** (tmux style). Heavy on every redraw, local scrolling and selection need
   round trips; no peer does it. Rejected.

Where the PTY lives so the shell survives a host restart:

1. **A separate worker process owns the PTYs** (paseo). A second process, socket and protocol. Rejected.
2. **Restore instead of survive** (Rex): the shell is lost and re-created. Rejected for restarts (kept as a later idea for
   reboots).
3. **cove-host keeps the PTY fds open across its own `exec`.** It already restarts by `exec` in place
   (`crates/cove-host/src/restart.rs:177-187`); the shells stay its children. **Chosen** for macOS and Linux. Windows
   restarts as a new process (same file), so terminals end there on a restart.

Terminal emulator: `alacritty_terminal` (crates.io, Apache-2.0, unforked) on both sides, as all three peers use one engine
on both sides. Writing our own emulator was rejected (no user-visible gain, years of edge cases).

PTY: our own small layer over `rustix` on Unix (no unsafe in our code: the child is started through cove-host itself,
which calls `setsid` and `TIOCSCTTY` through rustix's safe functions and then `exec`s the shell). On Windows, ConPTY
through a maintained crate.

## Design

### Pieces and where they live

| Piece | Crate | Owns |
|---|---|---|
| Terminal core | new `cove-term` (pure, no I/O) | the `alacritty_terminal` wrapper, snapshot to and from ANSI, key and paste encoding by terminal mode, the binary frame format, size-owner rule, client queue rule |
| Terminal host | `cove-host/src/terminal/` | PTY, child process, reading and writing, fan-out to clients, idle-to-disk, fd hand-over across `exec`, processes, ports, upload and download |
| Protocol | `cove-proto` | terminal ids, requests, pushes; binary frame kinds (defined in `cove-term`, re-used here) |
| Grid widget | `shadcn-rs/crates/gui` | drawing a cell grid on the GPU, cursor, selection, scrolling, IME, focus; no terminal knowledge |
| Port forward | `cove-net` + `cove-host` | a local listener in the app, a tunnel stream per connection over the WebSocket, the host's TCP connect |
| Terminal page | `cove/src/terminal_page.rs` + sidebar | the page, top row, side panel tabs, sidebar rows and the "+" menu, iPhone key bar, file drop |

`cove-term` is the functional core: host and app both use it, and it runs in tests without a PTY or a window.

### Identity and lifetime

- A terminal has a `TerminalId` (ULID), belongs to one project on one host, and has: title (the foreground program, or
  the shell's name), folder (last OSC 7 report, else the folder it started in), status `Running` or
  `Exited { code, at }`, created time.
- It runs until the user closes it or its shell exits. An exited terminal keeps its row (grey, "exited · 12m") and its
  last screen until the user closes it.
- Closing a terminal sends SIGHUP to its process group, then SIGKILL after 3 s if anything is left.
- The host lists a project's terminals with its sessions, so every app sees the same rows.
- Everyone who can connect to a host can see, attach to and type into all of its terminals: the same trust as sessions,
  where any client can already run Claude with full tools on that host (owner's decision, 2026-12-17). There is no owner
  field. A colleague who needs privacy runs their own cove-host.
- Each terminal's record (id, project, title, folder, created, status) is saved when it is created or changes. After a
  cove-host crash the shells are gone: the rows come back as ended, with their last screen only if a snapshot of it was
  already on disk (no periodic snapshot writes; builder's call).
- Deleting a project with running terminals: the existing confirmation lists them and says they will be closed;
  confirming sends them SIGHUP. The `delete_project` tool follows the same rule (builder's call).

### Opening, attaching, catching up

1. `OpenTerminal { project, cols, rows }` starts the shell at the app's measured size (paseo: attaching at the old size
   put the redraw on the wrong rows) and answers with the terminal's info.
2. `AttachTerminal { terminal, cols, rows }` answers with a ticket that opens the terminal's link, a binary stream.
   The host then sends on it: `SnapshotBegin { rows, cols, seq }`, snapshot chunks (screen and scrollback as ANSI, plus
   the mode preamble: alternate screen, cursor keys mode, bracketed paste, mouse modes, scroll region, origin mode,
   title), `SnapshotEnd`, then `Output` frames whose `seq` is above the snapshot's. Output already inside the snapshot
   is never sent twice.
3. Input goes up as `Input` frames (bytes already encoded by `cove-term` from the app's emulator modes), and the app's
   size as `Resize` frames on the same link.
4. `DetachTerminal` stops the stream; closing the page or the connection detaches too.

### Who answers terminal queries

The host's emulator answers every query (cursor position, device attributes, colors) by writing to the PTY, also while
no app is attached. The app's emulator never writes replies.

### Size

A terminal is at most 1000 columns by 500 rows (`cove_term::bound_size`): every size from the wire (`OpenTerminal`,
`AttachTerminal`, a `Resize` frame) is cut to it, so a bad size cannot make the host allocate without limit.
One app owns the size: the one that most recently sent input or attached. Other apps' sizes are kept and applied when
they become the owner. An app tells the host its size with a `Resize` frame on its own terminal link, so two apps of
one Mac are two clients. The host sends every app a `Resize` frame when the size changes, after the output laid out at
the old size; each app's emulator is always the terminal's size, from the snapshot and those frames. An app that is
not the owner shows the terminal at the owner's size, scaled down to fit its box, and with the page around it when its
box is larger. The grid never draws outside its box.
Resize and other screen changes are applied between escape sequences (Rex's "ground mutations" rule).

### Slow clients

Each attached app has a bounded queue of output frames (1 MiB). When it overflows, the host drops that queue and sends
that app a fresh snapshot; other apps are not affected.

### Idle terminals on disk

A terminal with no attached app and no output for 5 minutes is suspended: its screen and scrollback are written to
`<state>/terminals/<id>.snap` (file mode 0600), the emulator is dropped, the PTY stays open and is still read. Output or
an attach loads the snapshot back first. Scrollback is limited to 10 000 lines per terminal.

### Surviving a cove-host restart (macOS, Linux)

Before `exec`, the host stops reading each terminal's PTY, writes its snapshot to disk, records
`{ id, project, hand-over index, child pid, pgid, snapshot path, title, folder, created }` in `restart.json`
(`crates/cove-host/src/restart.rs`) and passes the PTY masters to the program it `exec`s with `SCM_RIGHTS`, after the
Claude Code pipes (`crates/cove-host/src/handover.rs`). After `exec` the new host takes the masters back by index, loads
the snapshots and keeps reading, so output written during the restart reaches the screen; shells see no change. `scripts/install-host.sh` and `cove-host reload` must use this `exec` restart rather than
`launchctl kickstart -k` (`crates/cove-host/src/launchd.rs:97-99`), which kills the process. A crash or an external kill
still ends the shells. This happens when the host setting "Keep terminals running when the host restarts" is on (the
default); off, a restart ends the shells. Every terminal a restart does not keep (a shell that already ended, one the restart ends, and every
terminal on Windows) has its last screen written to `<id>.snap` before the `exec`, so it comes back ended with that
screen. An ended terminal's `.snap` stays on disk after it is loaded: its screen never changes again.

### Side panel

The terminal page reuses the session page's icon bar and side panel (`crates/cove/src/side_tabs.rs`) with its own tabs:

- **Details**: host, folder (live), shell, started, status and size.
- **Processes**: the process tree under the shell (reusing `procscan`), with kill on a right click (`KillTerminalProcess`: only a process under the shell; the shell itself ends by closing the terminal).
- **Ports**: TCP ports that those processes listen on, with the process and address. A click forwards the port through
  cove (owner's decision): the app opens a listener on `127.0.0.1` on the Mac (the same port number when free, else
  another), tunnels each connection over cove's connection to the host's port, and opens `http://localhost:<port>` in
  the browser. Like Rex's `rex forward`. The forward stays while the terminal page or the Ports tab says so, and the tab
  lists active forwards with a stop button. On the iPhone the tab lists the ports without opening them, until the app has
  an in-app browser.

### Files

- Upload is drop or paste. Files dropped on the terminal page, or pasted with Cmd+V when the clipboard holds files or
  an image, upload in one `UploadToTerminal` request; plain text pastes as text. On the iPhone, paste is the way in.
- An upload is a chat attachment: the same `FileInput`, the same `MAX_FILES` and `FILE_BUDGET` checked in the app as
  the composer checks them, with the composer's words. The host stores the files as it stores a session's
  (`FileStore`): `<state>/terminals/<id>/files/<hash>/<name>`, under the one name sanitiser (`files::safe_name`, safe on
  Windows). It then pastes their shell-quoted paths at the prompt, each followed by a space
  (as Terminal.app does), so the next word starts clear of the last path. The folder goes with the terminal.
- Download is a right-click on a path in the grid: the menu takes the selection, else the word under the pointer (split
  on whitespace, without quotes around it or a trailing `:` or `,`), and shows "Download <name>" only when there is one.
  The host resolves a relative path against the terminal's folder. The file saves to `~/Downloads/<name>`, as
  `<name> (2)`, `(3)`… when the name is taken, and a toast offers Reveal in Finder. No path field, no save dialog. Mac
  only for now.

### The grid widget (shadcn-rs)

A general widget, not tied to terminals: draws a grid of cells (glyph, foreground, background, bold, italic, underline,
inverse, wide), a cursor (block, bar, underline, blinking), a selection, and a scroll position, from a model the caller
updates by rows. Glyphs come from the existing text rasterizer and atlas, cell backgrounds are instanced quads.
Gives key events, text input (with IME), mouse events in cell coordinates, and scroll events to the caller. Fallback
fonts for glyphs Geist Mono lacks (box drawing, Nerd Font icons, emoji at two cells).

Requirement: redrawing a full 200×50 grid with a different color on every cell fits in one 120 Hz frame (8.3 ms) on the
MacBook, measured with the gui profiler.

### The app

- Sidebar: one "+" on the project row opens a menu, "New session" and "New terminal". Terminal rows list under the
  project's sessions: terminal icon (green while running, grey when ended), title in monospace, folder muted.
- Page: top row with the icon, title, folder and host, and a close button. The grid fills the page. The right icon bar
  opens Details, Processes, Ports.
- iPhone: one page at a time like a session; a back button; the key bar over the keyboard; ctrl latches for the next
  key.
- Copy and paste: Cmd+C copies a selection, Cmd+V pastes (bracketed when the program asked for it). Ctrl+C is sent to
  the shell.

## Acceptance (observable)

1. Open a terminal from the "+" menu on a project: a shell prompt in the project's folder on its host within 1 s on a
   LAN.
2. `ls --color`, `git status`, `htop`, `vim` look and behave as in Terminal.app; resizing the window reflows the shell.
3. Run `top`, switch to a chat, come back: the screen is exactly as it was and keeps updating.
4. Open the same terminal on the Mac and the iPhone; type on the iPhone; the Mac keeps working, and the shell's size
   follows the iPhone until the Mac types again.
5. `cat` a 50 MB file on a throttled iPhone connection: the Mac's view stays live.
6. `top` running; run `scripts/install-host.sh`: after the host is back, `top` is still running in the same terminal.
7. Leave 20 idle terminals for 5 minutes: host memory for them drops to their PTYs; opening one shows its screen.
8. Start `python -m http.server 8123` in the terminal: Ports shows 8123 with its process; clicking it opens the
   directory listing in the Mac's browser through the forward.
9. Drop or paste a file on the terminal: its path on the host appears at the prompt and `ls -l` of it shows the right
   size. Right-click a path that `ls` printed, Download: it is in `~/Downloads`.
10. On a Windows host: open a terminal, run `dir`, resize, close.
11. `printf '\e[6n'` gets exactly one cursor-position answer, with and without an app attached.
12. The grid widget meets its frame-time requirement.

## Left to the builder

- The exact binary frame header layout and stream ids (kept in `cove-term`, documented there).
- How the snapshot preamble covers alacritty's modes; test it with vim, htop, less and a mouse-reporting program.
- The ConPTY crate on Windows.
- How ports are found per OS (macOS libproc or `lsof`, Linux `/proc/net/tcp*`, Windows `GetExtendedTcpTable`).
- Whether emoji widths in upstream `alacritty_terminal` match the font (research: `ranma-alacritty-terminal` patches
  VS16); fix upstream or patch if not.
