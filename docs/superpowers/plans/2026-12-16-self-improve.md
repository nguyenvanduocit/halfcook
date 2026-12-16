# Self-improve Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A person or an agent that sees Cove misbehave files one report that opens a new session in the `cove`
project on the owner's Mac, with host and app debug data attached as files, so the two agents debug it together.

**Architecture:** Files ride inside the existing `Prompt`/`Deliver` messages beside images; the host stores them per
session and gives Claude their paths. A `self_improve` MCP tool on cove-host collects host data and delivers it to the
host that advertises a receiving project. The app's `/self-improve` prefix collects app data (screenshot, devtools
output through a new in-process shadcn-rs API, incidents) and asks the session's agent to call the tool.

**Tech Stack:** Rust (tokio, serde, axum), `claude-code-agent 0.17.0` (with `simulator` for tests), shadcn-rs `gui`.

**Spec:** `docs/superpowers/specs/2026-12-16-self-improve-design.md`

## Global Constraints

- Build through `scripts/cargo`; iterate with `scripts/cargo check -p <crate>`; before each commit
  `scripts/cargo clippy --workspace --all-targets` and `scripts/cargo nextest run --workspace` are clean.
- Clippy denies `unwrap_used`, `expect_used`, `panic`, indexing (`clippy.toml`); tests opt in with `#![allow(clippy::unwrap_used)]` as existing tests do.
- Every new protocol field is `#[serde(default)]` (plus `skip_serializing_if = "Vec::is_empty"` / `"Option::is_none"`) so old hosts and apps keep working.
- One message ≤ 16 MB (`cove_proto::codec::MAX_MESSAGE`); raw file budget per message = 12 MB (`FILE_BUDGET = 12 * 1024 * 1024`).
- At most 20 files per prompt (`MAX_FILES_PER_PROMPT = 20`). Images keep 10 × 5 MB.
- Report sessions start in `PermissionMode::BypassPermissions`.
- Never collect `accounts.json`, `pool.json`, tokens or environment values.
- Tests: one integration test per piece, driving the real request path; everything else is verified on the real surface (installed dev app + devtools). No unit-test sweep.
- Any change to what the window shows starts with `/mockup` and the owner's agreement.
- Reference the kanban task id in commits once a card exists (Task 0).

## Review Focus

1. **File name from another machine** (`../../.ssh/id_rsa`, `.env`, empty, 300 chars): stored under the session's `files/` dir with the base name only, never outside it, never hidden. → test in Task 1.
2. **Same file sent twice in one session**: stored once, both prompts point to the same path. → test in Task 1.
3. **No receiving project anywhere / two hosts advertise one**: `self_improve` errors with the command to run / the list, sends nothing. → test in Task 5.
4. **Report bigger than 12 MB** (huge log): trimmed in spec order, `trimmed.txt` names what was cut, delivery succeeds. → test in Task 5.
5. **Old host receives a `Prompt` with `files`** (serde ignores unknown field): the files are silently lost. Expected: the app sends files only to hosts whose `Hello.revision` is new enough, else shows "this host is too old for file attachments". → covered in Task 3 Step 3.

---

### Task 0: Kanban cards

**Files:** `.kanban/board.md`, `.kanban/tasks/T-NNN-*.md`

- [ ] **Step 1:** Add three cards in Todo with Gherkin criteria (one per spec piece): "File attachments", "self_improve tool", "/self-improve command". Use the next free T-numbers; reference them in every later commit.
- [ ] **Step 2:** Run `bash .kanban/lint.sh`; expected: no errors on the new cards. Commit.

### Task 1: File attachments on the host

**Files:**
- Modify: `crates/cove-proto/src/msg.rs` (`ImageInput` at :142, `Request::Prompt` at :265, `Request::Deliver` at :274, `QueuedPrompt` at :547, `EventKind::UserPrompt` at :646, `Response`)
- Create: `crates/cove-host/src/files.rs` (beside `images.rs`), register in `lib.rs`
- Modify: `crates/cove-host/src/session.rs` (`Cmd::Prompt` :131, `Queued` :203, `accept_prompt` :745, `start_turn`/emit :849-860, `user_message` :1832), `crates/cove-host/src/daemon.rs` (`Request::Prompt` :706, `GetFile`), `crates/cove-host/src/agents/render.rs:86`, `crates/cove-host/src/eventlog.rs:205`
- Test: `crates/cove-host/tests/integration/session.rs`

