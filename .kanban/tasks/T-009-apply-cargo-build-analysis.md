# T-009: Apply Cargo build analysis
> Record Cargo sessions and verify build optimizations on isolated workloads.
- **priority**: medium
- **effort**: M
- **completed**: 2026-12-16

## Criteria
- [x] Scenario: Diagnose a repeated build
  - Given an installed nightly and cached Cove dependencies
  - When recording two layout builds
  - Then sessions, timings and rebuilds identify the warm run and regular Cargo stays pinned
  - Proof: 2026-12-16, scripts/cargo-analysis report sessions, timings and rebuilds showed 16 new at 072950791 and 16 cached at 072957037. A disposable edit identified lib.rs with one rebuild. scripts/cargo -V stayed 1.99.1.
- [x] Scenario: Assess host tests and compiler options
  - Given isolated host and layout copies
  - When measuring test grouping, generic code, optimization and LTO
  - Then the retained changes have measurements and test evidence
  - Proof: 2026-12-16, docs/builds.md records the host IR change, integration rebuild median 1.909 to 0.857 seconds and three layout profile trials. scripts/cargo test --frozen -p cove-host -j2 passed 29 unit and 49 integration tests.

## Next
Complete. Recheck full app interaction and linking before changing dev-app defaults.
