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

## Shared Delta-State CRDT Core (`src/delta_crdt.rs`)

`ReplicaNode`, `VersionVector`, `DeltaBatch`, `encode_delta`, and `decode_delta` add a zero-dependency cross-platform delta-sync layer for desktop, mobile, and backend replicas directly on top of `SyncStore`, with strict bounded length-prefixed wire framing and atomic rollback on `persist_hook` failure.

```bash
cargo test --test delta_crdt -- --nocapture
```

Measured by `crdt_aci_properties_and_delta_byte_savings` on a 100-record state after 1 edit: full snapshot wire size **`5,733 bytes`** -> delta wire size **`100 bytes`** (`57.3x` smaller, `98.3%` reduction). Limits: uses LWW whole-record conflict resolution rather than character-level text CRDTs or encrypted transport framing.

## Cross-Platform Plugin Bridge & Health Check (`src/platform_bridge_health.rs`)

`evaluate_platform_bridge_health(contract, reports, probe)` verifies that Flutter/Dart, iOS (Swift), and Android (Kotlin) adapters share the same plugin contract version, required methods, and `SyncStore::state_fingerprint()`, while enforcing p95 frame-time, crash-free rate, and sync-lag budgets with an injectable fail-closed platform probe.

```bash
cargo test --test platform_bridge_health -- --nocapture
```

Measured on the 10-case fixed eval suite (`tests/platform_bridge_health.rs`): naive pass-through check **`3 / 10`** -> `evaluate_platform_bridge_health` **`10 / 10`** (`7 / 7` tests passing, zero external dependencies). Limits: evaluates reported telemetry snapshots and adapter metadata; does not invoke live Flutter `MethodChannel`, Xcode, or Gradle builds directly.

## Limits

- Pure in-memory engine with a pre-mutation `persist_hook`; UniFFI codegen, SQLite persistence bindings, encryption-at-rest, and network transport layers are not included yet.

## Verify-and-Repair Loop (`src/verify_repair.rs`)

Scores any `ApplyOutcome` from `0` to `100` against declarative `rubric.json` (`pass_threshold: 80`, `max_rounds: 3`), applies only mechanical fixes, appends one JSONL line per round to a ledger, and escalates non-mechanical faults (`duplicate_consistency`) to `human_issues` without mutating them.

| Check ID | Weight | Mechanical | Rule |
|---|---:|---|---|
| `id_format` | 20 | Yes | `mutation_id`, `record.id`, `record.device_id` trimmed, non-blank, `<= 128` bytes |
| `clock_monotonic` | 20 | Yes | `outcome.clock >= outcome.winner.lamport` |
| `tombstone_empty_payload` | 20 | Yes | `deleted == true` requires empty `payload` |
| `payload_size_bounds` | 20 | Yes | `payload.len() <= 65536` bytes (truncated on UTF-8 char boundary) |
| `duplicate_consistency` | 20 | No | `!(duplicate && applied)` (escalated to human review; never auto-repaired) |

```bash
cargo test --test verify_repair -- --nocapture
```

Measured before -> after:
- Mechanical fixture (untrimmed IDs, stale clock `2 < 10`, oversized tombstone payload): **`20 / 100` -> `100 / 100`** (`1` round, JSONL ledger line written).
- Non-mechanical fixture (`duplicate=true, applied=true`): **`80 / 100` -> `80 / 100`** (left untouched, `human_issues=["duplicate_consistency"]`).

Limits: parses the declarative flat check schema in `rubric.json` using Rust stdlib without arbitrary nested JSON expressions or automated resolution of state-machine conflicts.
