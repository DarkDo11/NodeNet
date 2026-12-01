# NodeNet Performance Fixes Implementation Plan

> **For agentic workers:** Use test-driven implementation with independent file ownership. The user explicitly requested implementation now and a separate regression review afterward.

**Goal:** Remove the measured history-processing stalls and all other confirmed audit inefficiencies without losing data or changing server operations.

**Architecture:** Preserve the current stack and on-disk history compatibility. Separate baseline loading from delta synchronization, make repeated work incremental, share concurrent network setup, and isolate expensive rendering.

**Tech Stack:** Rust/Tokio/Tauri, TypeScript/React/Zustand/Recharts; Vitest for frontend regressions and Rust unit/integration tests.

**Spec:** ../specs/2026-12-01-performance-design.md

## Global Constraints

- Keep version 0.8.16 and existing history, backups, secrets and host verification.
- No user-server traffic in tests; synthetic inputs and temporary storage only.
- No changes to the installed/running app, no publish/push.
- Owner scopes below prevent concurrent edits; coordinate new IPC names before using them.
- Root owns package.json/pnpm-lock.yaml, App/UI files, serverStore and threeXStore. Agents must not commit shared work or edit another owner's files.

## Review Focus

- Concurrent baseline, delta and live samples must not overwrite or duplicate history.
- Offline points, aggregate offlineEvents, cumulative counters and retention boundaries must survive reaggregation/restart.
- Failed or cancelled setup must clear in-flight state and permit later successful reconnects.
- A hidden window must stop expensive UI work while monitoring/alerts continue.
- Streaming cancellation must not trigger repeated destructive commands or truncate final output silently.

### Task 1: Backend metrics and alerts

**Owner files:** src-tauri/src/{commands,monitor,metrics,alerts,main}.rs; optional new metrics persistence module.

**Interfaces:** `load_metrics_cache(app, since: Option<HashMap<String,i64>>) -> Value` returns full baseline for None and only newer points for Some. `append_metrics_cache(app, cache: Value) -> Result<(),String>` accepts newly collected points keyed by server. Existing save command remains compatible. Register new commands in main.rs. Coordinate any deviation with root/frontend owner before coding.

- [x] Add failing tests for overlap/backfill, empty delta/no writes, journal recovery or equivalent durable incremental persistence, immutable snapshot sharing, concurrent failure/success and retention/offline markers.
- [x] Replace per-ping full-history clones with shared snapshots/latest index; do not retain the global lock through network waits. Share refresh results and bound failures.
- [x] Cache the local baseline in memory and persist new points durably without full-file rewrites on each sample; compact/checkpoint and backup safely. Offload expensive serialization/parsing from async workers.
- [x] Eliminate repeated ping/metrics collection and per-inbound reads in the alert loop where the existing response already contains clients.
- [x] Run targeted Rust tests then full Rust suite; report actual commands and limitations.

### Task 2: Frontend metrics

**Owner files:** src/stores/metricsStore.ts; new src/lib/metrics*.ts; matching tests.

**Interfaces:** Consume Task 1's optional `since` and `append_metrics_cache` contract. `loadMetricsCache` remains callable without arguments; add `syncMetricsCache` if useful to make mount loading local-only and scheduled sync explicit, coordinating with root. Keep current public store API used by App unless coordinated.

- [x] Add failing Vitest tests for duplicate/in-flight loads, late baseline vs live sample, newer/older overlap, incremental IPC payload, retention and aggregate offline events, <=800 render points.
- [x] Remove per-point date formatting and quadratic bucket copies. Reuse formatters for any remaining visible labels; preserve rates/offline semantics.
- [x] Initial baseline once, later delta loads; retain unchanged history references. No full-cache save/trim on each sample. Apply retention efficiently and avoid rebuilding unchanged old buckets.
- [x] Run targeted unit tests, TypeScript and same-data microbenchmark. Do not edit package.json; root supplies Vitest.

### Task 3: SSH/panel/streaming lifecycle

**Owner files:** src-tauri/src/{ssh,three_x_ui,terminal}.rs; src/components/CommandOutputModal.tsx; matching tests/new helpers.

**Interfaces:** If explicit streaming cancel is introduced, expose a public tauri command in ssh.rs and notify root to register it in main.rs; avoid editing commands.rs/main.rs concurrently. Keep command event payload compatible and final output ordered.

- [x] Add failing tests for per-key single-flight, failure cleanup, unrelated-key concurrency, deterministic SSH error classification, bounded reset fan-out, chunked UTF-8 output and bounded buffers.
- [x] Share SSH master creation, liveness checks and panel login/tunnel setup per key; remove global lock over network operations. Handle invalidation/reaping races.
- [x] Bound mass reset parallelism, reuse client emails from the initial response, avoid unsupported endpoint repetition where feasible.
- [x] Retry only safe transient operations, preserve install/update semantics; batch terminal/command output and bound retained strings. Add explicit cancellation with cleanup and time limits.
- [x] Run Rust tests/frontend checks as applicable. Do not access user servers or secrets.

### Task 4: UI and store isolation

**Owner:** root. Files App.tsx, Dashboard/MetricChart/Sidebar/Clients/EventsLog/TerminalView and CSS, serverStore/threeXStore/eventsStore, shared list/poll helpers and tests.

- [x] Establish baseline TypeScript/build/Rust results and frontend unit-test tooling.
- [x] Add tests for serial polling cleanup, stable view selection, duplicate panel loads, bounded list DOM and formatter behavior.
- [x] Narrow Zustand subscriptions, memoize expensive boundaries/stabilize props, prepare selected history only on Dashboard, pause UI timers while hidden.
- [x] Batch ping results, share global panel/inbounds/client requests, defer client loads to client view and key refresh dependencies by server identity rather than drag order.
- [x] Paginate/virtualize long lists, reduce per-card blur and repeated entry animations while keeping navigation and list actions functional.
- [x] Run unit tests, TypeScript and production build.

### Task 5: Verification and independent regression review

- [x] Run full frontend/Rust suites, production build, formatting and diff checks; measure synthetic metrics preprocessing before/after.
- [x] Save full diff and evidence; dispatch fresh reviewers for regression/data integrity and concurrency/UI lifecycles, independent of implementers.
- [x] Reproduce each material finding with a failing test, correct it and rerun relevant checks plus full suite.
- [x] Transfer the verified patch into /Users/darkdoll/Documents/NodeNet, verify the transferred files match and run checks there. Report changes, measured gains, review result and runtime verification limits.
