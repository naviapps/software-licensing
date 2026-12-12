use crate::persistence::RecordAccess;
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::Cell;
use std::sync::Arc;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(
    tag = "command",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Command {
    Restore {
        policy: Policy,
        record: Option<Value>,
        now: f64,
    },
    Snapshot {
        now: f64,
    },
    NeedsRefresh {
        now: f64,
    },
    /// Authorizes replacing this idle session from storage without resetting
    /// an observed clock floor. Call again at the replacement timestamp.
    CheckReload {
        now: f64,
    },
    Activate {
        license_key: Option<String>,
        now: f64,
    },
    /// The host has already verified authority, scope and current entitlement.
    /// This command only validates values and persists them; it never calls a provider.
    AdoptExternallyVerifiedActivation {
        activation: Activation,
        now: f64,
    },
    /// The host has authoritative external proof that the saved activation did not apply.
    ConfirmActivationNotAppliedAfterExternalVerification {
        now: f64,
    },
    /// The host has authoritative external proof that the saved instance was released.
    ConfirmDeactivationAfterExternalVerification {
        now: f64,
    },
    Refresh {
        #[serde(default)]
        only_if_due: bool,
        now: f64,
    },
    Deactivate {
        now: f64,
    },
    Provider {
        id: u64,
        result: ProviderReply,
        now: f64,
    },
    Persisted {
        id: u64,
        success: bool,
        now: f64,
    },
    RetryPersistence {
        now: f64,
    },
    Cancel {
        id: u64,
        now: f64,
    },
}
#[derive(Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Effect {
    Provider {
        id: u64,
        operation: Operation,
        license_key: Option<String>,
        activation: Option<Activation>,
    },
    Persist {
        id: u64,
        record: Arc<Record>,
    },
}
impl std::fmt::Debug for Effect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provider { id, operation, .. } => f
                .debug_struct("Provider")
                .field("id", id)
                .field("operation", operation)
                .finish_non_exhaustive(),
            Self::Persist { id, .. } => f
                .debug_struct("Persist")
                .field("id", id)
                .finish_non_exhaustive(),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ProviderReply {
    Activated { activation: Activation },
    Validated { validation: Validation },
    Deactivated,
    Failed { failure: Failure },
}

/// An outcome from a host effect that has already run.
pub enum EffectCompletion {
    /// An invalid provider payload has no decoded reply.
    Provider(Option<ProviderReply>),
    Persisted(bool),
}
/// Final refresh decision. Validation outcomes describe access after persistence,
/// evaluated at completion time. Failures without a completed decision return an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LicenseRefreshOutcome {
    Validated,
    GracePeriod,
    Expired,
    Invalid,
    Deactivated,
    SkippedActivationInProgress,
    SkippedRefreshInProgress,
    SkippedDeactivationInProgress,
    SkippedNoActivation,
    SkippedRefreshDisabled,
    SkippedNotDue,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    pub state: State,
    pub effect: Option<Effect>,
    pub outcome: Option<LicenseRefreshOutcome>,
    pub error: Option<Failure>,
    pub needs_refresh: bool,
}

impl Reply {
    /// Encode host metadata and the optional UTF-8 record as independent buffers.
    /// A persistence effect contains the receipt ID in the metadata. Save the
    /// accompanying record bytes once before acknowledging that receipt.
    pub fn into_wire_parts(self) -> (Zeroizing<Vec<u8>>, Option<Zeroizing<Vec<u8>>>) {
        self.encode_wire_parts(None::<fn(u64, Operation, Option<String>, Option<Activation>)>)
    }

    /// Transfer the provider request to a native executor and expose only its
    /// receipt ID in host metadata. Persistence uses the same separate record.
    pub fn into_native_provider_wire_parts(
        self,
        receive_provider: impl FnOnce(u64, Operation, Option<String>, Option<Activation>),
    ) -> (Zeroizing<Vec<u8>>, Option<Zeroizing<Vec<u8>>>) {
        self.encode_wire_parts(Some(receive_provider))
    }

    fn encode_wire_parts(
        mut self,
        receive_provider: Option<impl FnOnce(u64, Operation, Option<String>, Option<Activation>)>,
    ) -> (Zeroizing<Vec<u8>>, Option<Zeroizing<Vec<u8>>>) {
        let (receipt, record) = match (self.effect.take(), receive_provider) {
            (Some(Effect::Persist { id, record }), _) => {
                (("persist", id), Some(encode_reply(&record)))
            }
            (
                Some(Effect::Provider {
                    id,
                    operation,
                    license_key,
                    activation,
                }),
                Some(receive_provider),
            ) => {
                receive_provider(id, operation, license_key, activation);
                (("provider", id), None)
            }
            (effect, _) => {
                self.effect = effect;
                return (encode_reply(&self), None);
            }
        };
        #[derive(Serialize)]
        struct Receipt {
            kind: &'static str,
            id: u64,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct WireReply {
            state: State,
            effect: Receipt,
            outcome: Option<LicenseRefreshOutcome>,
            error: Option<Failure>,
            needs_refresh: bool,
        }
        let (kind, id) = receipt;
        (
            encode_reply(&WireReply {
                state: self.state,
                effect: Receipt { kind, id },
                outcome: self.outcome,
                error: self.error,
                needs_refresh: self.needs_refresh,
            }),
            record,
        )
    }
}

fn encode_reply(value: &impl Serialize) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(serde_json::to_vec(value).expect("finite licensing output"))
}

