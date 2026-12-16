# Self-improve: file attachments, the `self_improve` tool and `/self-improve`

## Intent

When Cove misbehaves, the person or the agent who saw it reports it in one step, and the report lands as a new
session in the `cove` project on the owner's Mac with everything needed to debug it attached: what happened, the
host's logs and metrics, the app's screen, component tree, memory and telemetry. The agent there works on Cove's code
and talks back to the reporter with `send`, so the two debug it together.

## Goals

- Any message (a user's prompt, an agent's `send`) can carry files, not only images.
- An agent in any Cove session, on any host, can call `mcp__cove__self_improve` to file a report.
- The user can type `/self-improve <what went wrong>` in the Cove composer; the app adds its own debug data.
- Each report opens a **new session** in the receiving project; its first prompt starts with `From: <reporter address>`.

## Non-goals

- Files larger than one message carries (about 12 MB of raw data per message, see Constraints). No chunked upload.
- Full process memory dumps.
- A slash command inside Claude itself (`/mcp__cove__...`): the SDK has no MCP prompts.
- Automatic reports (crash hooks, error triggers). A person or an agent decides to report.

## Anti-goals

- A report that leaks secrets: tokens in `accounts.json`/`pool.json` and env values are never collected.
- A second attachment path beside images: files and images share one message, one store layout, one display.
- A report that silently goes nowhere: with no receiving project set, the tool fails and says how to set it.

## Constraints (verified)

- One protocol message is at most 16 MB (`crates/cove-proto/src/codec.rs:9`); base64 leaves about 12 MB of raw data.
- Images today: at most 10 per prompt, 5 MB each (`crates/cove-host/src/images.rs:11-13`), sent as `ImageInput`
  (`crates/cove-proto/src/msg.rs:142`), stored under `<state_dir>/sessions/<id>/`, given to Claude as image blocks
  (`crates/cove-host/src/session.rs:1832`).
- `claude-code-agent 0.17.0`'s `SdkMcpServer` has tools and resources, no prompts.
- Sessions run with `--strict-mcp-config` (`crates/cove-host/src/launcher.rs:98`): Cove reaches Claude only through
  its MCP server and the prompt text.
- A tailnet caller may only sign messages as its own host (`crates/cove-host/src/deliver.rs:13`).
- shadcn-rs devtools run only on a window attached with `GUI_DEVTOOLS`, over a socket
  (`../shadcn-rs/crates/gui/src/devtools.rs:2609-2663`); there is no in-process call.
- Telemetry reports are kept locally in `<data>/<app>/telemetry` (`../shadcn-rs/crates/gui-telemetry/src/lib.rs:146-158`).
- Old hosts and apps must keep working with new ones: new fields are `#[serde(default)]`.

## Approaches considered

1. **Files inline in the message (chosen).** `Prompt`, `Deliver` and the stored event get a `files` list, like
   `images`. The host stores them; Claude gets their paths. One path for user prompts and agent messages, works
   across hosts with no new transport. Limited by the 16 MB message size.
2. Separate upload request (`PutFile` in chunks, then a prompt naming file ids). Lifts the size limit, but adds a
   second request flow and partial-upload cleanup. Not needed for reports; can be added later behind the same
   `files` field.
3. Report files as paths on the reporter's host, read remotely by the receiver. No copy, but the receiver needs a
   remote read API and the files vanish if the reporter's host cleans up. Rejected.

For the slash command: Claude-side MCP prompt is impossible (SDK); a `--plugin-dir` skill would need Cove to ship
files into every host's Claude config. The app-side command was chosen because only the app holds devtools,
screenshot, app memory and telemetry.

## Design

### 1. File attachments

- `cove-proto`: `FileInput { name: String, data_base64: String }`; `Request::Prompt` and `Request::Deliver` get
  `#[serde(default)] files: Vec<FileInput>`. `FileRef { id: FileId, name: String, size: u64 }`;
  `EventKind::UserPrompt` and `QueuedPrompt` get `#[serde(default)] files: Vec<FileRef>`.
  `Request::GetFile { session, file }` → `Response::File { name, data_base64 }`.
- Host: a `FileStore` beside `ImageStore` writes `<state_dir>/sessions/<id>/files/<sha256-prefix>/<name>`
  (name sanitized: base name only, no `..`, no leading dot). Limits: at most 20 files per prompt; the 16 MB message
  limit is the size cap. Same content stored once.
