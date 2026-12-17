# Terminal research: how peers run a shell on a host and show it in an app

Input for the cove terminal design (a shell on the host, opened from a project in the sidebar, unrelated to chat).
Peers read: paseo, zedra, orca (source in `docs/references/`), Rex (closed source, installed app 1.0.1, server build
2420: read from `rex --help`, `rex api list`, `rex api describe`, and the symbol names in the server binary), Warp
(public material, see its section).

## The questions every peer answers

1. Who owns the PTY, and does it outlive the program that serves the app?
2. How does an app that opens a terminal see the right screen (catch-up)?
3. What does the host understand about what runs in the shell?

## paseo (Node daemon, xterm.js)

- The host keeps a live screen: the daemon runs `@xterm/headless` on every PTY
  (`docs/references/paseo/packages/server/src/terminal/headless-terminal.ts:18`).
- Opening a terminal sends a snapshot serialized as ANSI (screen + scrollback) in 64 KiB chunks (begin/data/end), then
  the live stream; live output carries a revision and anything already in the snapshot is dropped
  (`terminal-replay.ts:24-38`, `terminal-session-controller.ts:1162-1185`). A JSON snapshot was tried and dropped for
  ANSI (`docs/protocol-compatibility.md:58-71`).
- The app attaches at its measured size; before that the snapshot arrived at the old size and the shell's redraw landed
  on the wrong rows (`docs/terminal-rendering.md`, "The view reports ready…").
- Host and app use one character-width table, or the cursor drifts after a snapshot (`docs/terminal-rendering.md`,
  "Character widths").
- PTYs live in a detached worker process so a daemon restart or crash does not end them
  (`terminal-worker-process.ts:34-40`).

## zedra (Rust host, GPUI app)

- `portable-pty` on the host (`docs/references/zedra/crates/zedra-host/src/pty.rs:1-60`), `alacritty_terminal` in the
  app (`crates/zedra-terminal`).
- Catch-up is a raw byte backlog per terminal, at most 50 000 read chunks or 8 MiB
  (`crates/zedra-host/src/session_registry.rs:452-466`). A cut backlog can start inside an escape sequence or a
  full-screen redraw.

## orca

- Restores a terminal by replaying a serialized checkpoint (scrollback ANSI, mode preamble, screen ANSI, pending escape
  tail) into a headless emulator (`docs/references/orca/src/main/daemon/history/restoration/terminal-checkpoint-serializer.ts:180-216`).

## Rex (Go server, Swift app drawing with Ghostty)

Evidence: `rex api list`, `rex api describe data.connect`, `rex capture --help`, `rex server run --help`, and the package
and function names in the server binary (`superlogical.com/rex/blocks/terminal/internal/{term,mux,…}`).

- **Separate long-lived server.** `rex server run --listen unix://…/server.sock` runs on its own (here since two days),
  the app is only a client. A terminal is one kind of "block" next to others (fs, tunnel, plugins in `--block-dir`).
- **Own PTY and event loop.** No PTY library is linked (no `creack/pty`); the terminal package has its own
  `readPty`, `ptyWriter`, `startReaper` and a kqueue/epoll `poller`. Shells start through
  `/usr/bin/login -flp <user> /bin/bash … exec -a -<shell>`, a real login session (seen in `ps`).
- **Host-side emulator is libghostty-vt** (cgo; `GhosttyTerminal`, `GhosttyGridRef`, … in the binary); the app draws
  with Ghostty's renderer (`swift-ghostty_GhosttyRender.bundle`). Same engine on both sides.
- **The host answers terminal queries itself** (`answerQueryLocked`, `ptyWriter.enqueueReply`), so a program asking
  for the cursor position or colors gets an answer while no app is attached.
- **Control and data are separate connections.** `data.connect` returns a one-time ticket; the app opens a WebSocket to
  `/api/data` with subprotocol `rex.data.terminal.v1` for the byte stream of one terminal.
- **Per-client fan-out with back-pressure.** Each client has its own queue; a slow client is paused, and one that falls
  too far behind is caught up from a fresh snapshot instead of every byte (`pauseOutputLocked`,
  `checkPausedClientsBehindLocked`, `resumeFromSnapshotLocked`).
- **Changes land between escape sequences.** Resize, clear, theme are queued as "ground mutations" and applied when the
  parser is in its ground state (`scheduleGroundMutationsLocked`).
- **One client owns the size.** `resize` applies at once if the caller owns the block or nobody does, otherwise when it
  becomes owner; `size` reports the size each client asked for.