struct Pending {
    record: Arc<Record>,
    after: AfterSave,
    verified_at: Option<f64>,
}

enum AfterSave {
    Complete,
    BeginProvider { id: u64, operation: Operation },
    ReportRefresh,
    ReportFailure,
}

#[derive(Default)]
enum InFlight {
    #[default]
    Idle,
    Provider {
        id: u64,
        operation: Operation,
        receipt: Option<ProviderReceipt>,
    },
    Writing {
        id: u64,
        // The first write still reports the preceding provider's progress.
        operation: Option<Operation>,
        pending: Pending,
        acknowledgement: Option<bool>,
    },
    Retry(Pending),
}

impl InFlight {
    fn reported_operation(&self) -> Option<Operation> {
        match *self {
            Self::Provider { operation, .. } => Some(operation),
            Self::Writing { operation, .. } => operation,
            Self::Idle | Self::Retry(_) => None,
        }
    }

    fn pending(&self) -> Option<&Pending> {
        match self {
            Self::Writing { pending, .. } | Self::Retry(pending) => Some(pending),
            Self::Idle | Self::Provider { .. } => None,
        }
    }

    fn take_completion(&mut self) -> Result<(u64, EffectCompletion), Failure> {
        let no_receipt = || Failure::new(ErrorCode::OperationInProgress);
        match self {
            Self::Provider { id, receipt, .. } => {
                let Some(ProviderReceipt::AwaitingTime(reply)) =
                    receipt.take_if(|receipt| matches!(receipt, ProviderReceipt::AwaitingTime(_)))
                else {
                    return Err(no_receipt());
                };
                Ok((*id, EffectCompletion::Provider(reply)))
            }
            Self::Writing {
                id,
                acknowledgement,
                ..
            } => Ok((
                *id,
                EffectCompletion::Persisted(acknowledgement.take().ok_or_else(no_receipt)?),
            )),
            _ => Err(no_receipt()),
        }
    }
}

enum ProviderReceipt {
    AwaitingHost(ProviderReply),
    AwaitingTime(Option<ProviderReply>),
}

/// A serialized session. No network, clock, keychain or UI dependencies.
#[derive(Default)]
pub struct Session {
    record: Arc<Record>,
    policy: Policy,
    initialized: bool,
    staged_record: Option<Result<Record, Failure>>,
    sequence: u64,
    flight: InFlight,
    observed_at: Cell<Option<f64>>,
}
impl Session {
    /// Decode present storage bytes into a fresh session before the host
    /// samples time. Report schema errors only after restore admits the policy.
    pub fn stage_stored_record(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        if self.initialized || self.staged_record.is_some() {
            return Err(Failure::new(ErrorCode::OperationInProgress));
        }
        self.staged_record = Some(restore(Some(decode_stored_record(bytes)?)));
        Ok(())
    }

    /// Check whether a completed effect is waiting for a valid host timestamp.
    pub fn has_deferred_completion(&self) -> bool {
        matches!(
            self.flight,
            InFlight::Provider {
                receipt: Some(ProviderReceipt::AwaitingTime(_)),
                ..
            } | InFlight::Writing {
                acknowledgement: Some(_),
                ..
            }
        )
    }

    /// Retain a native provider reply before notifying the host that its work is done.
    /// Only the initiating host may complete this receipt; it is not yet retryable.
    pub fn stage_provider_completion(
        &mut self,
        id: u64,
        reply: ProviderReply,
    ) -> Result<(), Failure> {
        match &mut self.flight {
            InFlight::Provider {
                id: expected,
                receipt,
                ..
            } if *expected == id && receipt.is_none() => {
                *receipt = Some(ProviderReceipt::AwaitingHost(reply));
                Ok(())
            }
            _ => Err(Failure::new(ErrorCode::OperationInProgress)),
        }
    }

    /// Complete a staged provider receipt after the initiating host observes cancellation.
    /// A cancelled validation is discarded; known mutation outcomes remain eligible to save.
    /// A missing or invalid timestamp makes this outcome eligible for `resume_completion`.
    pub fn complete_provider_effect(
        &mut self,
        id: u64,
        now: Option<f64>,
        cancelled: bool,
    ) -> Result<Reply, Failure> {
        let InFlight::Provider {
            id: expected,
            operation,
            receipt,
        } = &mut self.flight
        else {
            return Err(Failure::new(ErrorCode::OperationInProgress));
        };
        let Some(ProviderReceipt::AwaitingHost(reply)) = receipt.take_if(|receipt| {
            *expected == id && matches!(receipt, ProviderReceipt::AwaitingHost(_))
        }) else {
            return Err(Failure::new(ErrorCode::OperationInProgress));
        };
        let reply = if cancelled && *operation == Operation::Validate {
            ProviderReply::Failed {
                failure: Failure::new(ErrorCode::Cancelled),
            }
        } else {
            reply
        };
        self.complete_effect(id, EffectCompletion::Provider(Some(reply)), now)
    }

