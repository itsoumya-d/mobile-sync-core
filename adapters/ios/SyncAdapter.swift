import Foundation

/// Thin Swift contract mirroring `mobile_sync_core::SyncStore` (e.g. via UniFFI bindings).
public struct SyncRecord: Equatable, Codable {
    public let id: String
    public let payload: String
    public let lamport: UInt64
    public let deviceId: String
    public let deleted: Bool
}

public protocol MobileSyncEngine {
    func apply(mutationId: String, record: SyncRecord) throws -> SyncRecord
    func compactTombstones(minSafeClock: UInt64) -> Int
    func stateFingerprint() -> UInt64
}
