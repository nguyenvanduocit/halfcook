# Network check (Task 2), 2026-12-15

`net_echo` between the MacBook (`cove-echo-client-macbook`) and mac-mini (`cove-echo-mac`),
both embedded tailscale-rs nodes (rev 850e4b7), release build.

| Run | Delivered | Control round trip p50 | Prompt → event p50 | p95 | max |
|---|---|---|---|---|---|
| 200 prompts | 200/200 in order | — | 232 ms | 240 ms | 752 ms |
| 50 prompts | 50/50 in order | 207 ms | 208 ms | 220 ms | 410 ms |
| 600 prompts (2 min) | 600/600 in order | 210 ms | 209 ms | 218 ms | 661 ms |
| unix socket, local | 200/200 in order | — | 26 µs | 63 µs | 135 µs |

Control connect: 2.0–2.5 s (includes the peer lookup and the TCP handshake through the relay).

**Target p50 ≤ 50 ms not met.** The system Tailscale path MacBook → mac-mini is direct at 18 ms
(`tailscale ping mac-mini`). The tailscale-rs nodes keep sending disco "call me maybe" pings
(debug log: `ts_runtime::disco: sent callmemaybe response ping`) but never switch to a direct path, so every
packet goes through a DERP relay. The latency is the relay's, not cove's: the same code over the unix socket
answers in microseconds.

Unix socket refuses a plain HTTP request on `/api/control`: `400` (missing subprotocol), socket mode `srw-------`.