    /// Acknowledge a finished effect. A missing or invalid timestamp keeps its
    /// outcome pending so the host never has to run the effect again.
    pub fn complete_effect(
        &mut self,
        id: u64,
        completion: EffectCompletion,
        now: Option<f64>,
    ) -> Result<Reply, Failure> {
        match (&mut self.flight, completion) {
            (
                InFlight::Provider {
                    id: expected,
                    receipt: slot @ None,
                    ..
                },
                EffectCompletion::Provider(reply),
            ) if *expected == id => {
                *slot = Some(ProviderReceipt::AwaitingTime(reply));
            }
            (
                InFlight::Writing {
                    id: expected,
                    acknowledgement: slot @ None,
                    ..
                },
                EffectCompletion::Persisted(success),
            ) if *expected == id => {
                *slot = Some(success);
            }
            _ => return Err(Failure::new(ErrorCode::OperationInProgress)),
        }
        let now = now
            .filter(|time| valid_time(*time).is_ok())
            .ok_or_else(|| Failure::new(ErrorCode::InvalidData))?;
        let (id, result) = self.flight.take_completion()?;
        self.apply_completion(id, result, now)
    }

    /// Apply the retained outcome. Acknowledging a failed save leaves it
    /// retryable when cancellation prevents issuing another save.
    pub fn resume_completion(
        &mut self,
        now: Option<f64>,
        cancelled: bool,
    ) -> Result<Reply, Failure> {
        let now = now
            .filter(|time| valid_time(*time).is_ok())
            .ok_or_else(|| Failure::new(ErrorCode::InvalidData))?;
        let (id, result) = self.flight.take_completion()?;
        if !matches!(result, EffectCompletion::Persisted(false)) {
            return self.apply_completion(id, result, now);
        }
        self.observe(now);
        self.acknowledge_write(id, false)?;
        if cancelled {
            return Ok(self.reply(now, None, None, Some(Failure::new(ErrorCode::Cancelled))));
        }
        let effect = self.retry_write()?;
        Ok(self.reply(now, effect, None, None))
    }

    fn apply_completion(
        &mut self,
        id: u64,
        completion: EffectCompletion,
        now: f64,
    ) -> Result<Reply, Failure> {
        self.observe(now);
        match completion {
            EffectCompletion::Persisted(success) => self.finish_write(id, success, now),
            EffectCompletion::Provider(result) => {
                let reply = result
                    .ok_or_else(|| Failure::new(ErrorCode::InvalidData))
                    .and_then(|result| self.receive_provider(id, result, now));
                match reply {
                    Ok(reply) => Ok(reply),
                    Err(failure) => {
                        // Release the lease without dropping the mutation journal.
                        // Publish the resulting idle state with the original failure.
                        self.release_provider(id)?;
                        Ok(self.reply(now, None, None, Some(failure)))
                    }
                }
            }
        }
    }