- **Idle terminals leave memory.** An idle terminal is suspended: its screen goes to an encrypted file on disk
  (`sealfile`, `suspendedSnapshot`) and comes back on output or attach. Scrollback is about 64 MiB, compressed.
- **A server restart restores, it does not keep the shell.** No fd passing is in the binary (no `UnixRights` use
  outside the Go runtime). Saved per terminal: folder and environment (`savedstate`), sealed scrollback, and "program
  resume records": a program reports how to start it again with OSC 7577, and known agents have built-in rules
  (`agentharness/known.ResumeRules`, e.g. `claude --resume <id>`), filtered by trust rules.
- **The host understands the shell.** Semantic prompts (`SetSemanticPromptCallback`, OSC 133), the reported folder
  (`pwd`), program status by OSC 7501 (working / blocked), the processes in the terminal, the TCP ports they listen on
  (`portwatch`), clipboard writes, Kitty graphics. `format` returns screen and scrollback as text, HTML or VT.
- **Files.** Dropping a file uploads it to the host and types its path; `download_begin` streams a file back.

## Warp (Rust, own UI framework; client source at github.com/warpdotdev/warp, read at commit `25b59bb`)

- **Shell integration.** The shell reports with hex-encoded JSON in a private DCS `ESC P $ d … ESC \` (OSC `9278;d;`
  under ConPTY): `InitShell`, `Preexec`, `CommandFinished`, `Precmd`, `InputBuffer`, `SSH`, …
  (`app/assets/bundled/bootstrap/zsh_body.sh:17-45`). OSC 133 A/B also wrap PS1 (`:842-849`). A hook is accepted only
  with the registered session ID, so a program cannot fake one (`crates/warp_terminal/src/model/ansi/handler.rs:245`).
  The shell starts with a minimal init line and Warp writes the full bootstrap into the PTY (`pty_controller.rs:~380-425`).
- **Blocks are separate grids.** Each block owns a header grid, an rprompt grid and an output grid
  (`app/src/terminal/model/block.rs:291-296`), frozen once finished (`blockgrid.rs:30-39`). Full-screen programs use a
  separate `alt_screen` beside the block list (`terminal_model.rs:378`). The limit is 50 000 rows per block
  (`settings.rs:153-155`). This needed a vendored copy of alacritty's grid (`grid/grid_storage.rs:1-2`) and a forked
  `vte`.
- **The input editor is Warp's own.** It keeps the shell's line editor hidden and sends Ctrl-P (bound to "kill buffer"),
  the command, then CR, only once the shell is at a prompt (`zsh_body.sh:301-371`, `line_editor_status.rs:11-38`).
  This is the source of the most-voted complaints: shell tab completion (#1811, 373 reactions), bindkeys (#537, 288),
  plugins that break (docs.warp.dev known issues), blocks absent inside tmux (#42).
- **The PTY is local.** The SSH "remote server" carries files and repo data, no terminal bytes
  (`crates/remote_server/proto/remote_server.proto`). Session sharing batches PTY reads for 50 ms, numbers every event,
  and a new viewer loads serialized finished blocks then replays events (`shared_session/sharer/network.rs:65-95`,
  `viewer/event_loop.rs:65-68`).

## What this means for cove

1. **Same emulator on host and app.** paseo (xterm), Rex (Ghostty), zedra (alacritty) all keep one engine on both
   sides. cove: `alacritty_terminal` on both, pure Rust, no Zig build.
2. **Snapshot catch-up, not a byte backlog.** paseo and Rex both send a snapshot and then the live stream; zedra's cut
   backlog breaks full-screen programs.
3. **Only the host answers terminal queries.** Rex answers them on the host; if host and app both answered, the program
   would get two replies. The app drops its emulator's replies.
4. **A slow client never slows the others.** Rex pauses a slow client and catches it up with a fresh snapshot. The
   iPhone on a weak network is that client.
5. **One client owns the size** (Rex). The Mac and the iPhone can show the same terminal at different sizes.
6. **Surviving a host restart.** paseo keeps PTYs in a separate worker process; Rex restores (folder, environment,
   sealed scrollback, `claude --resume` rules) but loses the running shell; Warp keeps no remote PTY. cove-host already
   restarts with `exec` in place (`crates/cove-host/src/restart.rs:177-187`), so it can keep the PTY fds open across
   `exec` and keep the shells themselves. A machine reboot still needs Rex-style restore, later.
7. **Command blocks (later) as marks over one grid**, from OSC 133 that cove-host injects at spawn, checked against the
   terminal's own token (Warp's session ID check). Full-screen programs stay a plain full pane. The shell's own line
   editor stays: Warp's replacement editor is what its users complain about most.
