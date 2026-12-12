import Foundation

/// Drives Rust-issued effects on the application actor. Create one per storage namespace.
/// Already-cancelled async calls leave recovery untouched. Accepted activation and
/// release outcomes still become durable when cancellation arrives during their provider call.
@MainActor
public final class LicenseManager {
  private var session: Session
  private let makeSession: @MainActor () throws -> Session
  private let storage: any LicenseStorage
  private let clock: @Sendable () -> Date
  private let policy: LicenseRefreshPolicy
  private var restoring = false
  private var observers: [UUID: AsyncStream<LicenseState>.Continuation] = [:]
  private var lastPublishedState: LicenseState?

  public private(set) var initialRestoreError: LicenseError?

  private enum Session {
    case standard(LicenseSession<Response>, any LicenseProvider)
    case nativeProvider(any LicenseSessionDriver)

    @MainActor func dispatch(_ command: LicenseCommand) throws -> Response {
      switch self {
      case .standard(let session, _): return try session.dispatch(command)
      case .nativeProvider(let driver):
        return Response(driverJSON: try driver.dispatch(command.encoded()))
      }
    }

    @MainActor func stageStoredRecord(_ record: Data) throws {
      switch self {
      case .standard(let session, _): try session.stageStoredRecord(record)
      case .nativeProvider(let driver): try driver.stageStoredRecord(record)
      }
    }
  }

  private var hasCompletion: Bool {
    switch session {
    case .standard(let session, _): session.hasCompletion
    case .nativeProvider(let driver): driver.hasCompletion
    }
  }

  private struct Reply: Decodable {
    let state: LicenseState
    let effect: Effect?
    let outcome: LicenseRefreshOutcome?
    let error: LicenseError?
    let needsRefresh: Bool
  }

  private struct Effect: Decodable {
    enum Kind: String, Decodable { case persist, provider }
    enum Operation: String, Decodable { case activate, validate, deactivate }

    let kind: Kind
    let id: UInt64
    let operation: Operation?
    let licenseKey: String?
    let activation: LicenseActivation?
  }

  private struct Response {
    let decoded: Result<Reply, LicenseError>
    private let storedRecord: Data?
    private let driverJSON: Data?

    init(_ json: Data, _ record: Data?) {
      self.init(json: json, record: record, includesRecord: false)
    }

    init(driverJSON: Data) {
      self.init(json: driverJSON, record: nil, includesRecord: true)
    }

    private init(json: Data, record: Data?, includesRecord: Bool) {
      storedRecord = record
      do {
        let reply = try LicensingNative.decoder().decode(Reply.self, from: json)
        decoded = .success(reply)
        driverJSON = includesRecord && reply.effect?.kind == .persist ? json : nil
      } catch {
        decoded = .failure(LicenseError(.unexpectedProviderResponse))
        driverJSON = nil
      }
    }

    func persistenceRecord() throws -> Data? {
      if let storedRecord { return storedRecord }
      // A host-owned driver supplies complete Rust Reply JSON with inline record data.
      guard let driverJSON,
        let object = try JSONSerialization.jsonObject(with: driverJSON) as? [String: Any],
        let effect = object["effect"] as? [String: Any], let record = effect["record"]
      else { return nil }
      return try LicensingNative.encode(record)
    }
  }

  /// Throws for an incompatible native ABI before reading storage.
  /// Persisted-record failures remain available through `initialRestoreError`.
  public convenience init(
    provider: any LicenseProvider, storage: any LicenseStorage,
    refreshPolicy: LicenseRefreshPolicy? = nil,
    restorePersistedActivation: Bool = true,
    clock: @escaping @Sendable () -> Date = { Date() }
  ) throws {
    try self.init(
      makeSession: { .standard(LicenseSession(project: Response.init), provider) },
      storage: storage,
      refreshPolicy: refreshPolicy, restorePersistedActivation: restorePersistedActivation,
      clock: clock)
  }