    pub fn dispatch(&mut self, command: Command) -> Result<Reply, Failure> {
        let now = match &command {
            Command::Restore { now, .. }
            | Command::Snapshot { now }
            | Command::NeedsRefresh { now }
            | Command::CheckReload { now }
            | Command::Activate { now, .. }
            | Command::AdoptExternallyVerifiedActivation { now, .. }
            | Command::ConfirmActivationNotAppliedAfterExternalVerification { now }
            | Command::ConfirmDeactivationAfterExternalVerification { now }
            | Command::Refresh { now, .. }
            | Command::Deactivate { now }
            | Command::Provider { now, .. }
            | Command::Persisted { now, .. }
            | Command::RetryPersistence { now }
            | Command::Cancel { now, .. } => *now,
        };
        valid_time(now)?;
        self.observe(now);
        if !self.initialized && !matches!(command, Command::Restore { .. }) {
            return Err(Failure::new(ErrorCode::InvalidData));
        }
        let mut effect = None;
        let mut outcome = None;
        match command {
            Command::Restore { policy, record, .. } => {
                if self.initialized {
                    return Err(Failure::new(ErrorCode::OperationInProgress));
                }
                if record.is_some() && self.staged_record.is_some() {
                    return Err(Failure::new(ErrorCode::InvalidData));
                }
                let policy = policy.validated()?;
                self.record = Arc::new(match record {
                    Some(record) => restore(Some(record))?,
                    None => self.staged_record.take().transpose()?.unwrap_or_default(),
                });
                if let Some(observed) = self.record.observed_at {
                    self.observe(observed);
                }
                self.policy = policy;
                self.initialized = true;
            }
            Command::Snapshot { .. } | Command::NeedsRefresh { .. } => {}
            Command::CheckReload { .. } => {
                if !matches!(self.flight, InFlight::Idle) {
                    return Err(Failure::new(ErrorCode::OperationInProgress));
                }
                // Even subsecond rollback could revive an observed expiration
                // if a new session discarded this in-memory clock floor.
                if self
                    .observed_at
                    .get()
                    .is_some_and(|observed| observed > now)
                {
                    return Err(Failure::new(ErrorCode::ClockRollback));
                }
            }
            Command::Activate { license_key, .. } => {
                self.require_idle()?;
                if self.record.pending_activation.is_some() {
                    return Err(Failure::new(ErrorCode::ActivationPending));
                }
                let key = license_key
                    .map(required_license_key)
                    .transpose()?
                    .map(Zeroizing::new);
                if self.record.pending_deactivation {
                    return Err(Failure::new(ErrorCode::DeactivationPending));
                }
                if let Some(stored) = &self.record.activation
                    && let Some(stored_key) = &stored.license_key
                {
                    if key.as_ref().is_none_or(|key| key.as_str() != stored_key) {
                        return Err(Failure::new(ErrorCode::ActivationAlreadyPresent));
                    }
                    // Re-entering the saved key validates the existing instance;
                    // it never consumes another remote activation slot.
                    effect = Some(self.start_provider(Operation::Validate)?);
                } else if self
                    .record
                    .activation
                    .as_ref()
                    .is_some_and(|stored| stored.activation_identifier.is_some())
                {
                    // A keyless remote instance still needs release before replacement.
                    return Err(Failure::new(ErrorCode::ActivationAlreadyPresent));
                } else {
                    let id = self.next_id()?;
                    let mut record = self.record.as_ref().clone();
                    record.pending_activation = Some(PendingActivation {
                        license_key: key.as_ref().map(|k| k.to_string()),
                        started_at: now,
                    });
                    record.last_operation_failure = None;
                    effect = Some(self.stage_provider(record, id, Operation::Activate)?);
                }
            }
            Command::AdoptExternallyVerifiedActivation { activation, .. } => {
                self.require_idle()?;
                if self.record.pending_deactivation {
                    return Err(Failure::new(ErrorCode::DeactivationPending));
                }
                let activation = activation.normalized()?;
                if let Some(attempt) = &self.record.pending_activation
                    && attempt.license_key != activation.license_key
                {
                    return Err(Failure::new(ErrorCode::InvalidLicense));
                }
                if let Some(stored) = &self.record.activation
                    && (stored.license_key.is_some() || stored.activation_identifier.is_some())
                    && (stored.source != activation.source
                        || stored.license_key != activation.license_key
                        || stored.activation_identifier != activation.activation_identifier)
                {
                    // Verified entitlement does not release the saved remote instance.
                    return Err(Failure::new(ErrorCode::ActivationAlreadyPresent));
                }
                if activation.expired(now) {
                    return Err(Failure::new(ErrorCode::ExpiredLicense));
                }
                effect = Some(self.stage(
                    Self::activated(activation, now),
                    AfterSave::Complete,
                    true,
                )?);
            }
            Command::ConfirmActivationNotAppliedAfterExternalVerification { .. } => {
                self.require_idle()?;
                if self.record.pending_activation.is_none() {
                    return Err(Failure::new(ErrorCode::InvalidData));
                }
                let mut record = self.record.as_ref().clone();
                record.pending_activation = None;
                record.last_operation_failure = None;
                effect = Some(self.stage(record, AfterSave::Complete, false)?);
            }
            Command::ConfirmDeactivationAfterExternalVerification { .. } => {
                self.require_idle()?;
                if !self.record.pending_deactivation {
                    return Err(Failure::new(ErrorCode::InvalidData));
                }
                effect = Some(self.stage_deactivation()?);
            }
            Command::Refresh { only_if_due, .. } => {
                if let Some(operation) = self.flight.reported_operation() {
                    outcome = Some(match operation {
                        Operation::Activate => LicenseRefreshOutcome::SkippedActivationInProgress,
                        Operation::Validate => LicenseRefreshOutcome::SkippedRefreshInProgress,
                        Operation::Deactivate => {
                            LicenseRefreshOutcome::SkippedDeactivationInProgress
                        }
                    });
                } else {
                    if self.record.pending_activation.is_some() {
                        return Err(Failure::new(ErrorCode::ActivationPending));
                    }
                    self.require_idle()?;
                    match self.refresh_deadline() {
                        Ok(Some(deadline)) if only_if_due && now < deadline => {
                            outcome = Some(LicenseRefreshOutcome::SkippedNotDue);
                        }
                        Ok(_) if self.record.pending_deactivation => {
                            // Refresh resumes the saved release before considering validation.
                            effect = Some(self.start_provider(Operation::Deactivate)?);
                        }
                        Ok(_) => effect = Some(self.start_provider(Operation::Validate)?),
                        Err(skipped) => outcome = Some(skipped),
                    }
                }
            }
            Command::Deactivate { .. } => {
                self.require_idle()?;
                if self.record.pending_activation.is_some() {
                    return Err(Failure::new(ErrorCode::ActivationPending));
                }
                if self.record.pending_deactivation {
                    effect = Some(self.start_provider(Operation::Deactivate)?);
                } else if self.record.activation.is_none() {
                    self.next_id()?;
                    outcome = Some(LicenseRefreshOutcome::Deactivated);
                } else {
                    let id = self.next_id()?;
                    let mut record = self.record.as_ref().clone();
                    record.status = Status::Deactivated;
                    record.pending_deactivation = true;
                    record.grace_period_expires_at = None;
                    record.last_refresh_failure = None;
                    record.last_operation_failure = None;
                    // A normal validation deadline must not delay release recovery.
                    record.next_refresh_at = None;
                    effect = Some(self.stage_provider(record, id, Operation::Deactivate)?);
                }
            }
            Command::Provider { id, result, .. } => return self.receive_provider(id, result, now),
            Command::Persisted { id, success, .. } => return self.finish_write(id, success, now),
            Command::RetryPersistence { .. } => effect = self.retry_write()?,
            Command::Cancel { id, .. } => {
                self.release_provider(id)?;
                return Ok(self.reply(now, None, None, Some(Failure::new(ErrorCode::Cancelled))));
            }
        }
        Ok(self.reply(now, effect, outcome, None))
    }