**Interfaces:**
- Produces (cove-proto):
  - `pub struct FileId(pub String)` (same derives as `ImageId`)
  - `pub struct FileInput { pub name: String, pub data_base64: String }`
  - `pub struct FileRef { pub id: FileId, pub name: String, pub size: u64 }`
  - `Request::Prompt { .., files: Vec<FileInput> }`, `Request::Deliver { .., files: Vec<FileInput> }`
  - `EventKind::UserPrompt { text, images, files: Vec<FileRef> }`, `QueuedPrompt { .., files: Vec<FileRef> }`
  - `Request::GetFile { session: SessionId, file: FileId }` → `Response::File { name: String, data_base64: String }`
  - `pub const PROTOCOL_FILES_REVISION: u32` = the bumped `revision` the host reports in `Hello`
- Produces (cove-host): `pub const MAX_FILES_PER_PROMPT: usize = 20;`
  `FileStore::new(state_dir: &Path) -> FileStore`,
  `FileStore::put(&self, session: &SessionId, file: &FileInput) -> Result<(FileRef, PathBuf), StoreError>`,
  `FileStore::get(&self, session: &SessionId, id: &FileId) -> Result<(String, Vec<u8>), StoreError>`,
  `pub fn attached_block(files: &[(FileRef, PathBuf)]) -> String`;
  `SessionHandle::prompt(&self, text: String, images: Vec<ImageInput>, files: Vec<FileInput>)`.
  `SessionCtx` gains `pub files: FileStore`.

- [ ] **Step 1: Write the integration test** `prompt_with_files_stores_them_and_names_them_to_claude` in `tests/integration/session.rs`, following that file's simulator setup. Send one prompt with files `report.txt` = `"hello"`, `../../evil.txt` = `"x"`, and `report.txt` again with the same bytes. Assert:
  - the `UserPrompt` event has 3 `FileRef`s, names `report.txt`, `evil.txt`, `report.txt`, the two `report.txt` share one `FileId`;
  - every stored path is under `<state_dir>/sessions/<id>/files/` and none contains `..`;
  - the simulator's received user message text ends with
    `"Attached files:\n- <path of report.txt> (5 B)\n- <path of evil.txt> (1 B)\n- <path of report.txt> (5 B)"`;
  - `Request::GetFile` for the first id returns name `report.txt` and base64 of `"hello"`;
  - 21 files → `SessionError::InvalidFile` mentioning `at most 20`.
- [ ] **Step 2:** Run `scripts/cargo nextest run -p cove-host prompt_with_files`; expected: compile FAIL (no `files` field).
- [ ] **Step 3: Implement.** `FileStore` layout `sessions/<id>/files/<first 16 hex of sha256>/<name>`; `name` = last path component after replacing `/` and `\`, leading dots stripped, empty → `file`, cut to 120 chars. Images also get a line in the block (spec: forwardable): the block lists images (their stored image path) then files; the block is appended after a blank line only when the list is non-empty. `Queued` gets `files: Vec<(FileRef, PathBuf)>`; the text sent to Claude is `text + attached_block`, the logged `UserPrompt.text` stays the user's text. Add `SessionError::InvalidFile(String)` mapped like `InvalidImage`. Bump the protocol `revision` and set `PROTOCOL_FILES_REVISION` to it.
- [ ] **Step 4:** Run the test; expected: PASS. Run clippy + nextest workspace; expected: clean.
- [ ] **Step 5:** Commit `T-NNN: Prompts carry files; the host stores them and names them to Claude`.

### Task 2: `send` carries files across hosts

**Files:**
- Modify: `crates/cove-host/src/agents.rs` (`send` :529, `deliver` :559), `crates/cove-host/src/mcp.rs` (`send` tool :306), `crates/cove-host/src/daemon.rs` (`Request::Deliver` :713), `crates/cove-host/src/deliver.rs`
- Test: `crates/cove-host/tests/integration/mcp.rs`

**Interfaces:**
- Consumes: `FileInput`, `Request::Deliver { files }`, `SessionHandle::prompt(.., files)` (Task 1).
- Produces: `Agents::send(&self, from, to, text: &str, files: Vec<FileInput>, watch: bool)`;
  `pub fn read_attachments(paths: &[String]) -> Result<Vec<FileInput>, AgentError>` in `deliver.rs` (expands `~/`, requires absolute, errors naming the path; total raw size > `FILE_BUDGET` → error `"files are N MB; at most 12 MB per message"`).
  `pub const FILE_BUDGET: usize = 12 * 1024 * 1024;` in `cove-proto` (`codec.rs`).

- [ ] **Step 1: Write the test** `send_with_files_reaches_the_other_host` in `tests/integration/mcp.rs` using its two-host setup: call `send` with `files: [<tmp>/a.log]` (content `"line\n"`). Assert the receiving session's `UserPrompt` has one `FileRef` named `a.log`, size 5, and the stored file's bytes equal the original. Second call with a missing path → tool error containing the path, and the receiver got no new prompt.
- [ ] **Step 2:** Run `scripts/cargo nextest run -p cove-host send_with_files`; expected: FAIL.
- [ ] **Step 3: Implement.** The `send` tool schema gains `"files": { "type": "array", "items": { "type": "string" }, "description": "Paths on your host to attach (absolute or ~/). At most 12 MB in total." }`; description adds one sentence: "Attached files arrive as paths the receiver can read." The daemon's `Deliver` passes `files` to `prompt`.
- [ ] **Step 4:** Run the test; expected PASS. clippy + nextest clean.
- [ ] **Step 5:** Commit `T-NNN: send attaches files from the sender's host`.

