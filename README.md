# mobile-sync-core

A zero-dependency Rust core for deterministic offline sync and conflict resolution shared across native iOS (Swift/SwiftUI) and Android (Kotlin/Jetpack Compose) mobile clients.

## Why it exists

When iOS and Android re-implement offline mutation queues, conflict resolution, and tombstone pruning separately, platforms drift: duplicate retries overwrite newer edits, out-of-order updates drop user data, and stale deletes resurrect records. `mobile-sync-core` keeps one testable state engine in Rust behind thin Swift and Kotlin adapter contracts.

## Measured Eval (`cargo test -- --nocapture`)

Fixed 12-case conflict/retry/tombstone eval suite (`tests/sync_core.rs`):

| Implementation | Passing Cases | Notes |
|---|---:|---|
| Naive last-arrival overwrite (`BTreeMap::insert`) | 5 / 12 | Drops newer edits, loses ties, resurrects deleted items |
| `mobile-sync-core` (`SyncStore::apply`) | 12 / 12 | Commutative Lamport LWW, dedup, rollback-safe persist hook (2,000 mutations applied in 9.69 ms) |

## Quick Start

```bash
cargo test -- --nocapture
```

## Covered Packs & Targets

| Component | Path | Role |
|---|---|---|
| Core Rust crate | `src/lib.rs` | `SyncStore`, `validate_mutation`, `wins`, `compact_tombstones`, `state_fingerprint` |
| Sync rules pack | `packs/sync/rules.json` | Data-driven conflict, idempotency, tombstone, and rollback policy clauses |
| Provenance lock | `sources.lock.json` | Pins active rule pack dates |
| iOS contract | `adapters/ios/SyncAdapter.swift` | Thin Swift protocol matching the core surface |
| Android contract | `adapters/android/SyncAdapter.kt` | Thin Kotlin interface matching the core surface |
| Eval & tests | `tests/sync_core.rs` | 7 named tests (normal+replay, empty, malformed, boundary, rollback, commutativity, 12-case eval + throughput) |

## Limits

- Pure in-memory engine with a pre-mutation `persist_hook`; UniFFI codegen, SQLite persistence bindings, encryption-at-rest, and network transport layers are not included yet.