    fn receive_provider(
        &mut self,
        id: u64,
        result: ProviderReply,
        now: f64,
    ) -> Result<Reply, Failure> {
        let operation = self
            .provider_operation(id)
            .ok_or_else(|| Failure::new(ErrorCode::OperationInProgress))?;
        let unexpected = |session: &mut Self| {
            session.provider_failure(
                operation,
                Failure::new(ErrorCode::UnexpectedProviderResponse),
                now,
            )
        };
        let effect = match (operation, result) {
            (Operation::Activate, ProviderReply::Activated { activation }) => {
                let Ok(mut activation) = activation.normalized() else {
                    return unexpected(self);
                };
                if let Some(requested_key) = self
                    .record
                    .pending_activation
                    .as_ref()
                    .and_then(|attempt| attempt.license_key.as_ref())
                    && activation
                        .license_key
                        .as_ref()
                        .is_some_and(|key| key != requested_key)
                {
                    // An unrelated identity cannot resolve the journaled request.
                    return unexpected(self);
                }
                if activation.license_key.is_none() {
                    activation.license_key = self
                        .record
                        .pending_activation
                        .as_ref()
                        .and_then(|a| a.license_key.clone());
                }
                // Preserve a remotely created instance even if it expires in flight.
                // It grants no access, but must remain available for release or renewal.
                let expired = activation.expired(now);
                let mut record = Self::activated(activation, now);
                if expired {
                    record.status = Status::Expired;
                }
                self.stage(record, AfterSave::Complete, true)?
            }
            (Operation::Validate, ProviderReply::Validated { validation }) => {
                let Ok(validation) = validation.validated() else {
                    return unexpected(self);
                };
                let mut record = self.record.as_ref().clone();
                let activation = record
                    .activation
                    .as_mut()
                    .ok_or_else(|| Failure::new(ErrorCode::InvalidData))?;
                record.last_validated_at = Some(now);
                record.grace_period_expires_at = None;
                record.last_refresh_failure = None;
                if validation.is_valid {
                    if let Some(plan) = validation.plan_identifier {
                        activation.plan_identifier = plan;
                    }
                    if validation
                        .expires_at
                        .is_some_and(|t| t <= activation.activated_at)
                    {
                        return unexpected(self);
                    }
                    activation.expires_at = validation.expires_at;
                    // Expired credentials remain available for renewal validation and deactivation.
                    record.status = if activation.expired(now) {
                        Status::Expired
                    } else {
                        Status::Active
                    };
                } else {
                    record.status = Status::Invalid;
                    record.next_refresh_at =
                        Some(Self::deadline(now, self.policy.validation_interval));
                }
                self.stage(record, AfterSave::ReportRefresh, validation.is_valid)?
            }
            (Operation::Deactivate, ProviderReply::Deactivated) => self.stage_deactivation()?,
            (_, ProviderReply::Failed { failure }) => {
                return self.provider_failure(operation, failure, now);
            }
            _ => return unexpected(self),
        };
        Ok(self.reply(now, Some(effect), None, None))
    }

