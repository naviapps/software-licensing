import CSoftwareLicensing
import Foundation

/// Credential-free errors with optional HTTP status, retry delay and mutation outcome.
public struct LicenseError: Error, Codable, Equatable, Hashable, Sendable, LocalizedError {
  public enum Code: String, Codable, Sendable {
    case invalidData, invalidLicenseKey, invalidLicense, expiredLicense
    /// Unsupported persisted record schema; stored bytes remain untouched.
    case unsupportedVersion
    /// Native binary and binding ABI versions differ, independently of storage.
    case incompatibleABIVersion = "incompatibleAbiVersion"
    case activationLimitReached, activationAlreadyPresent, activationPending,
      mutationOutcomeUnknown,
      invalidProviderConfiguration,
      unexpectedProviderResponse
    case transportFailure, requestFailure, serverFailure, rateLimited, storageFailure,
      operationInProgress
    case persistencePending, deactivationPending, clockRollback, gracePeriodExpired
    case cancelled, unsupportedPlatform
  }

  public let code: Code
  public let statusCode: Int?
  public let retryAfterSeconds: UInt64?
  public let mutationOutcome: LicenseMutationOutcome?

  public init(
    _ code: Code, statusCode: Int? = nil, retryAfterSeconds: UInt64? = nil,
    mutationOutcome: LicenseMutationOutcome? = nil
  ) {
    self.code = code
    self.statusCode = statusCode
    self.retryAfterSeconds = retryAfterSeconds
    self.mutationOutcome = mutationOutcome
  }

  public var errorDescription: String? { code.rawValue }
}

/// Internal value bridge shared by the package's optional provider products.
package enum LicensingNative {
  package enum Function { case value, accessReply }
  fileprivate static let maximumJSONBytes = 1_048_576

  package static func encoder() -> JSONEncoder {
    let encoder = JSONEncoder()
    encoder.dateEncodingStrategy = .secondsSince1970
    return encoder
  }

  package static func decoder() -> JSONDecoder {
    let decoder = JSONDecoder()
    decoder.dateDecodingStrategy = .secondsSince1970
    return decoder
  }

  package static func encode(_ object: Any) throws -> Data {
    // Foundation can raise an Objective-C exception for non-finite numbers,
    // which Swift catch cannot intercept. Wrap fragments for JSON validation.
    guard JSONSerialization.isValidJSONObject([object]) else {
      throw LicenseError(.invalidData)
    }
    do {
      return try JSONSerialization.data(withJSONObject: object, options: .fragmentsAllowed)
    } catch {
      throw LicenseError(.invalidData)
    }
  }

  package static func checkABI() throws {
    try requireABI(software_licensing_abi_version())
  }

  package static func requireABI(_ version: UInt32) throws {
    guard version == SOFTWARE_LICENSING_ABI_VERSION else {
      throw LicenseError(.incompatibleABIVersion)
    }
  }

  package static func invoke<T: Decodable>(
    _ function: Function, _ input: some Encodable, as type: T.Type
  ) throws -> T {
    try checkABI()
    let data: Data
    do { data = try encoder().encode(input) } catch { throw LicenseError(.invalidData) }
    return try data.withUnsafeBytes { bytes in
      let pointer = bytes.bindMemory(to: UInt8.self).baseAddress
      let result =
        switch function {
        case .value: software_licensing_value(pointer, bytes.count)
        case .accessReply: software_licensing_access_reply(pointer, bytes.count)
        }
      return try consume(result) { json, _ in try decoder().decode(type, from: json) }
    }
  }

  private struct ValueInput<Value: Encodable>: Encodable {
    let kind: String
    let value: Value
  }

  package static func normalized<T: Decodable>(
    _ kind: String, _ value: some Encodable, as type: T.Type
  ) throws -> T {
    try invoke(.value, ValueInput(kind: kind, value: value), as: type)
  }

  /// Decode metadata within the callback. Only the separately owned record can escape.
  static func consume<T>(
    _ owner: OpaquePointer?, projecting: (Data, Data?) throws -> T
  ) throws -> T {
    guard let owner else { throw LicenseError(.invalidData) }
    defer { software_licensing_json_destroy(owner) }
    let view = software_licensing_json_view(owner)
    guard let bytes = view.data, (1...maximumJSONBytes).contains(view.length) else {
      throw LicenseError(.invalidData)
    }
    let data = Data(
      bytesNoCopy: UnsafeMutableRawPointer(mutating: bytes), count: view.length, deallocator: .none)
    if view.code != 0 {
      throw (try? decoder().decode(LicenseError.self, from: data)) ?? LicenseError(.invalidData)
    }
    var length = 0
    guard let record = software_licensing_json_persistence_record(owner, &length) else {
      return try projecting(data, nil)
    }
    guard (1...maximumJSONBytes).contains(length) else { throw LicenseError(.invalidData) }
    return try projecting(data, Data(bytes: record, count: length))
  }
}