  /// Drive a host-owned native session, leaving storage and observation to this manager.
  /// The factory must return a fresh session on each call. Reload replaces the
  /// current session only after the stored record is readable and accepted.
  public convenience init(
    sessionFactory: @escaping @MainActor () throws -> any LicenseSessionDriver,
    storage: any LicenseStorage, refreshPolicy: LicenseRefreshPolicy? = nil,
    restorePersistedActivation: Bool = true,
    clock: @escaping @Sendable () -> Date = { Date() }
  ) throws {
    try self.init(
      makeSession: { .nativeProvider(try sessionFactory()) }, storage: storage,
      refreshPolicy: refreshPolicy, restorePersistedActivation: restorePersistedActivation,
      clock: clock)
  }

  private init(
    makeSession: @escaping @MainActor () throws -> Session, storage: any LicenseStorage,
    refreshPolicy: LicenseRefreshPolicy?, restorePersistedActivation: Bool,
    clock: @escaping @Sendable () -> Date
  ) throws {
    try LicensingNative.checkABI()
    let firstSession = try makeSession()
    self.session = firstSession
    self.makeSession = makeSession
    self.storage = storage
    self.policy = refreshPolicy ?? .default
    self.clock = clock
    do {
      try restore(readStorage: restorePersistedActivation, initialSession: firstSession)
    } catch {
      initialRestoreError = (error as? LicenseError) ?? LicenseError(.storageFailure)
      session = try makeSession()
      _ = try read(session.dispatch(.init(command: .restore, now: 0, policy: .never)))
    }
  }

  public var state: LicenseState {
    if let observed = try? read(send(.init(command: .snapshot))).state { return observed }
    let unavailableState = Self.unavailableState
    publish(unavailableState)
    return unavailableState
  }
  public var plan: LicensePlan { state.plan }