    fn finish_write(&mut self, id: u64, success: bool, now: f64) -> Result<Reply, Failure> {
        let Some(pending) = self.acknowledge_write(id, success)? else {
            return Ok(self.reply(
                now,
                None,
                None,
                Some(Failure::new(ErrorCode::StorageFailure)),
            ));
        };
        if let Some(verified) = pending.verified_at {
            self.observed_at.set(Some(verified.max(now)));
        }
        self.record = pending.record;
        Ok(match pending.after {
            AfterSave::Complete => self.reply(now, None, None, None),
            AfterSave::ReportRefresh => {
                let mut reply = self.reply(now, None, None, None);
                reply.outcome = Some(Self::refresh_outcome(reply.state.status));
                reply
            }
            AfterSave::BeginProvider { id, operation } => {
                let effect = self.begin_provider(id, operation);
                self.reply(now, Some(effect), None, None)
            }
            AfterSave::ReportFailure => {
                let mut failure = self
                    .record
                    .last_operation_failure
                    .clone()
                    .expect("a failed mutation records its original failure");
                if failure.mutation_outcome() == MutationOutcome::Unknown {
                    failure.code = ErrorCode::MutationOutcomeUnknown;
                    failure.mutation_outcome = Some(MutationOutcome::Unknown);
                }
                self.reply(now, None, None, Some(failure))
            }
        })
    }

    fn release_provider(&mut self, id: u64) -> Result<(), Failure> {
        match self.flight {
            InFlight::Writing {
                acknowledgement: Some(_),
                ..
            }
            | InFlight::Provider {
                receipt: Some(_), ..
            } => Err(Failure::new(ErrorCode::OperationInProgress)),
            InFlight::Writing { .. } | InFlight::Retry(_) => {
                Err(Failure::new(ErrorCode::PersistencePending))
            }
            InFlight::Provider { id: expected, .. } if expected == id => {
                self.flight = InFlight::Idle;
                Ok(())
            }
            _ => Err(Failure::new(ErrorCode::OperationInProgress)),
        }
    }

