# Host identity and routes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The app lists each cove host once, whatever routes reach it, and uses the best route that works.

**Architecture:** The host keeps a ULID in `host-id` and reports it with its name and tailnet name in
`Hello`. `Resilient` holds a host's routes in rank order and moves to a better one when it answers. The
app's network thread probes each route it finds (socket, tailnet peers from its own node) once for the ID,
joins routes with a known ID to that host, and keys hosts by ID.

**Tech Stack:** Rust, tokio, tailscale-rs (`cove_net::Node`), shadcn-rs `gui`.

**Spec:** `docs/superpowers/specs/2026-12-16-host-identity-design.md`

## Global Constraints

- Tests kept to the minimum (owner's rule): verify on the real surface; add a test only where the goal
  cannot be checked otherwise. Existing tests that call changed APIs are updated, not multiplied.
- Clippy denies `unwrap_used`, `expect_used`, `panic` (repo lints); build and check through `scripts/cargo`.
- ID type: ULID string (`ulid::Ulid::new().to_string()`), as projects and sessions use.
- `HostInfo` is optional in `Hello`: an older host answers without it, an older client ignores it.
- Route rank: socket/pipe before tailnet.
- Offline only after 2 failed rounds over all routes.
- Peer session cove-f8 owns `cove-proto/src/msg.rs`, `cove-host/src/{cli,daemon}.rs`,
  `cove/src/{net,app,account_pool}.rs` until it reports done: Tasks 1, 2, 4, 5 wait for that message.

## Review Focus

1. The host on this Mac restarts: the app must stay on one "This Mac" row and reconnect on the socket,
   not come back through tailnet as a second row. (Task 3: route upgrade; Task 6 check.)
2. Tailscale not signed in on the app: the host on this Mac still shows and works through the socket. (Task 6.)
3. An older host (no `HostInfo`) on another machine: still listed once, keyed by its tailnet name. (Task 4.)
4. A tailnet name that now answers with a different ID: that route leaves the host it belonged to and is
   probed as a new one, never merged. (Task 3.)
5. `last_session` written by the previous version (`"This Mac"` key): ignored, no crash, no wrong session.
   (Task 5.)

---

### Task 1: `HostInfo` in `Hello`

**Files:**
- Modify: `crates/cove-proto/src/msg.rs` (`Response::Hello`, near line 400),
  `crates/cove-net/src/server.rs` (`Handler`, `hello`)

**Interfaces:**
- Produces: `pub struct HostInfo { pub id: String, pub name: String, pub tailnet: Option<String> }`
  (`Debug, Clone, PartialEq, Eq, Serialize, Deserialize`), exported from `cove_proto`.
  `Response::Hello { revision, min_supported, #[serde(default, skip_serializing_if = "Option::is_none")] host: Option<HostInfo> }`.

  `cove_net::Handler::host(&self) -> Option<HostInfo>` with a default body returning `None` (test
  handlers keep compiling).
- [ ] **Step 1:** Add `HostInfo` and the `host` field; add `Handler::host`; `hello()` in
  `cove-net/src/server.rs` takes the handler's `host()` and puts it in the reply.
- [ ] **Step 2:** `scripts/cargo check --workspace --all-targets` → no errors.

### Task 2: The host's ID

**Files:**
- Create: `crates/cove-host/src/host_id.rs`
- Modify: `crates/cove-host/src/lib.rs` (module), `daemon.rs` (`Config`, `Handler` impl), `cli.rs` (build it)

**Interfaces:**
- Consumes: `cove_proto::HostInfo`, `Handler::host` (Task 1).
- Produces: `pub fn load_or_create(state_dir: &Path) -> std::io::Result<String>`: reads `host-id`
  (trimmed); when the file is missing, writes a new ULID through a temp file + rename (as `roster.rs:38`)
  and returns it. Any other read error, or an empty file, is `Err`, never a new ID.
  `Handler::host` implemented by the daemon from
  `Config { host_id: String, machine_name: String, node_name: Option<String> }` (node_name already exists).
- [ ] **Step 1:** Write `load_or_create` and one unit test: first call creates, second returns the same
  value, a directory at the path is `Err`.
- [ ] **Step 2:** `cli.rs` `serve()` calls it before starting the daemon; a failure stops start with
  "host-id: <error>".
- [ ] **Step 3:** `scripts/cargo test -p cove-host host_id` → pass.

### Task 3: Routes in `cove-net`

**Files:**
- Modify: `crates/cove-net/src/client.rs`
  (`Dialer`, `Control`, `Resilient`, `keep_connected`, `attach`)

**Interfaces:**
- Consumes: `HostInfo` (Task 1).
- Produces:
  - `Dialer::rank(&self) -> u8`: `Unix`/`Pipe` 0, `Tailnet` 1. `Dialer::route(&self) -> String`: the socket
    path or the tailnet name, the key the app uses for a route.
  - `Control::host(&self) -> Option<&HostInfo>`, `Control::dialer(&self) -> &Dialer` (kept from connect).
  - `Resilient::start(dialer)` unchanged; `Resilient::add_route(&self, dialer: Dialer)`;
    `Resilient::host(&self) -> watch::Receiver<Option<HostInfo>>` (from the first `Hello`);
    `Resilient::link(&self) -> watch::Receiver<Link>` with `pub enum Link { Up, Retrying, Down }`;
    `Resilient::detached(&self) -> mpsc::UnboundedReceiver<Dialer>` (routes dropped for a foreign ID; one
    receiver, taken once: return `Option` on a second take).
- [ ] **Step 1:** `keep_connected` keeps the routes sorted by `rank()` and tries them in order each round.
  The first `Hello` fixes the expected ID; a route answering with another ID is removed and sent on
  `detached`. `Link` is `Retrying` after a drop and `Down` after 2 rounds in which every route failed.
- [ ] **Step 2:** While connected on a route with a worse rank than the best one held, every
  `UPGRADE_EVERY = 5 s` try the better routes; when one connects with the same ID, publish it and drop the
  old `Control`.
- [ ] **Step 3:** `attach` opens data connections with `control.dialer()`, not the dialer it started with.
- [ ] **Step 4:** `scripts/cargo test -p cove-net` and `scripts/cargo test -p cove-host --test integration`
  → pass (existing callers of `Resilient::start`/`Control::connect` are unchanged).

### Task 4: Routes and hosts in the app's network thread

**Files:**
- Modify: `crates/cove/src/net.rs`
- Delete: `crates/cove/src/discover.rs` (and its `mod`); move `PREFIX` use to `cove_host`'s value or a
  `const HOST_PREFIX: &str = "cove-host-"` in `net.rs`

**Interfaces:**
- Consumes: Task 3 APIs; `Node::peers()` (`crates/cove-net/src/node.rs:96`).
- Produces (UI notes):
  - `Note::Host { key: String, label: String, local: bool }`: a host reached for the first time, keyed by
    `HostInfo.id` (an older host without `HostInfo`: by its route name). `label`: "This Mac" when the host
    has a socket route, else `HostInfo.name`, else the route name without `cove-host-`.
  - `Note::Connected { host, up }` from `Link` (`up` = not `Down`).
  - `Note::Unreached { routes: Vec<(String, String)> }`: (route, label) of routes found but not reached yet,
    replacing `Note::Discovered`.
  - `Cmd::AddHost` / `Cmd::RemoveHost` and `start(.., hosts: Vec<String>, ..)` go.
- [ ] **Step 1:** `Net` keeps `routes: HashMap<String, String>` (route → host key) and `hosts` keyed by
  host key. A route not in `routes` is probed with one `Control::connect`: a known ID → `add_route` on
  that host's `Resilient`; a new ID → `Resilient::start` keyed by the ID and `Note::Host`; a failure → it
  stays in the unreached list and is probed again on the next round.
- [ ] **Step 2:** The socket route is probed at start (no sign-in needed). Its `HostInfo.tailnet` is
  recorded in `routes` at once and added as a tailnet route when the node is signed in.
- [ ] **Step 3:** Discovery: every `DISCOVER_EVERY = 10 s` once the node is signed in, `node.peers()`
  names starting with the prefix, minus those in `routes`, are probed. Routes from `detached()` are removed
  from `routes` and probed again.
- [ ] **Step 4:** `scripts/cargo check -p cove` → no errors (UI fixed in Task 5).

### Task 5: Hosts in the app's state and screens

**Files:**
- Modify: `crates/cove/src/app.rs` (`HostView`, `start`, `on_note`, `default_host`, `add_host`,
  `remove_host`), `hosts.rs` (`Remembered.hosts`, `add_host`, `check_name`, `THIS_MAC`), `settings.rs`
  (`host_rows`, "Add host by name" section), `sidebar.rs:124`, `account_pool.rs` (`THIS_MAC` checks),
  `present.rs` (`host_label`)

**Interfaces:**
- Consumes: Task 4 notes.
- Produces: `HostView { name /* host key */, label: String, local: bool, .. }`; `State.unreached:
  Signal<Vec<(String, String)>>` replacing `discovered`.
- [ ] **Step 1:** `HostView` rows are created by `Note::Host`; every `== THIS_MAC` test becomes the host's
  `local` flag; labels come from `label` (`present::host_label` goes once unused).
- [ ] **Step 2:** Settings › Hosts lists reached hosts ("on this Mac" / "found automatically"), then the
  unreached routes as "not connected · found automatically"; the "Add host by name" section, `add_host`,
  `remove_host`, `Remembered.hosts`, `check_name`, `add_host` and their test go.
- [ ] **Step 3:** `last_session` is matched when a `Note::Host` with that key arrives; an old value that
  matches nothing stays unused. `default_host` returns the first up host, else the local one, else none
  (callers handle none by disabling "New project").
- [ ] **Step 4:** `scripts/cargo clippy -p cove -p cove-net -p cove-host --all-targets` → zero warnings.

### Task 6: Verify on the real app

- [ ] **Step 1:** Install the dev app (`scripts/install-app.sh` per `docs/builds.md`) and the host from this
  tree; restart the host.
- [ ] **Step 2:** Settings › Hosts shows "This Mac" once and no `work-mac` row; the other
  machines show once each. Screenshot it.
- [ ] **Step 3:** Restart the host (`launchctl kickstart -k`): the row goes to not connected at most after
  2 rounds and comes back as the same row; open session keeps streaming.
- [ ] **Step 4:** Commit with the spec and plan:
  `git add` only the files this plan touched; message `feat: identify hosts by ID and merge their routes`.
