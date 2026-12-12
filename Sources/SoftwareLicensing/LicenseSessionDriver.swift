import Foundation

/// A host-visible Rust reply and its optional opaque secure-storage record.
public struct LicenseSessionReply: Sendable {
  public let metadata: Data
  public let persistenceRecord: Data?

  public init(metadata: Data, persistenceRecord: Data?) {
    self.metadata = metadata
    self.persistenceRecord = persistenceRecord
  }
}

/// Host bridge for a Rust session that executes its own provider effects.
/// Use the command and reply JSON of `software_licensing::Session`, with
/// provider effects represented as `{ "kind": "provider", "id": ... }`.
/// Persistence effects identify the write by ID and supply the record separately.
@MainActor
public protocol LicenseSessionDriver: AnyObject {
  func dispatch(_ command: Data) throws -> LicenseSessionReply
  func stageStoredRecord(_ record: Data) throws

  /// A completed effect is awaiting a valid clock sample.
  var hasCompletion: Bool { get }

  /// Wait for the native reply to be retained by the session. Forward task
  /// cancellation to the provider without abandoning the reply. An already
  /// cancelled task must resolve the effect without entering the provider.
  /// Report provider failures through the session reply.
  func executeProviderEffect(_ id: UInt64) async throws

  /// Apply the retained reply and return the resulting session response.
  /// Discard cancelled validation but preserve known mutation outcomes.
  /// A missing or invalid time defers application in the session.
  func completeProviderEffect(
    _ id: UInt64, now: TimeInterval?, cancelled: Bool
  ) throws -> LicenseSessionReply

  /// Acknowledge a write once, deferring application if time is unavailable.
  func completePersistence(
    _ id: UInt64, success: Bool, now: TimeInterval?
  ) throws -> LicenseSessionReply

  /// Apply the deferred outcome. Cancellation can prevent retrying a failed write.
  func resumeCompletion(now: TimeInterval?, cancelled: Bool) throws -> LicenseSessionReply
}
