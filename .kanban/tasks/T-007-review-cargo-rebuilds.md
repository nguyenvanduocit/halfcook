# T-007: Review Cargo rebuilds
> Assess build time and cache reuse using existing artifacts.
- **priority**: medium
- **effort**: S
- **completed**: 2026-12-16

## Criteria
- [x] Scenario: Distinguish expensive partial builds from full rebuilds
  - Given the existing Cargo timings and staged manifest
  - When comparing fresh units and chatcn dependency inputs
  - Then the review identifies the slow units and the effect of the feature change
  - Proof: 2026-12-16, target/cargo-timings reports 174850 and 193528 show 630/631 and 624/632 fresh. Debug chatcn fingerprints 868212a4e4e713ca and 545dce19e1cfcc51 show 6 and 18 features. Their dep-info lists 166 and 381 Rust files.

- [x] Scenario: Identify which Rust build practices apply to Cove
  - Given the app and host dependency graphs and historical compiler versions
  - When comparing local toolchains and the feature sets selected for each package
  - Then the review distinguishes compiler drift, feature differences and worktree reuse
  - Proof: 2026-12-16, shell cargo and rustc report Homebrew 1.95.0. Rustup and all four timestamped timing reports use 1.99.1. Both toolchains gave identical output for each package with `cargo tree --offline --locked -p <package> -e normal,build --prefix none --format '{p}|{f}'`. Grouping feature sets by package after removing repeat markers showed 26 differences among 315 shared packages, including serde_json and rustls. These are potential variants, not measured rebuild counts.
  - References: [Zed profiles](https://github.com/zed-industries/zed/blob/main/Cargo.toml), [rust-analyzer profiles](https://github.com/rust-lang/rust-analyzer/blob/master/Cargo.toml), [Cargo fingerprints](https://doc.rust-lang.org/cargo/faq.html), [Hakari](https://docs.rs/cargo-hakari/latest/cargo_hakari/about/index.html), [Kache](https://ninja.kunobi.com/docs/kache).

- [x] Scenario: Repeat the audit across Rust projects
  - Given Cove timings and a disposable single-package Rust project
  - When running the user-level rust-build-audit scanner twice and changing a fixture feature
  - Then unchanged graphs remain stable and the fixture reports one changed package
  - Proof: 2026-12-16, scan.py found 26/315 shared labels with differing features and zero changes between consecutive Cove snapshots. Timing 193528 shows chatcn at 114.35–277.67s. The fixture detected one changed feature set and events.py distinguished a new artifact from a fresh one.

- [x] Scenario: Distinguish development dependency edges from build edges
  - Given the same Cove checkout and scripts/cargo entry point
  - When comparing the default graph to --include-dev with explicit --contrast
  - Then the audit labels the selection change and identifies newly visible packages
  - Proof: 2026-12-16, rust-build-audit found 26/315 versus 30/316 differing shared labels. The app added tempfile and the host added reqwest, tempfile and tower-http. Five feature selections passed in an offline fixture. These are graph observations only.

## Next
Review complete. Before benchmarking, confirm terminal, editor and agents use the pinned compiler. Measure repeated dev-app builds separately from feature switches and fresh worktrees.
