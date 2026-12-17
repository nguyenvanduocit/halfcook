# Claude Code survives a cove-host restart

Goal: restarting cove-host (an update, `restart_host`, `scripts/install-host.sh`) leaves every running turn running. The
app keeps streaming it after the host is back; a command Claude started (`cargo build`, `sleep`) is not killed. A restart
can still ask for a fresh Claude instead.

## What happens today

- `cove-host reload` and `scripts/install-host.sh` restart through `launchctl kickstart -k` (`crates/cove-host/src/launchd.rs:97-99`):
  a new process. The SDK ends each CLI on the way down: `close()` drops stdin, then SIGTERM and SIGKILL to the process
  group, up to ~17 s (`../claude-code-agent/src/session.rs:1690-1748`); `Drop` signals at once (`session.rs:1901-1962`).
- A host killed before that finishes leaves the CLI running with nobody reading it. On 2026-12-17 07:32 this happened:
  the old CLI went on with its turn (two tool calls and an answer) that never reached the log, while the new host marked
  the turn cut and later started a second CLI on the same conversation.
- Since that day the host writes `Error "cove-host stopped during the turn"` for a turn the log leaves open
  (`crates/cove-host/src/session.rs:298`, `eventlog.rs` `turn_open`). That stays the answer for what cannot survive.

## Peers

| peer | agent survives a restart? | how | toggle |
|---|---|---|---|
| kandev | yes | a separate `agentctl` process owns the agent's pipes; the backend detaches and the next one adopts it (`docs/references/kandev/docs/specs/executors/system-design/agent-survival-across-restart-01.md:73-127`) | `features.agentSurvival`, off by default, not on Windows (`docs/references/kandev/docs/public/configuration.md:672`) |
| paperclip | yes, remote runners only | waits for the same runner to reconnect, 7 min grace (`docs/references/paperclip/packages/paperclip-runner/src/control-plane/runner-execution-driver.ts:84-100`) | no |
| Codeman, cmux, orca | terminal agents only | tmux / PTY daemon (`docs/references/Codeman/src/service-installer.ts:207-209`) | — |
| orca (chat), paseo, herdr, muxy, t3code | no: stop, then resume with a prompt | paseo sends "Resume working." (`docs/references/paseo/packages/server/src/server/agent/restart-recovery/index.ts:23-54`) | paseo `agents.resumeOnStartup` (off), herdr `resume_agents_on_restore` (on), orca `nativeChatResumeWorkOnRestart` (on) |
| multica | no | kills the group, fails the task (`docs/references/multica/server/pkg/taskfailure/failure.go:87-90`) | — |

Failure modes the peers hit:

1. Two agents on one conversation: a launch that arrives while the adopter is still taking over starts a second CLI.
   kandev guards each session from its stored record before it contacts `agentctl` and refuses launches meanwhile
   (`agent-survival-across-restart-02.md:127-179`).
2. Lost events and auto-denied permissions while detached: full channels drop the exit error; a 5 s timer denies
   every permission request (`agent-survival-across-restart-03.md:226-325`).
