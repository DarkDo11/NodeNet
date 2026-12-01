# NodeNet performance corrections

The user authorized fixing every issue identified by the source audit and live profiling, followed by a separate regression review. The live application remains untouched during development.

## Approach

Keep Tauri, React, Zustand, Recharts and the existing metrics history format. Fix repeated work at its source: incremental metrics transport/persistence, shared monitor reads, narrow UI subscriptions, bounded concurrency and output. Replacing the UI framework or migrating all data to a database would add unrelated migration risk.

## Required behavior

- Preserve existing servers, secrets, SSH host checks, all metric history, daily backup/recovery and the two-year retention policy.
- Avoid formatting dates per stored metric. Format only visible labels with reused Intl formatters; prepare chart data only on Dashboard and cap the output at 800 points.
- Load baseline history once, subsequently transfer deltas. Persist newly collected points without serializing every server's history in the WebView. Serialize disk work, avoid writing unchanged snapshots, and retain durability if the app exits.
- Monitor status/latest reads share immutable history or a compact latest-point index, never clone all history for every server. Share in-flight refreshes, bound waits, and avoid retry storms on monitor failure.
- Prevent overlapping frontend loads and global panel refreshes; share duplicate inbounds/client loads. Avoid default collection of hidden-tab client lists and repeated refreshes during server reordering.
- Prevent unrelated store changes from rerendering expensive views. Avoid repeated chart mount animations, per-card backdrop blurs, and unbounded lists in the DOM.
- SSH and panel session/tunnel creation share in-flight work per destination without holding a global lock over network waits. Do not retry deterministic command failures. Bound mass panel reset concurrency and reuse the already loaded clients.
- Batch streamed output, bound retained output, and stop the local streaming task on explicit cancellation. Preserve the behavior of terminal reconnect, UTF-8 and final output flushing. Do not silently cancel a remote install merely because a modal closes; offer an explicit cancel action if cancellation would change that behavior.
- Preserve the backend alert poller while UI polling pauses for hidden windows. Reuse collected metrics and inbounds to eliminate redundant SSH and panel operations.

## Validation

Add meaningful regression tests for history merge/backfill, delta persistence/recovery, retention and offline markers, concurrent refreshes, failure cleanup, bounded output/concurrency, and list rendering. Run TypeScript, unit tests, frontend production build, Rust tests and checks. Repeat deterministic CPU microbenchmarks on the same synthetic fixtures. A fresh reviewer evaluates the entire final diff after implementation; every material regression is corrected and reverified before handoff.

## Constraints

Do not connect to user servers in tests, read passwords, restart or replace the running app, publish, or push. Work in /tmp/nodenet-performance-worktree and transfer the verified patch into the user's checkout. Keep version 0.8.16. All tests use synthetic data and temporary directories.