### Task 3: The app shows, sends and saves files

**Files:**
- Modify: `crates/cove/src/attach_images.rs` (picker :101 → any file), `crates/cove/src/conversation.rs` (`attachment_tray` :535, `send_prompt` :567), `crates/cove/src/app.rs` (`Undelivered` :144, picked channel), `crates/cove/src/net.rs` (`Cmd::Prompt` :83, `Note::Undelivered` :233, `Request::Prompt` :940, new `GetFile`), `crates/cove/src/view.rs` (`Item::User` :300), `crates/cove/src/chat.rs` (user bubble)

**Interfaces:**
- Consumes: `FileInput`, `FileRef`, `Request::GetFile`, `PROTOCOL_FILES_REVISION` (Task 1).
- Produces: `pub(crate) enum Picked { Image(Vec<u8>), File { name: String, bytes: Vec<u8> } }` from `attach_images::pick_files() -> Result<Vec<Picked>, String>`; `Pane.attached_files: Signal<Vec<AttachedFile>>` with `AttachedFile { id: u64, input: FileInput, size: u64 }`; `Item::User { text, images, files: Vec<FileRef>, at }`; `net::Cmd::SaveFile { host, session, file: FileId, to: PathBuf }`.

- [ ] **Step 1: Mockup.** Run `/mockup` for (a) the composer tray with one image thumbnail and two file chips (icon `File`, name, size, remove ×) and (b) a sent user bubble with two file chips. Show the screenshots; stop until the owner agrees.
- [ ] **Step 2: Implement** as agreed. Chooser: `choose file` without a type filter, prompt `"Attach files"`; PNG/JPEG/GIF/WebP go the image route, everything else becomes a chip; a file over 12 MB or a 21st file → warning toast `"File not attached"` with the reason. Clicking a sent chip opens a save dialog (`osascript choose file name default name <name>`) and writes the bytes from `GetFile`.
- [ ] **Step 3: Old-host guard.** When the session's host reported `revision < PROTOCOL_FILES_REVISION`, sending with files is refused with the composer toast `"This host is too old for file attachments. Update cove-host."`; the prompt stays in the composer.
- [ ] **Step 4: Verify on the real surface.** `scripts/install-app.sh dev`, open the dev app, attach `Cargo.toml` and a PNG through the chooser in a session, send; with devtools `components` and `screenshot /tmp/files.png` confirm both chips in the bubble; ask the agent "print the first line of the attached Cargo.toml" and confirm the answer is `[workspace]`.
- [ ] **Step 5:** clippy + nextest clean. Commit `T-NNN: Attach, show and save files in the app`.

### Task 4: Receiving project setting

