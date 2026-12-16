# Development builds

Use Rustup with the toolchain in `rust-toolchain.toml`. Run these commands from the repository root.

```sh
scripts/cargo check -p cove
scripts/cargo test -p cove-layout
scripts/cargo build --locked -p cove --profile dev-app
```

The wrapper puts the selected toolchain first for the command and its children. This matters when Homebrew comes before Rustup in PATH. Check the editor's own Cargo and rustc versions too. The wrapper leaves shell and IDE settings alone. The macOS installer uses the same wrapper.

The dev-app profile leaves most dependencies at optimization level 1. Cove and cove-net use level 0. Release settings are unchanged. Switching profiles or changing compilers can cost a full build. Keep a separate target per active worktree so long builds do not queue behind one build directory lock.

## Edit the UI library locally

Use a checkout containing the coding-agent feature and the current scroll API. Paths are relative to the Cove root or absolute.

```sh
COVE_SHADCN_PATH=../shadcn-rs scripts/cargo check -p cove
COVE_SHADCN_PATH=../shadcn-rs scripts/cargo build --profile dev-app -p cove
```

The wrapper patches gui and shadcn together. Cargo follows their internal path dependencies. A disposable copy of Cargo.lock accepts the changed sources. Omit --locked and --frozen for this mode. Switching to local paths requires an initial compile. Subsequent edits can use incremental compilation. `scripts/install-app.sh dev` (dev-a, dev-b) sets COVE_SHADCN_PATH=../shadcn-rs when it is unset; `release` clears it and builds the committed graph. Keep the two Git revisions together when updating the pin.

## Diagnose a slow build

Run twice in an idle worktree, using the same profile, compiler and features. Keep the first timing report. Avoid cleaning the target. Use a single job at low priority on a shared machine.

```sh
CARGO_LOG=cargo::core::compiler::fingerprint=info nice -n 15 scripts/cargo build --locked --offline -j1 -p cove --profile dev-app --timings
scripts/cargo tree --locked -p cove -e features -i shadcn
```

Use offline mode after fetching dependencies. Inspect the timestamped reports in target/cargo-timings and compare built units with fresh units. A wait for the package cache can occur even with separate targets. Avoid running several cold builds at the same time.

## Measurements on Apple Silicon, 2026-12-16

### Profile trials

Single observations with Rust 1.99.1, isolated APFS copies and one Cargo job per build. Some runs overlapped other low-priority work. Small edits added an anonymous constant in a disposable copy. They measure invalidation and linking, not a substantial implementation change.

| Experiment | Wall time | Observation |
| --- | ---: | --- |
| App edit, level 1 then level 0 | 3.58 / 3.16 s | Only cove |
| Layout edit | 3.66 s | cove-layout and cove |
| Network edit, level 1 then level 0 | 71.89 / 6.83 s | cove-net and cove, different incremental histories |
| Protocol edit | 19.10 s | cove-proto, cove-net and cove |
| Host edit, test --workspace --lib --no-run | 4.45 s | Only cove-host |

The app and host share 315 packages. Their normal and build graphs differ in feature sets for 26 of them. Compared with building the workspace together, the host differs on 22 packages and the client on four. A workspace-wide feature union would expand the host graph. Keep it separate until repeated switches demonstrate a benefit.

On the earlier app, cargo-llvm-lines counted 1,047,814 IR lines. The largest function accounted for about 0.14%. The tool forced one codegen unit and reported a stripping warning. These results alone give little reason to split a specific function into a new crate.

### Worktree cache trial

The small fixture used cove-layout with serde and its derive dependencies in two independent directories. Each tool had a separate cache. The numbers below do not predict full GUI build time.

| Tool | First build | Second directory | Warm repeat |
| --- | ---: | ---: | ---: |
| Cargo | 6.22 s | 4.95 s | 0.03 s |
| sccache 0.19.0 | 4.88 s | 3.94 s | 0.03 s |
| Kache 2.5.1 | 8.38 s | 0.16 s | 0.03 s |
| mbx 2.2.0 | 6.85 s | 3.66 s | 0.07 s |
| Mitts 0.5.27 | 6.33 s | 0.61 s | <0.01 s |

Mitts required removing unused workspace path entries from the reduced fixture. Three additional simultaneous Kache builds took 2.20, 0.40 and 0.40 seconds, including short package-cache waits. Kache is worth testing in a new worktree. For a trial with Kache already installed, run `scripts/cargo --config 'build.rustc-wrapper="kache"' build -p cove-layout` in a new worktree. The project enables no compiler cache by default. Changing wrappers on a warm tree can cause a large rebuild.

Optimizing syn, quote and proc-macro2 at level 3 on the fixture took 15.05 s to prepare and 0.21 s for an edit. The default took 7.75 s and 0.17 s. The project keeps the default.

## Nightly build analysis

Use `scripts/cargo-analysis` to diagnose rebuilds with an already installed Rustup nightly. This opt-in wrapper uses the pinned dependency graph offline and stores outputs under `target/audit-nightly`. Normal `scripts/cargo` still uses the project toolchain. Cargo also keeps session logs with command arguments under `$CARGO_HOME/log` (normally `~/.cargo/log`). Keep them local.

```sh
scripts/cargo-analysis build -p cove-layout --profile dev-app -j1
scripts/cargo-analysis build -p cove-layout --profile dev-app -j1
scripts/cargo-analysis report sessions
scripts/cargo-analysis report rebuilds
scripts/cargo-analysis report timings
```

Append `--id SESSION` to either of the last two commands to inspect a specific run. The default selects the latest session for this workspace. Run the first two commands with the same flags. Compare with a third run after an edit and inspect root causes separately from cascading rebuilds. The wrapper enables both the unstable flag and metric collection. These reports cannot reconstruct earlier stable builds. Use the stable workflow above for the pinned compiler.

## Host tests and profile trials

The host integration suites share one executable. Run `scripts/cargo test -p cove-host --test integration` for all four. Append `session::`, `agents::`, `daemon::` or `mcp::` to filter. The former separate test target names are now module names.

On 2026-12-16, the same 49 cases were discovered before and after grouping. With warmed dependencies, two jobs and all four module timestamps changed, three separate-target runs took 2.085, 1.909 and 1.672 seconds. The grouped runs took 0.867, 0.837 and 0.857 seconds. Executables totaled 353,440,992 and 115,271,216 bytes respectively. This measures rebuilding all four suites. Single-module edits can have a different tradeoff.

Extracting the concrete MCP result conversion reduced the dev host library from 382,544 to 382,242 IR lines in cargo-llvm-lines. This is a code generation observation only.

For a pinned profile trial, repeat each command after equivalent edits in a disposable copy. Prime each directory independently. Keep release builds unchanged.

```sh
scripts/cargo build --frozen -j1 -p cove-layout --profile dev-app --target-dir target/base
scripts/cargo --config profile.dev-app.package.cove-layout.opt-level=0 build --frozen -j1 -p cove-layout --profile dev-app --target-dir target/level0
scripts/cargo --config 'profile.dev-app.lto="off"' build --frozen -j1 -p cove-layout --profile dev-app --target-dir target/off
```

Three warm edits to an anonymous constant in each arm had medians of 0.233, 0.239 and 0.225 seconds respectively. Other work overlapped the trials. Keep the current defaults given the small differences and absence of a full app runtime comparison.