3. `claude --resume` after a cut turn re-runs it, and that re-run's `result` closes the next turn: every later answer
   lands one turn late (`docs/references/multica/server/pkg/agent/claude_resume_test.go:18-22`, GH #11506). Resuming
   is not free either.

Only kandev and paperclip keep a structured agent alive, and in both the process that reads the agent never restarts,
so a half-read line never crosses. Ours does restart, so the half line is ours to carry (below).

## Spike (2026-12-17, macOS, `#![forbid(unsafe_code)]`)

Code: `/tmp/cove-spike-exec/src/main.rs` (one file, rustix 1.1 + tokio). Phase A spawns the child, reads, then hands
over and `exec`s itself; phase B adopts.

Handing fds across `exec` without `unsafe` and without leaking:

1. `UnixStream::pair()`; `sendmsg` the child's stdin/stdout as `SCM_RIGHTS`, with the bytes the reader pulled out of the
   pipe but did not consume as the message body.
2. Drop our copies (the kernel holds the ones in flight), `rustix::stdio::dup2_stdin(receiving end)`: fd 0 survives
   `exec` and std treats it as always valid.
3. `exec` (same pid; the CLI stays our child).
4. After `exec`: `recvmsg(rustix::stdio::stdin())` gives `OwnedFd`s, then `dup2_stdin(/dev/null)` closes the socket.
   `tokio::net::unix::pipe::{Receiver,Sender}::from_owned_fd`; the leftover bytes are chained in front of the pipe.
   `rustix::process::waitpid` reaps the child.

Reopening `/dev/fd/N` instead would need no socket, but it dups: the original fd stays open forever (closing it by
number is `unsafe`), and a leaked stdin write end means the CLI never sees EOF, so `close()` would stop working.

Results:

| run | result |
|---|---|
| `sh` child, 3 lines already in the BufReader at handover, 1 written during the gap | same pid 56420 before and after; `{"n":2}` `{"n":3}` crossed as leftover, `{"n":4}` arrived, a write to its stdin after `exec` reached it, reaped with exit 7, nothing left running |
| real `claude -p --input-format stream-json` (haiku), handover right after the Bash `tool_use` of `sleep 6; echo spike-done` | after `exec`: `task_started`, `tool_result "spike-done"`, the final `assistant`, `result` `end_turn`. The turn finished across the restart and the command was not killed |

Not covered yet: a control request in flight at handover (`can_use_tool`, `hook_callback`, `mcp_message`), Linux
(`/proc` is not used by this approach, but `SCM_RIGHTS` and `dup2` need a run there), many sessions at once.

## What the SDK holds, and what must cross

From `../claude-code-agent/src/session.rs` (2026-12-17):

- Pipes live only as boxed `AsyncRead`/`AsyncWrite` in `Transport` (`session.rs:547-553, 749-770`) and std makes them
  close-on-exec. `Transport` must keep the `OwnedFd`s; SCM_RIGHTS makes clearing close-on-exec unnecessary.
- Stdout is read by `LossyLines` over a `BufReader` (`session.rs:2263-2290`); its buffer plus the partial `line` are the
  leftover. `next_line` is cancel-safe, so stopping the reader keeps both.
- Plain data that must cross: `session_id`, `next_request_id` (ids are `req_{n}_{pid}` and the pid survives `exec`, so
  restarting the counter can collide with a late reply: `session.rs:1775-1776`), `initialize_response` (no second
  `initialize`), `cli_version`, `model`, `prompts` in flight (`is_busy`, `host_sent`), `dynamic_grants`, `retire`,
  `include_partial`, the process-tree marker, the record path.
- Closures re-registered by the adopter through `SessionOptions`: hooks (in the same order: ids are positional
  `hook_<i>`, `hooks.rs:128-153`), `can_use_tool`, elicitation, dialogs, stderr, SDK MCP servers.
- The child handle is tokio's; after `exec` it becomes a pid to `waitpid`.
- No API is close: `connect_io` (`session.rs:808-828`) always sends `initialize`; `reconnect` and `DurableSession`
  (`hibernate.rs`) start a new process with `--resume`.

## Design (built 2026-12-17)

**SDK (`../claude-code-agent/src/session.rs`)**: what a live CLI process is.

- `Transport` keeps copies of a spawned CLI's three pipe ends; `close()` drops them before stdin, so EOF still ends
  the CLI.
- `Session::detach() -> (Detached, [OwnedFd; 3])`: gives handlers waiting for a hook or SDK MCP call
  `DETACH_GRACE` (5 s), carries every unanswered CLI request as its raw line, lets the writer drain, stops the reader
  between lines and takes its unread bytes, then stops every task without signalling the CLI.
- `Session::adopt(Detached, fds, opts)`: reads the carried requests and unread bytes before the pipe, so the
  adopter's handlers answer the requests under their old ids; no second `initialize`; the request id counter, the
  prompts in flight, the model and the init response carry over; the exit is a `waitpid` on a plain thread (a
  blocking-pool task would hold up a runtime shutdown for the CLI's lifetime).

**cove-host**

- `crates/cove-host/src/handover.rs`: `give` / `take`, the `SCM_RIGHTS`-over-fd-0 hand-over from the spike.
- `Request::RestartHost { notify, fresh }`: `fresh` (default `false`) stops every CLI instead. `restart_host` (MCP)
  and `cove-host reload --fresh` set it.
- On a keeping restart (`daemon::run`): every session detaches together (`Daemon::detach_all`), the survivors leave
  the `cut_off` list (no "continue" message), `survivors.json` gets each session's `Saved` (the SDK's `Detached`,
  `turn`, seat, status, task tools, flags), the fds go to fd 0, then `exec`.
- On start (`daemon::start`): `survivors.json` is read once and removed, the fds taken, and each session adopts its
  CLI before anything else can start one (`SessionHandle::spawn(.., survivor)`); a CLI that cannot be adopted falls
  back to the startup check.
- `cove-host reload` (and so `scripts/install-host.sh`) asks the running host for this restart and waits for its
  socket to go and come back; a host that is not running or too old is restarted by launchd/systemd instead.
- The app's restart dialog says running sessions keep going.

Checked on a throwaway host (`--no-tailnet`, its own state dir, haiku): a turn running `sleep 15` across
`RestartHost` continued with its `tool_result`, answer and `done`, no "stopped during the turn", same pid; a second
restart with two CLIs (one already adopted once) kept both; `cove-host reload` kept both in 0.9 s; `reload --fresh`
stopped both; SIGTERM afterwards left no `claude` behind. SDK tests: 24 passed.

## Open

1. A permission request pending at the restart is carried and asked again: built, not run (Bash ran without asking
   on this machine even with no setting sources).
2. Prompts queued in a session are still lost on any restart (`Actor::queue`, `session.rs`); `Saved` is where they
   would go.
3. A restart less than a second after another can leave the first start's model probe (`claude -p`) as a zombie
   until the host exits.
4. A crash, `kill -9`, a reboot, `launchctl kickstart -k`, Windows: the CLI cannot be kept; the startup check marks the
   turn (`cove-host stopped during the turn`).
5. Linux: `SCM_RIGHTS` and `dup2` on fd 0 are POSIX, but not run there yet.
6. The `restart.rs` notices still tell a cut-off session to continue; with a keeping restart only sessions that could
   not be detached get one.