**Files:**
- Create: `crates/cove-host/src/improve.rs` (load/save `<state_dir>/self-improve.json`)
- Modify: `crates/cove-host/src/cli.rs` (`Cmd` :35, dispatch :160-171), `crates/cove-proto/src/msg.rs` (`HostInfo` :404), the daemon's `Hello` answer

**Interfaces:**
- Produces: `pub struct ImproveTarget { pub project: ProjectId }`; `improve::load(state_dir: &Path) -> Result<Option<ImproveTarget>, StoreError>`; `improve::save(state_dir: &Path, t: Option<&ImproveTarget>) -> Result<(), StoreError>`; `HostInfo { .., #[serde(default)] self_improve: Option<ProjectId> }`.
- CLI: `cove-host self-improve <project path>` (the project must already exist on this host; else error `"no project at <path>; add it in Cove first"`), `cove-host self-improve off`, `cove-host self-improve` (prints the current one or `off`). Writes go through the running daemon's control socket so `Hello` reflects them without a restart.

- [ ] **Step 1: Implement**, then verify on the real surface: `target/debug/cove-host self-improve ~/projects/cove` → prints the project id; `cove-host self-improve` prints it; in a Cove session call `mcp__cove__hosts` → no change needed there, the next task reads `HostInfo`.
- [ ] **Step 2:** clippy + nextest clean. Commit `T-NNN: cove-host self-improve sets the receiving project`.

### Task 5: `self_improve` MCP tool

**Files:**
- Create: `crates/cove-host/src/improve/report.rs` (pure: build and trim the report) and `crates/cove-host/src/improve/collect.rs` (I/O: read log, processes, transcript); move Task 4's code to `improve/mod.rs`
- Modify: `crates/cove-host/src/mcp.rs` (new tool after `send`), `crates/cove-host/src/agents.rs` (`self_improve`)
- Test: `crates/cove-host/tests/integration/mcp.rs`

**Interfaces:**
- Consumes: `Agents::create_session` (:471), `Agents::deliver` with files (Task 2), `Agents::transcript` (:808), `HostInfo.self_improve` (Task 4), `FILE_BUDGET`.
- Produces:
  - `pub struct Part { pub name: &'static str, pub bytes: Vec<u8> }`
  - `report::fit(parts: Vec<Part>, budget: usize) -> (Vec<Part>, Vec<String>)` — pure; trims in order: `incidents.txt` (drop oldest blocks, split on blank line), `cove-host.log` (keep newest half, repeat), `transcript.txt` (drop oldest turns, split on the turn separator `collect` writes), then `screenshot.png` is left to the app. Returns the kept parts and one line per cut, which become `trimmed.txt`.
  - `collect::host_parts(agents: &Agents, me: &AgentAddr) -> Result<Vec<Part>, AgentError>` → `host.txt`, `cove-host.log` (last 2000 lines of `<state_dir>/cove-host.log`), `session.json`, `transcript.txt` (5 turns), `metrics.json` (`sysinfo`: RSS bytes and CPU % of this pid and of each process carrying `COVE_HOST_PID` = this pid, plus session counts by status).
  - `Agents::self_improve(&self, me: &AgentAddr, text: &str, title: Option<String>, files: &[String]) -> Result<AgentAddr, AgentError>`.
  - Tool `self_improve`: args `text` (required), `title`, `files`; returns `{ "address": "<host>/<session>" }`. Description: "Reports a problem with Cove itself to the agent that works on Cove's code: opens a new session in its project with your text, this host's logs, metrics and your recent transcript attached, signed with your address so it can reply with `send`. Use when a cove tool or the Cove app misbehaves."
  - The delivered text: `"{text}\n\n---\nYou are working on Cove's code. This report came from {me}; reply to it with mcp__cove__send when you need more or have a fix to try."`
  - Session title: `"self-improve: {title or first line of text, cut to 60 chars}"`; mode `PermissionMode::BypassPermissions`.

- [ ] **Step 1: Write the test** `self_improve_opens_a_report_session` in `tests/integration/mcp.rs`, two hosts, host B advertising its project:
  - call `self_improve` from a session on A with `text: "send hangs"`, `files: [<tmp>/note.txt]` → returns an address on B;
  - that session's title is `self-improve: send hangs`, mode bypass, first `UserPrompt` text starts with `From: <A session address>` and its files include `host.txt`, `cove-host.log`, `session.json`, `transcript.txt`, `metrics.json`, `note.txt`;
  - with no host advertising → error containing `cove-host self-improve`; with A and B both advertising → error naming both;
  - with a 20 MB `cove-host.log` on A → delivery succeeds, total raw size ≤ 12 MB, a `trimmed.txt` is attached and names `cove-host.log`.
