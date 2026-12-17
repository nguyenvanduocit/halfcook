# Agents talking to each other

Every session runs with the `cove` MCP tools, so a Claude session can find and reach sessions on any host, with or without the app open:

| Tool | Does |
|---|---|
| `whoami` | your own address, host, project and title |
| `hosts` | this host and the other hosts on the tailnet, with whether each answers |
| `query_projects`, `query_sessions` | projects and sessions of every host at once, with filters (host, project, status, archived, text), sort, order and pages; hosts that do not answer are named in `failed_hosts` |
| `create_project`, `delete_project` | add or remove a project on a host |
| `create_session`, `rename_session`, `archive_session`, `unarchive_session`, `delete_session` | manage a session on any host |
| `send` | a message to a session; it arrives as a prompt starting with `From: <host>/<session>`, at once if that session is idle, after its current turn otherwise. With `watch`, the sender gets notices until that session has nothing left running |
| `watch`, `unwatch` | get notices about a session until `unwatch` |
| `status`, `wait` | a session's status, or block until it changes (default: until it is no longer running) |
| `result`, `transcript` | the last turn's text, or recent turns |
| `interrupt` | stop a session's turn (its queued prompts, including messages others sent it, are dropped) |

A session's address is `<host>/<session>`; `whoami` and `query_sessions` show it. `send` returns only that the message was accepted. Read the other session, wait for it, let it send you something, or watch it. A notice arrives as a prompt `From: <your host>` and names the session: it finished, ended with an error such as `auth expired` or `rate limited`, waits for an answer, or stopped. A notice also comes when the connection to its host drops and when it comes back. The watch runs on the watcher's host, so a lost connection is still reported. A session reports idle only once its queued prompts and account resends are done, so a notice never comes between two turns. A notice that ends the session's work sums up what it did since your last notice: one line when in that span it sent you a message that went through (you have its answer; `result` gives its last turn's text), else how its last turn closed, meaning the text after that turn's last tool call, then the turn's errors. A queued turn ahead of yours is not included.

## Terminals

Sessions can also use the terminals of any host, the same terminals people open from a project in the sidebar:

| Tool | Does |
|---|---|
| `terminals` | the terminals of every host (or of `host`), of every project (or of `project`), each with its address `<host>/<terminal>`, project, title, folder and status |
| `open_terminal`, `close_terminal` | start a login shell in a project's folder (or in `folder` under it) and get its address; hang it up and remove it |
| `terminal_input` | type `text` (a `\n` is Enter), then `keys` by name: `enter tab esc backspace up down left right home end pageup pagedown delete ctrl-<letter> alt-<character>`, sent the way the program in the terminal expects them |
| `terminal_screen` | the screen as text lines (trailing blanks trimmed), the cursor, title, folder, status and size; `scrollback` adds up to that many lines from above (at most 10 000) |
| `terminal_wait` | block until the screen matches the regular expression `pattern`, no output came for `quiet_ms` counted from the start of the call (default 500 without `pattern`; with `pattern` there is no default, so the wait ends only on a match, the shell's exit or the timeout), the shell exits or `timeout_ms` passes (default 30 000, at most 600 000); answers like `terminal_screen` plus `reason` (`matched`, `quiet`, `exited`, `timeout`) |
| `terminal_processes`, `kill_terminal_process` | the terminal's shell (depth 0) and every process under it, with pid, CPU, memory and running time; end one of them by `pid` (SIGTERM, then a kill after 5 s; Windows terminates it), as Kill in the terminal's Processes tab does. The shell itself and a pid outside its tree are refused |

A terminal an agent opens is an ordinary terminal: it shows in the project's sidebar, and anyone can watch it or type along. An agent's typing does not take the terminal's size from an app that shows it. There is no list of allowed commands and no owner: whoever can reach a host can use all of its terminals. `terminal_input` returns once the input is written; follow it with `terminal_wait` and read the result. The screen also holds the echo of what was typed and earlier output, so wait on a `pattern` only the new output matches (the shell's prompt on the last line, or a marker the command prints), or on quiet. An older host refuses `terminal_input` and `terminal_screen`.

Hosts find each other on the tailnet (nodes named `cove-host-…`) and talk directly. The host serves the tools on `127.0.0.1:7444`. Any MCP client on that machine can use them too: `claude mcp add --transport http cove http://127.0.0.1:7444/mcp`. Messages it sends say `From: <host>`; it cannot receive messages or notices, so it uses `wait`.

Trust: any device of your tailnet can already drive a host, and any program on a host's machine can use its endpoint and send as any of its sessions. There are no roles or limits on who messages whom. Update every host together: an older host refuses `send`.