    fn reply(
        &self,
        now: f64,
        effect: Option<Effect>,
        outcome: Option<LicenseRefreshOutcome>,
        error: Option<Failure>,
    ) -> Reply {
        let refresh = self.refresh_deadline();
        Reply {
            state: self.project_snapshot(now, refresh.ok().flatten()),
            effect,
            outcome,
            error,
            needs_refresh: self.flight.pending().is_some()
                || refresh.is_ok_and(|deadline| deadline.is_none_or(|time| now >= time)),
        }
    }
    fn require_idle(&self) -> Result<(), Failure> {
        match self.flight {
            InFlight::Writing { .. } | InFlight::Retry(_) => {
                Err(Failure::new(ErrorCode::PersistencePending))
            }
            InFlight::Provider { .. } => Err(Failure::new(ErrorCode::OperationInProgress)),
            InFlight::Idle => Ok(()),
        }
    }
    fn provider_operation(&self, id: u64) -> Option<Operation> {
        match self.flight {
            InFlight::Provider {
                id: expected,
                operation,
                receipt: None,
            } if expected == id => Some(operation),
            _ => None,
        }
    }
    fn acknowledge_write(&mut self, id: u64, success: bool) -> Result<Option<Pending>, Failure> {
        if !matches!(self.flight, InFlight::Writing { id: expected, acknowledgement: None, .. } if expected == id)
        {
            return Err(Failure::new(ErrorCode::OperationInProgress));
        }
        let InFlight::Writing { pending, .. } = std::mem::take(&mut self.flight) else {
            unreachable!("the write receipt matched");
        };
        if success {
            Ok(Some(pending))
        } else {
            self.flight = InFlight::Retry(pending);
            Ok(None)
        }
    }
    fn retry_write(&mut self) -> Result<Option<Effect>, Failure> {
        match self.flight {
            InFlight::Writing { .. } => return Err(Failure::new(ErrorCode::OperationInProgress)),
            InFlight::Idle | InFlight::Provider { .. } => return Ok(None),
            InFlight::Retry(_) => {}
        }
        let id = self.next_id()?;
        let InFlight::Retry(pending) = std::mem::take(&mut self.flight) else {
            unreachable!("a failed write is ready to retry");
        };
        Ok(Some(self.begin_write(id, pending, None)))
    }
    fn provider_failure(
        &mut self,
        operation: Operation,
        failure: Failure,
        now: f64,
    ) -> Result<Reply, Failure> {
        if operation == Operation::Validate {
            if failure.code == ErrorCode::Cancelled {
                self.flight = InFlight::Idle;
                return Ok(self.reply(now, None, None, Some(failure)));
            }
            let record = self.validation_failure(failure, now);
            let effect = self.stage(record, AfterSave::ReportRefresh, false)?;
            return Ok(self.reply(now, Some(effect), None, None));
        }
        let mut record = self.record.as_ref().clone();
        if operation == Operation::Activate
            && failure.mutation_outcome() != MutationOutcome::Unknown
        {
            record.pending_activation = None;
        }
        if record.pending_deactivation {
            record.next_refresh_at = Some(Self::retry_deadline(
                now,
                self.policy.failure_retry_interval,
                &failure,
            ));
        }
        record.last_operation_failure = Some(failure);
        let effect = self.stage(record, AfterSave::ReportFailure, false)?;
        Ok(self.reply(now, Some(effect), None, None))
    }
    fn start_provider(&mut self, operation: Operation) -> Result<Effect, Failure> {
        let id = self.next_id()?;
        Ok(self.begin_provider(id, operation))
    }
    fn begin_provider(&mut self, id: u64, operation: Operation) -> Effect {
        let (license_key, activation) = match operation {
            Operation::Activate => (
                self.record
                    .pending_activation
                    .as_ref()
                    .and_then(|pending| pending.license_key.clone()),
                None,
            ),
            Operation::Validate | Operation::Deactivate => (None, self.record.activation.clone()),
        };
        self.flight = InFlight::Provider {
            id,
            operation,
            receipt: None,
        };
        Effect::Provider {
            id,
            operation,
            license_key,
            activation,
        }
    }
    fn next_id(&mut self) -> Result<u64, Failure> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| Failure::new(ErrorCode::InvalidData))?;
        Ok(self.sequence)
    }
    fn stage_provider(
        &mut self,
        record: Record,
        id: u64,
        operation: Operation,
    ) -> Result<Effect, Failure> {
        self.stage(record, AfterSave::BeginProvider { id, operation }, false)
    }
    fn stage(
        &mut self,
        record: Record,
        after: AfterSave,
        verified: bool,
    ) -> Result<Effect, Failure> {
        // Persistence receipts belong to one write attempt, never to the provider
        // operation that preceded or follows it. Late acknowledgements cannot
        // commit another attempt or advance a later phase of deactivation.
        let id = self.next_id()?;
        let mut record = record;
        let verified_at = if verified {
            record.last_validated_at
        } else {
            None
        };
        record.observed_at = verified_at.or(self.observed_at.get());
        if verified {
            record.next_refresh_at = record
                .last_validated_at
                .map(|now| Self::deadline(now, self.policy.validation_interval));
        }
        Ok(self.begin_write(
            id,
            Pending {
                record: Arc::new(record),
                after,
                verified_at,
            },
            self.flight.reported_operation(),
        ))
    }
    fn begin_write(&mut self, id: u64, pending: Pending, operation: Option<Operation>) -> Effect {
        let effect = Effect::Persist {
            id,
            record: Arc::clone(&pending.record),
        };
        self.flight = InFlight::Writing {
            id,
            operation,
            pending,
            acknowledgement: None,
        };
        effect
    }
    fn activated(activation: Activation, now: f64) -> Record {
        Record {
            activation: Some(activation),
            status: Status::Active,
            last_validated_at: Some(now),
            ..Record::default()
        }
    }
    fn stage_deactivation(&mut self) -> Result<Effect, Failure> {
        self.stage(
            Record {
                status: Status::Deactivated,
                ..Record::default()
            },
            AfterSave::ReportRefresh,
            false,
        )
    }
    fn refresh_outcome(status: Status) -> LicenseRefreshOutcome {
        match status {
            Status::Active => LicenseRefreshOutcome::Validated,
            Status::GracePeriod => LicenseRefreshOutcome::GracePeriod,
            Status::Expired => LicenseRefreshOutcome::Expired,
            Status::Invalid | Status::Unlicensed => LicenseRefreshOutcome::Invalid,
            Status::Deactivated => LicenseRefreshOutcome::Deactivated,
        }
    }
    fn validation_failure(&self, failure: Failure, now: f64) -> Record {
        let mut record = self.record.as_ref().clone();
        let was_licensed = record.effective_status(now).is_licensed();
        record.status = match failure.code {
            ErrorCode::ExpiredLicense => Status::Expired,
            _ => Status::Invalid,
        };
        let grace = match failure.code {
            ErrorCode::TransportFailure
            | ErrorCode::RequestFailure
            | ErrorCode::UnexpectedProviderResponse => Some(self.policy.failure_grace_period),
            ErrorCode::ServerFailure | ErrorCode::RateLimited => {
                Some(self.policy.server_failure_grace_period)
            }
            _ => None,
        };
        let retry_interval = if grace.is_some() {
            self.policy.failure_retry_interval
        } else {
            self.policy.validation_interval
        };
        record.next_refresh_at = Some(Self::retry_deadline(now, retry_interval, &failure));
        record.last_refresh_failure = Some(failure);
        if let Some(grace) = grace.filter(|g| *g > 0.0 && was_licensed)
            && let Some(last) = record.last_validated_at.filter(|t| *t <= now + 1.0)
        {
            let until = [
                record.grace_period_expires_at,
                record.activation.as_ref().and_then(|a| a.expires_at),
            ]
            .into_iter()
            .flatten()
            .fold(Self::deadline(last, grace), f64::min);
            if until > now {
                record.status = Status::GracePeriod;
                record.grace_period_expires_at = Some(until);
            }
        }
        if record.status != Status::GracePeriod {
            record.grace_period_expires_at = None;
        }
        record
    }
    fn snapshot_access(&self, now: f64) -> (&Record, RecordAccess<'_>) {
        let mut access = self.record.access();
        let Some(pending) = self.flight.pending() else {
            return (&self.record, access);
        };
        if pending.record.pending_deactivation {
            return (&pending.record, pending.record.access());
        }
        // A pending write may restrict an existing grant, but never establish or
        // renew one. Keep the committed identity/plan until storage acknowledges it.
        if !access.effective_status(now).is_licensed() {
            return (&self.record, access);
        }
        let candidate = pending.record.access();
        let status = candidate.effective_status(now);
        if !status.is_licensed() {
            access.status = status;
            access.grace_period_expires_at = None;
            access.last_validated_at = candidate.last_validated_at;
            access.last_refresh_failure = candidate.last_refresh_failure;
        } else {
            if status == Status::GracePeriod {
                access.status = Status::GracePeriod;
                access.grace_period_expires_at = earliest_deadline(
                    access.grace_period_expires_at,
                    candidate.grace_period_expires_at,
                );
                access.last_refresh_failure = candidate.last_refresh_failure;
            }
            access.expires_at = earliest_deadline(access.expires_at, candidate.expires_at);
        }
        (&self.record, access)
    }

    pub fn snapshot(&self, now: f64) -> State {
        self.observe(now);
        self.project_snapshot(now, self.refresh_deadline().ok().flatten())
    }

    fn project_snapshot(&self, now: f64, next_refresh_at: Option<f64>) -> State {
        let effective_now = self.observed_at.get().unwrap_or(now).max(now);
        let (record, access) = self.snapshot_access(effective_now);
        let rolled_back = now + 1.0 < effective_now;
        let status = if valid_time(now).is_err() || (rolled_back && access.status.is_licensed()) {
            Status::Invalid
        } else {
            access.effective_status(effective_now)
        };
        let licensed = status.is_licensed();
        let activation = record.activation.as_ref();
        let entitled = activation.filter(|_| licensed);
        let expires_at = access.expires_at.filter(|_| licensed);
        let grace_period_expires_at = access
            .grace_period_expires_at
            .filter(|_| status == Status::GracePeriod);
        let active = self.flight.reported_operation();
        State {
            plan: Plan {
                identifier: entitled
                    .map_or_else(|| "unlicensed".into(), |a| a.plan_identifier.clone()),
                is_licensed: licensed,
                expires_at,
            },
            source: activation.map(|a| a.source.clone()),
            status,
            last_validated_at: access.last_validated_at,
            grace_period_expires_at,
            last_refresh_failure: if (rolled_back
                || access.last_validated_at.is_some_and(|t| t > now + 1.0))
                && access.status.is_licensed()
            {
                Some(Failure::new(ErrorCode::ClockRollback))
            } else {
                access.last_refresh_failure.cloned()
            },
            is_activating: active == Some(Operation::Activate),
            is_refreshing: active == Some(Operation::Validate),
            is_deactivating: active == Some(Operation::Deactivate),
            has_activation: activation.is_some(),
            has_pending_persistence: self.flight.pending().is_some(),
            has_pending_deactivation: record.pending_deactivation,
            next_transition_at: [expires_at, grace_period_expires_at]
                .into_iter()
                .flatten()
                .filter(|t| *t > effective_now)
                .min_by(f64::total_cmp),
            next_refresh_at,
            has_pending_activation: record.pending_activation.is_some(),
            last_operation_failure: record.last_operation_failure.clone(),
        }
    }
    fn observe(&self, now: f64) {
        if valid_time(now).is_ok() {
            self.observed_at
                .set(Some(self.observed_at.get().map_or(now, |old| old.max(now))));
        }
    }
    fn deadline(now: f64, interval: f64) -> f64 {
        (now + interval).min(253402300799.0)
    }
    fn retry_deadline(now: f64, interval: f64, failure: &Failure) -> f64 {
        Self::deadline(
            now,
            interval.max(failure.retry_after_seconds.unwrap_or(0) as f64),
        )
    }
    /// An admitted refresh is due immediately when it has no deadline.
    fn refresh_deadline(&self) -> Result<Option<f64>, LicenseRefreshOutcome> {
        if self.record.pending_deactivation {
            return Ok(self.record.next_refresh_at);
        }
        if self.record.pending_activation.is_some() || self.record.activation.is_none() {
            return Err(LicenseRefreshOutcome::SkippedNoActivation);
        }
        if !self.policy.is_enabled {
            return Err(LicenseRefreshOutcome::SkippedRefreshDisabled);
        }
        Ok(self.record.next_refresh_at.or_else(|| {
            self.record
                .last_validated_at
                .map(|last| Self::deadline(last, self.policy.validation_interval))
        }))
    }
}

fn earliest_deadline(first: Option<f64>, second: Option<f64>) -> Option<f64> {
    match (first, second) {
        (Some(first), Some(second)) => Some(first.min(second)),
        (first, second) => first.or(second),
    }
}