- [ ] **Step 2:** Run `scripts/cargo nextest run -p cove-host self_improve`; expected FAIL.
- [ ] **Step 3: Implement** per the interfaces. Caller files go in untouched; if they alone exceed the budget, error as `send` does (the caller chose them).
- [ ] **Step 4:** Run the test; expected PASS. clippy + nextest clean.
- [ ] **Step 5: Verify on the real surface.** Install the host build locally (`cove-host reload` after copying), set `self-improve ~/projects/cove`, ask a session in another project "call self_improve with text 'test report'"; confirm a new session appears in the cove project in the app with the six files and that its agent can `send` back.
- [ ] **Step 6:** Commit `T-NNN: self_improve reports Cove problems to the Cove project`.

### Task 6: In-process devtools in shadcn-rs

**Files (in `../shadcn-rs`):**
- Modify: `crates/gui/src/devtools.rs` (`Request` :2709, `serve` :2857), `crates/gui/src/app.rs` (`DebugTools` :45, `live` :2879)

**Interfaces:**
- Produces: `gui::devtools::Local` (Clone, Send) with `Local::run(&self, lines: Vec<String>) -> std::sync::mpsc::Receiver<String>` — each line goes to the UI thread through the same mailbox `serve` uses; the receiver yields one answer per line. Obtained with `gui::devtools::local() -> Option<Local>`, set by `live` for every window (no socket, no env var needed).
- Callable from the UI thread without deadlock: answers arrive between frames, so the caller reads the receiver from another thread.

- [ ] **Step 1: Test** in shadcn-rs's own devtools test style: a scenario window, `local().run(vec!["components".into(), "memory".into()])`, assert two answers, the first naming a component of the scenario, the second containing `rss`.
- [ ] **Step 2:** Implement; run shadcn-rs's checks (`cargo clippy --workspace --all-targets`, its test command for `gui`); commit and push in shadcn-rs (owner approved this round).
- [ ] **Step 3:** Move `gui`/`shadcn` `rev` in `crates/cove/Cargo.toml:26-27` to the pushed commit; `scripts/cargo check -p cove`; commit `T-NNN: shadcn-rs with in-process devtools`.

### Task 7: `/self-improve` in the composer

**Files:**
- Create: `crates/cove/src/self_improve.rs` (collect app parts on a background thread)
- Modify: `crates/cove/src/conversation.rs` (`send_prompt` :567 entry: prefix check)

**Interfaces:**
- Consumes: `gui::devtools::local()` (Task 6), `Window::capture` (`../shadcn-rs/crates/gui/src/window.rs:3536`), `gui-telemetry` incidents reader, `FileInput` + send path (Task 3), `report::fit` rules (mirror order, app side: `incidents.txt` then `screenshot.png` downscaled).
- Produces: `self_improve::collect(app: &App) -> Result<Vec<FileInput>, String>` → `screenshot.png` (≤ 5 MB, downscaled), `components.txt`, `memory.txt`, `incidents.txt`, `app.txt` (version, commit, hosts with reachability and revision).
- Prompt text: `"{user text}\n\nReport this to Cove with mcp__cove__self_improve: describe what went wrong in your own words and pass every attached file path in `files`."`

- [ ] **Step 1: Implement.** A composer text that starts with `/self-improve` (trimmed) runs `collect` off the UI thread, shows the toast `"Collecting debug data…"`, then sends the prompt with the parts attached. Empty text after the prefix → toast `"Say what went wrong after /self-improve"`, nothing sent.
- [ ] **Step 2: Verify on the real surface.** Install dev, in a session on a remote host type `/self-improve the sidebar flickers`; confirm (devtools screenshot) the bubble shows the five chips, the agent calls `self_improve`, and a new session in the cove project on this Mac holds both the app's and the host's files.
- [ ] **Step 3:** clippy + nextest clean. Update the kanban cards with proofs, move them to Done. Commit `T-NNN: /self-improve sends app debug data with a report`.