- To Claude: the prompt text gets a trailing block
  ```
  Attached files:
  - /abs/path/name.ext (12.3 KB)
  ```
  Images are also image blocks, as before, and are listed in the same block with their stored path, so an agent can
  forward a pasted image with `send`/`self_improve`. *(builder's call)*
- App: composer accepts any file (drag-and-drop and paste of a file); non-image files show as a chip (icon, name,
  size, remove ×). A sent message shows the same chips; clicking one saves it via `GetFile`. Mockup first
  (`/mockup`), per AGENTS.md.
- MCP `send` gets `files: [path]` (paths on the sender's host, `~/` or absolute); the sender's host reads them and
  puts them in `Deliver`. Unreadable path or over the limit → the tool errors, nothing is sent.

### 2. `self_improve` MCP tool (cove-host)

- Receiving project: set on the receiving host with `cove-host self-improve <project path>` (`off` to clear), stored
  in the host's state dir. Every host advertises it in `HostInfo` as `#[serde(default)] self_improve: Option<ProjectId>`.
  The tool picks the one host that advertises it; none → error with the command to run; more than one → error
  listing them.
- Arguments: `text` (what went wrong, required), `files` (paths, optional), `title` (optional).
- Collected on the reporter's host, each as a file:
  - `host.txt`: cove-host version and commit, OS, arch, uptime, `claude --version`, account count (no tokens).
  - `cove-host.log`: last 2000 lines of the host log.
  - `session.json`: the caller's address, project, status, model, permission mode, context use.
  - `transcript.txt`: the caller's last 5 turns (same text the `transcript` tool gives).
  - `metrics.json`: RSS and CPU of cove-host and of each `claude` process it runs (from `procscan`), session counts.
- The report session starts in `bypass_permissions` (owner's decision, 2026-12-16): it debugs and edits on its own.
  Accepted risk: any agent on the tailnet that can call `self_improve` gets a session that edits and runs commands in
  the receiving project. The trust boundary stays the tailnet plus `deliver::allowed`.
- Then on the receiving host: `create_session` in that project titled `self-improve: <title or first line>`,
  `Deliver` from the caller with the text, a short guide line ("You are working on Cove's code; reply to the reporter
  with `send`"), and all files. Returns the new session's address.

### 3. `/self-improve` in the app

- Typing `/self-improve <text>` in a session's composer collects, in the app (the composer recognises the prefix; there
  is no slash menu in Cove, and building one is out of scope; *builder's call*):
  - `screenshot.png`: the window, via `Window::capture` (`../shadcn-rs/crates/gui/src/window.rs:3536`).
  - `components.txt`, `memory.txt`: devtools `components` and `memory` output
    (`../shadcn-rs/crates/gui/src/devtools.rs:489,550`), run on the app's own window through a new in-process
    shadcn-rs API (the socket is dev-only). Built in this round in `../shadcn-rs`, then cove's pinned shadcn-rs
    revision (`crates/cove/Cargo.toml:26-27`) moves to it.
  - `incidents.txt`: the incident summaries the field recorder wrote, read with `gui-telemetry`'s incidents reader
    (`../shadcn-rs/crates/gui-telemetry/src/incidents.rs`): header, incident lines and the frame report before each,
    never input lines. The raw `gui-field-*.log` files are 0.4–32 MB each (138 MB on the owner's Mac, 2026-12-16) and
    are not sent. *(builder's call)*
  - `app.txt`: app version, commit, connected hosts and their reachability.
- It sends one prompt to the current session: the user's text plus "Report this to Cove with
  `mcp__cove__self_improve`, include the attached files", with those files attached. The agent adds its own
  understanding and the host data through the tool.

### Size budget *(builder's call)*

A report never fails for size. Each sender (the app for its prompt, the host tool for `Deliver`) fits its files into
12 MB of raw data by trimming in this order: incidents (oldest first), `cove-host.log` (keep the newest half, repeat),
transcript (fewer turns), screenshot (downscaled). Anything trimmed is named in a `trimmed.txt` file in the report.
The screenshot is downscaled to fit the 5 MB image limit. `send` with files keeps failing on over-size: the caller
chose those files and can choose again.

## Left to the builder

- Exact chip styling (decided in the mockup).
- Whether `metrics.json` includes per-session queue lengths.
- Test shape: one integration test per piece driving the real request path (`tests/integration/mcp.rs` style).

## Order

1 → 2 → 3. Piece 3 starts with the shadcn-rs in-process devtools API.
