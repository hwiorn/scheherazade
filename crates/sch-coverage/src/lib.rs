//! Test impact from real executions: record which functions each test ran (`test_cover` table),
//! then turn a diff into the tests it needs. Modelled on FalkorDB/Auryn's `coverage collect` /
//! `tests-for` (MIT); re-implemented, nothing copied.
//!
//! Public entry points: [`select::tests_for`] (read-only), [`store::ingest`], the collectors in
//! [`collect`], and the pure parsers in [`formats`].
//!
//! Granularity is stored per row (`test` = one test; `file` = one test file, every test of the file
//! merged) so a consumer knows how finely the selection is bounded.
//!
//! Chosen limits (not covered): coverage of code that runs at import time, outside any test, is not
//! attributed (Auryn flags it and runs every test); a renamed function is a new function (Auryn
//! follows renames by body hash); test failures are not tracked (a failing pytest run still ingests,
//! only an unusable run is refused); there is no built-in Cargo/Go/Jest/Vitest/JUnit driver (use
//! the `command` runner or `lcov-dir`); tests run sequentially.
//!
//! Recipes for `--runner command`, which runs one test at a time and expects a coverage file in
//! `{coverage_out}` in any supported format:
//!   * Go: list `go test -list . ./...`, run one test with `-run '^{id}$' -coverprofile={coverage_out}`.
//!   * Cargo: list `cargo test -- --list`, run with `cargo llvm-cov --lcov --output-path {coverage_out} -- {id}`.
//!   * Jest/Vitest: list test files (`jest --listTests`), run one file with `--coverage
//!     --coverageReporters=lcov` and copy `coverage/lcov.info` to `{coverage_out}`; use
//!     `--granularity file`.

pub mod collect;
pub mod diff;
pub mod formats;
pub mod model;
pub mod select;
pub mod store;