struct LicenseCommand: Encodable {
  enum Kind: String, Encodable {
    case restore, snapshot, needsRefresh, checkReload
    case activate, adoptExternallyVerifiedActivation
    case confirmActivationNotAppliedAfterExternalVerification
    case refresh, deactivate, confirmDeactivationAfterExternalVerification, retryPersistence
    case completeEffect, resumeCompletion
  }

  struct Completion: Encodable {
    enum Kind: String, Encodable { case provider, persisted }
    let kind: Kind
    var result: LicenseProviderResult?
    var success: Bool?
  }

  let command: Kind
  var now: TimeInterval?
  var policy: LicenseRefreshPolicy?
  var activation: LicenseActivation?
  var licenseKey: String?
  var onlyIfDue: Bool?
  var id: UInt64?
  var completion: Completion?
  var cancelled: Bool?

  func encoded() throws -> Data {
    if let now, !now.isFinite {
      guard command == .completeEffect || command == .resumeCompletion else {
        throw LicenseError(.invalidData)
      }
      var input = self
      input.now = nil
      return try LicensingNative.encoder().encode(input)
    }
    return try LicensingNative.encoder().encode(self)
  }
}

struct LicenseProviderResult: Encodable {
  enum Kind: String, Encodable { case activated, validated, deactivated, failed }
  let kind: Kind
  var activation: LicenseActivation?
  var validation: LicenseValidationResult?
  var failure: LicenseError?
}

// The Rust owner serializes dispatch with a Mutex; ARC keeps it live for each call.
final class LicenseSession<Reply>: @unchecked Sendable {
  private let handle: OpaquePointer
  private let project: @Sendable (Data, Data?) throws -> Reply

  init(project: @escaping @Sendable (Data, Data?) throws -> Reply) {
    precondition(
      software_licensing_abi_version() == SOFTWARE_LICENSING_ABI_VERSION,
      "SoftwareLicensing ABI mismatch")
    handle = software_licensing_session_create()!
    self.project = project
  }

  deinit { software_licensing_session_destroy(handle) }

  var hasCompletion: Bool { software_licensing_session_has_completion(handle) != 0 }

  func completeProvider(_ id: UInt64, result: LicenseProviderResult, now: TimeInterval?) throws
    -> Reply
  {
    var input = LicenseCommand(
      command: .completeEffect, now: now, id: id, completion: .init(kind: .provider, result: result)
    )
    if let data = try? input.encoded() {
      if data.count <= LicensingNative.maximumJSONBytes { return try dispatch(data) }
      // Rust still needs the receipt when the result is too large for the ABI.
      input.completion?.result = nil
    } else {
      input.completion?.result = .init(kind: .failed, failure: LicenseError(.transportFailure))
    }
    return try dispatch(input)
  }

  func completePersistence(_ id: UInt64, success: Bool, now: TimeInterval?) throws -> Reply {
    try dispatch(
      LicenseCommand(
        command: .completeEffect, now: now, id: id,
        completion: .init(kind: .persisted, success: success)))
  }

  func resumeCompletion(now: TimeInterval?, cancelled: Bool) throws -> Reply {
    try dispatch(LicenseCommand(command: .resumeCompletion, now: now, cancelled: cancelled))
  }

  func dispatch(_ input: LicenseCommand) throws -> Reply {
    try dispatch(input.encoded())
  }

  func dispatch(_ data: Data) throws -> Reply {
    try data.withUnsafeBytes { bytes in
      try LicensingNative.consume(
        software_licensing_session_dispatch(
          handle, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count), projecting: project)
    }
  }

  func stageStoredRecord(_ record: Data) throws {
    try record.withUnsafeBytes { buffer in
      try LicensingNative.consume(
        software_licensing_session_stage_record(
          handle, buffer.bindMemory(to: UInt8.self).baseAddress, buffer.count),
        projecting: { _, _ in })
    }
  }
}
