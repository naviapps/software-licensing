use crate::{
    model::{checked_identifier, checked_plan_identifier, normalize_identifier},
    *,
};
/// Host-owned native access callbacks share their value mapping here.
pub struct AccessInput {
    pub source: String,
    pub plan_identifier: String,
    pub operation: Operation,
    pub activation: Option<Activation>,
    pub license_key: Option<String>,
    pub has_access: Option<bool>,
    pub now: f64,
}
/// Return `None` when the host needs to check access before supplying a reply.
pub fn access_reply(mut input: AccessInput) -> Result<Option<ProviderReply>, Failure> {
    valid_time(input.now)?;
    normalize_identifier(&mut input.source, checked_identifier)?;
    normalize_identifier(&mut input.plan_identifier, checked_plan_identifier)?;
    let matches_activation = input.activation.as_ref().is_some_and(|a| {
        a.source == input.source
            && a.plan_identifier == input.plan_identifier
            && a.license_key.is_none()
            && a.activation_identifier.is_none()
            && a.expires_at.is_none()
    });
    let reply = match (input.operation, input.has_access) {
        (Operation::Activate, _) if input.license_key.is_some() => {
            rejected(ErrorCode::InvalidLicenseKey)
        }
        (Operation::Validate, _) if !matches_activation => validated(false),
        (Operation::Deactivate, _) if matches_activation => ProviderReply::Deactivated,
        (Operation::Deactivate, _) | (_, Some(false)) => rejected(ErrorCode::InvalidLicense),
        (_, None) => return Ok(None),
        (Operation::Activate, Some(true)) => ProviderReply::Activated {
            activation: Activation {
                source: input.source,
                plan_identifier: input.plan_identifier,
                activated_at: input.now,
                license_key: None,
                activation_identifier: None,
                expires_at: None,
            },
        },
        (Operation::Validate, Some(true)) => validated(true),
    };
    Ok(Some(reply))
}

fn validated(is_valid: bool) -> ProviderReply {
    ProviderReply::Validated {
        validation: Validation {
            is_valid,
            plan_identifier: None,
            expires_at: None,
        },
    }
}

fn rejected(code: ErrorCode) -> ProviderReply {
    ProviderReply::Failed {
        failure: Failure {
            mutation_outcome: Some(MutationOutcome::NotApplied),
            ..Failure::new(code)
        },
    }
}
