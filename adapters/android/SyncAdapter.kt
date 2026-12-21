package dev.mobilesync.adapter

/** Thin Kotlin contract mirroring `mobile_sync_core::SyncStore` (e.g. via UniFFI bindings). */
data class SyncRecord(
    val id: String,
    val payload: String,
    val lamport: ULong,
    val deviceId: String,
    val deleted: Boolean,
)

interface MobileSyncEngine {
    fun apply(mutationId: String, record: SyncRecord): SyncRecord
    fun compactTombstones(minSafeClock: ULong): Int
    fun stateFingerprint(): ULong
}