  /// Latest snapshots, buffered once per consumer. Cancel iteration to unsubscribe.
  /// Re-evaluate `state` at `nextTransitionAt` to observe a local deadline without I/O.
  public func states() -> AsyncStream<LicenseState> {
    let id = UUID()
    let initial = state
    return AsyncStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
      observers[id] = continuation
      continuation.yield(initial)
      continuation.onTermination = { [weak self] _ in
        Task { @MainActor in self?.observers.removeValue(forKey: id) }
      }
    }
  }

  deinit { for observer in observers.values { observer.finish() } }

  /// Evaluates refresh eligibility. An explicit time bypasses the manager's clock
  /// and is observed by the session for rollback protection. No provider or storage
  /// call runs here. Unsupported times conservatively return `true`.
  public func needsRefresh(now: Date? = nil) -> Bool {
    if initialRestoreError != nil { return true }
    return
      (try? read(send(.init(command: .needsRefresh, now: (now ?? clock()).timeIntervalSince1970)))
      .needsRefresh) ?? true
  }

  /// Retry a locked/corrupt/unsupported restore without overwriting the stored bytes.
  public func reload() throws {
    try restore(readStorage: true, requireIdle: true)
    initialRestoreError = nil
  }

  @discardableResult
  public func activate(_ request: LicenseActivationRequest) async throws -> LicenseState {
    try await recoverPersistence()
    var command = LicenseCommand(command: .activate)
    if case .licenseKey(let key) = request { command.licenseKey = key }
    return try await drive(send(command)).state
  }

  /// Adopts and persists an activation whose authority, product scope and current
  /// entitlement the host has already verified. No provider check runs here.
  /// A well-formed activation alone is not evidence of entitlement.
  /// Resolving a pending activation also requires its key to match the saved request.
  @discardableResult
  public func adoptExternallyVerifiedActivation(_ activation: LicenseActivation) throws
    -> LicenseState
  {
    try persistVerified(.init(command: .adoptExternallyVerifiedActivation, activation: activation))
  }

  /// Clears a pending activation only after the host has authoritative external
  /// proof that the request did not apply. This method only drives persistence;
  /// a timeout, cancellation or missing local activation does not establish that proof.
  @discardableResult
  public func confirmActivationNotAppliedAfterExternalVerification() throws -> LicenseState {
    try persistVerified(.init(command: .confirmActivationNotAppliedAfterExternalVerification))
  }

  /// Clears a pending release only after the host has authoritative external
  /// proof that the saved remote instance was released. This method only drives
  /// persistence; it does not contact the provider or verify the host's evidence.
  @discardableResult
  public func confirmDeactivationAfterExternalVerification() throws -> LicenseState {
    try persistVerified(.init(command: .confirmDeactivationAfterExternalVerification))
  }

  private func persistVerified(_ command: LicenseCommand) throws -> LicenseState {
    guard initialRestoreError == nil else { throw LicenseError(.storageFailure) }
    return try read(persist(send(command))).state
  }

  @discardableResult
  public func refresh(onlyIfDue: Bool = false) async throws -> LicenseRefreshResult {
    try await recoverPersistence()
    let result = try await drive(send(.init(command: .refresh, onlyIfDue: onlyIfDue)))
    guard let outcome = result.outcome else { throw LicenseError(.unexpectedProviderResponse) }
    return LicenseRefreshResult(outcome: outcome, state: result.state)
  }

  @discardableResult
  public func deactivate() async throws -> LicenseState {
    try await recoverPersistence()
    return try await drive(send(.init(command: .deactivate))).state
  }

  /// Retries a pending write and resumes its planned provider effect once.
  /// A completed provider activation is never repeated to retry its final save.
  public func retryPersistence() async throws {
    try Task.checkCancellation()
    if initialRestoreError != nil && !state.hasPendingPersistence { try reload() }
    let reply = try resumeCompletion() ?? send(.init(command: .retryPersistence))
    _ = try await drive(reply)
    initialRestoreError = nil
  }

  private var now: TimeInterval { clock().timeIntervalSince1970 }

  private var completionTime: TimeInterval? {
    let instant = now
    return instant.isFinite ? instant : nil
  }

  private static let unavailableState: LicenseState = {
    let session = LicenseSession(project: Response.init)
    let reply = try! session.dispatch(LicenseCommand(command: .restore, now: 0, policy: .never))
    return try! reply.decoded.get().state
  }()

  private func send(_ command: LicenseCommand) throws -> Response {
    // Reads keep observing the committed session; only mutations need exclusion.
    guard !restoring || command.command == .snapshot || command.command == .needsRefresh else {
      throw LicenseError(.operationInProgress)
    }
    var command = command
    if command.now == nil { command.now = now }
    return observe(try session.dispatch(command))
  }

  private func observe(_ response: Response) -> Response {
    if case .success(let reply) = response.decoded {
      publish(reply.state)
    }
    return response
  }

  private func publish(_ state: LicenseState) {
    guard state != lastPublishedState else { return }
    lastPublishedState = state
    for observer in observers.values { observer.yield(state) }
  }

  private func read(_ response: Response) throws -> Reply {
    let reply = try response.decoded.get()
    if let error = reply.error {
      if error.code == .cancelled { throw CancellationError() }
      throw error
    }
    return reply
  }

  private func restore(
    readStorage: Bool, requireIdle: Bool = false, initialSession: Session? = nil
  ) throws {
    guard !restoring && (!requireIdle || !hasCompletion) else {
      throw LicenseError(.operationInProgress)
    }
    // Own the entire replacement, including reentrant clock and storage callbacks.
    restoring = true
    defer { restoring = false }
    if requireIdle {
      // Access may fall back to unlicensed, but coordination requires valid state.
      let current = try read(session.dispatch(.init(command: .checkReload, now: now))).state
      publish(current)
    }
    let candidate = try initialSession ?? makeSession()
    if readStorage {
      let record: Data?
      do { record = try storage.load() } catch { throw LicenseError(.storageFailure) }
      if let record { try candidate.stageStoredRecord(record) }
    }
    let instant = now
    if requireIdle {
      _ = try read(session.dispatch(.init(command: .checkReload, now: instant)))
    }
    // Rust restore only reads/upgrades in memory; it cannot issue native effects.
    let reply = try read(candidate.dispatch(.init(command: .restore, now: instant, policy: policy)))
    session = candidate
    publish(reply.state)
  }

  private func recoverPersistence() async throws {
    try Task.checkCancellation()
    if hasCompletion || state.hasPendingPersistence { try await retryPersistence() }
    if initialRestoreError != nil { try reload() }
    try Task.checkCancellation()
  }

  private func persist(_ original: Response) throws -> Response {
    var response = original
    while let effect = try response.decoded.get().effect, effect.kind == .persist {
      guard let record = try response.persistenceRecord() else {
        throw LicenseError(.unexpectedProviderResponse)
      }
      let success: Bool
      do {
        try storage.save(record)
        success = true
      } catch { success = false }
      let instant = completionTime
      switch session {
      case .standard(let session, _):
        response = observe(
          try session.completePersistence(effect.id, success: success, now: instant))
      case .nativeProvider(let driver):
        response = observe(
          Response(
            driverJSON: try driver.completePersistence(effect.id, success: success, now: instant))
        )
      }
      if !success { throw LicenseError(.storageFailure) }
    }
    return response
  }

  private func resumeCompletion() throws -> Response? {
    guard hasCompletion else { return nil }
    let instant = completionTime
    let cancelled = Task.isCancelled
    switch session {
    case .standard(let session, _):
      return observe(try session.resumeCompletion(now: instant, cancelled: cancelled))
    case .nativeProvider(let driver):
      return observe(
        Response(driverJSON: try driver.resumeCompletion(now: instant, cancelled: cancelled)))
    }
  }

  private func drive(_ original: Response) async throws -> Reply {
    var response = original
    while true {
      response = try persist(response)
      let reply = try read(response)
      guard let effect = reply.effect else { return reply }
      guard effect.kind == .provider else {
        throw LicenseError(.unexpectedProviderResponse)
      }
      switch session {
      case .nativeProvider(let driver):
        try await driver.executeProviderEffect(effect.id)
        response = observe(
          Response(
            driverJSON: try driver.completeProviderEffect(
              effect.id, now: completionTime, cancelled: Task.isCancelled)))
      case .standard(let session, let provider):
        guard let operation = effect.operation else {
          throw LicenseError(.unexpectedProviderResponse)
        }
        let result = await callProvider(provider, operation: operation, effect: effect)
        response = observe(
          try session.completeProvider(effect.id, result: result, now: completionTime))
      }
    }
  }

  private func callProvider(
    _ provider: any LicenseProvider, operation: Effect.Operation, effect: Effect
  ) async -> LicenseProviderResult {
    var providerEntered = false
    do {
      try Task.checkCancellation()
      switch operation {
      case .activate:
        let request: LicenseActivationRequest =
          if let key = effect.licenseKey { .licenseKey(key) } else { .automatic }
        providerEntered = true
        let activation = try await provider.activate(request)
        // Once a provider creates an activation, persist its returned identity even
        // if cancellation arrived meanwhile. Never create another seat to retry saving.
        return .init(kind: .activated, activation: activation)
      case .validate:
        guard let activation = effect.activation else {
          throw LicenseError(.unexpectedProviderResponse)
        }
        providerEntered = true
        let validation = try await provider.validate(activation)
        try Task.checkCancellation()
        return .init(kind: .validated, validation: validation)
      case .deactivate:
        guard let activation = effect.activation else {
          throw LicenseError(.unexpectedProviderResponse)
        }
        providerEntered = true
        try await provider.deactivate(activation)
        return .init(kind: .deactivated)
      }
    } catch let error
      where error is CancellationError
      || (operation == .validate && Task.isCancelled)
    {
      return .init(
        kind: .failed,
        failure: LicenseError(.cancelled, mutationOutcome: providerEntered ? nil : .notApplied))
    } catch {
      return .init(
        kind: .failed, failure: (error as? LicenseError) ?? LicenseError(.transportFailure))
    }
  }

}
