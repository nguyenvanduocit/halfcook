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

Hosts find each other on the tailnet (nodes named `cove-host-…`) and talk directly. The host serves the tools on `127.0.0.1:7444`. Any MCP client on that machine can use them too: `claude mcp add --transport http cove http://127.0.0.1:7444/mcp`. Messages it sends say `From: <host>`; it cannot receive messages or notices, so it uses `wait`.

Trust: any device of your tailnet can already drive a host, and any program on a host's machine can use its endpoint and send as any of its sessions. There are no roles or limits on who messages whom. Update every host together: an older host refuses `send`.
