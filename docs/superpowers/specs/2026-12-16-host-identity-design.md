# cove: host identity and routes — design

Date: 2026-12-16 · Status: approved by the owner in conversation

## Intent

A host is one cove-host process. The app reaches it through one or more routes (the unix socket on this
Mac, the host's tailnet name), so the host's identity must not be a route. Without that, the app lists the
host on this Mac twice: "This Mac" through the socket and `work-mac` through tailnet discovery.

## Goals

- Every host has its own ID. Routes that report the same ID are one host: listed once, one connection.
- The app uses the best route that works, and moves back to a better one when it returns.
- The app keeps no host list: hosts come from the socket on this Mac and from discovery on the tailnet.

## Non-goals

- Host-to-host peers in `cove-host` (`peers.rs`, MCP `hosts`): they already drop themselves by node name.
- Routes other than the socket/pipe and the tailnet (LAN, relay, SSH).

## Anti-goals

- A host that changes identity by accident (an ID created as a side effect of anything but a missing file).
- Two machines merged into one because they share a copied state dir: the ID file is never copied or synced.

## Approaches considered

1. **One connection per host over ranked routes (chosen).** The connection tries the host's routes best
   first; while on a worse route it retries the better ones and moves when one connects (Syncthing's rule).
   Two route kinds with a fixed order (socket before tailnet) need no latency probing.
2. One connection per route, using the best live one (Paseo). Instant switching, but double connections and
   session streams that must move between connections mid-stream: more than two routes justify.
3. Keep host names as keys and merge names that report the same ID. Keeps "host = name", so the next route
   repeats the problem; two connections stay open.

Prior art read: Paseo (`server-id` file, records keyed by ID with many connections, mismatched ID refused),
Rex (`host-id` UUID file, ordered endpoints, last good first), Syncthing (ranked transports, upgrade while
connected), Moonlight (host UUID, refuses an address answering with another UUID, offline after 2 failed
rounds).

## Design

### Host

- `host-id` in the state dir: a ULID (the ID type cove already uses), created only when the file is missing,
  written atomically. An unreadable file is an error at start, not a new ID.
- `Hello`'s reply carries `host: HostInfo { id, name, tailnet }`: the ID, the machine name for display, and
  the host's tailnet node name when it serves the tailnet. The field is optional, so an older host still
  answers and an older client ignores it.

### Client connection (`cove-net`)

- `Control::connect` returns the `HostInfo` from `Hello`. A connection expecting ID X that hears Y is closed
  and that route is detached from the host.
- `Resilient` holds the host's routes in rank order (socket/pipe, then tailnet) and can gain routes while it
  runs. It connects on the best route that answers; while on a worse route it retries the better ones and
  switches when one connects. Session data connections use the dialer of the current control connection.

### App (`cove`)

- Routes come from the socket on this Mac and from the app's own tailnet node (`Node::peers()`, names
  starting `cove-host-`). `discover.rs` and its `tailscale status --json` call go.
- A route whose host ID is unknown is reached once to learn it. A route that reports a known ID joins that
  host. The local host's `HostInfo.tailnet` is joined to it without dialing.
- Hosts are keyed by ID. A tailnet host not reached yet is keyed by its route name until it answers.
  An older host without an ID stays keyed by its route name.
- Label: "This Mac" for the host with the socket route, else `HostInfo.name`, else the route name without
  `cove-host-`.
- A host shows offline after 2 failed connection rounds, not on the first drop.
- "Add host by name" and `Remembered.hosts` go. `last_session` stores (host ID, session ID); one that matches
  no host is ignored.

## Left to the builder

- Retry interval for the better route (a few seconds; the socket returns as fast as the host restarts).
- How the network thread tells the UI that a host key changed from a route name to an ID.
