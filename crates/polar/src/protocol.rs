//! Versioned public Polar license operations. No merchant token or billing API.
mod fields;

use fields::{Member, Text};
use reqwest::{StatusCode, header::HeaderValue};
use serde::{Deserialize, Serialize};
use software_licensing::{
    Activation, ErrorCode, Failure, MutationOutcome, Operation, ProviderReply, Validation,
    identifier, required_license_key, valid_time,
};
use std::borrow::Cow;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use zeroize::Zeroizing;

/// The reviewed Polar contract. A removed version must never revoke a saved license.
pub const API_VERSION: &str = "2026-10";
pub(crate) const MAX_RESPONSE_BYTES: usize = 524_288;
const SOURCE: &str = "polar";

fn attempts() -> u32 {
    3
}
fn delay() -> f64 {
    0.2
}
fn maximum_delay() -> f64 {
    30.0
}
fn request_timeout() -> f64 {
    30.0
}
fn operation_timeout() -> f64 {
    60.0
}

/// Explicit environment selection prevents sandbox license keys reaching production.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Production,
    Sandbox,
}
impl Environment {
    pub(crate) fn origin(self) -> &'static str {
        match self {
            Self::Production => "https://api.polar.sh",
            Self::Sandbox => "https://sandbox-api.polar.sh",
        }
    }
}

/// Organization and nonempty benefit allowlist required for every accepted license.
/// IDs use canonical lowercase UUID version 4 with the RFC variant.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LicenseScope {
    pub organization_id: String,
    pub benefit_ids: Vec<String>,
}
impl LicenseScope {
    fn admits_benefit(&self, benefit: &str) -> bool {
        self.benefit_ids.iter().any(|id| id == benefit)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolarLicenseConfig {
    pub activation_instance_name: String,
    pub license_scope: LicenseScope,
    pub environment: Environment,
    #[serde(default = "attempts")]
    pub maximum_request_attempts: u32,
    #[serde(default = "delay")]
    pub base_retry_delay: f64,
    #[serde(default = "maximum_delay")]
    pub maximum_retry_delay: f64,
    /// Includes sending the request and consuming its complete response body.
    #[serde(default = "request_timeout")]
    pub request_timeout_seconds: f64,
    /// Includes every attempt, response body and retry sleep.
    #[serde(default = "operation_timeout")]
    pub operation_timeout_seconds: f64,
}
impl PolarLicenseConfig {
    pub fn validated(&self) -> Result<(), Failure> {
        self.validated_instance_name().map(|_| ())
    }

    pub(crate) fn validated_instance_name(&self) -> Result<String, Failure> {
        let name = identifier(&self.activation_instance_name).map_err(|_| bad_configuration())?;
        canonical_uuid(&self.license_scope.organization_id).map_err(|_| bad_configuration())?;
        let benefits = &self.license_scope.benefit_ids;
        if benefits.is_empty() || benefits.len() > 128 {
            return Err(bad_configuration());
        }
        for (index, id) in benefits.iter().enumerate() {
            canonical_uuid(id).map_err(|_| bad_configuration())?;
            if benefits[..index].contains(id) {
                return Err(bad_configuration());
            }
        }
        if !(1..=5).contains(&self.maximum_request_attempts)
            || !positive_duration(self.base_retry_delay)
            || !positive_duration(self.maximum_retry_delay)
            || self.base_retry_delay > self.maximum_retry_delay
            || self.maximum_retry_delay > 300.0
            || !positive_duration(self.request_timeout_seconds)
            || !positive_duration(self.operation_timeout_seconds)
            || self.request_timeout_seconds > 300.0
            || self.operation_timeout_seconds > 600.0
            || self.request_timeout_seconds > self.operation_timeout_seconds
        {
            return Err(bad_configuration());
        }
        Ok(name)
    }
}
fn canonical_uuid(value: &str) -> Result<(), Failure> {
    let bytes = value.as_bytes();
    if bytes.len() != 36 || bytes[14] != b'4' || !b"89ab".contains(&bytes[19]) {
        return Err(bad_response());
    }
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 8 | 13 | 18 | 23) {
            if *byte != b'-' {
                return Err(bad_response());
            }
        } else if !byte.is_ascii_digit() && !(b'a'..=b'f').contains(byte) {
            return Err(bad_response());
        }
    }
    Ok(())
}
fn positive_duration(seconds: f64) -> bool {
    std::time::Duration::try_from_secs_f64(seconds).is_ok_and(|d| !d.is_zero())
}
fn bad_configuration() -> Failure {
    Failure::new(ErrorCode::InvalidProviderConfiguration)
}
fn bad_response() -> Failure {
    Failure::new(ErrorCode::UnexpectedProviderResponse)
}

/// Credential-bearing intent; intentionally does not implement Debug.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Intent {
    pub operation: Operation,
    pub license_key: Option<String>,
    pub activation: Option<Activation>,
}
pub(crate) enum ExpectedReply {
    Activate(Zeroizing<String>),
    Validate(SavedIdentity),
    Deactivate,
}

pub(crate) struct SavedIdentity {
    key: Zeroizing<String>,
    instance: String,
    benefit: String,
}

impl ExpectedReply {
    pub(crate) fn url(&self, origin: &str) -> String {
        let path = match self {
            Self::Activate(_) => "activate",
            Self::Validate(_) => "validate",
            Self::Deactivate => "deactivate",
        };
        format!("{origin}/v1/customer-portal/license-keys/{path}")
    }
}

#[derive(Serialize)]
struct RequestBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    activation_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    benefit_id: Option<&'a str>,
    key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
    organization_id: &'a str,
}

pub(crate) struct HttpResponse {
    pub status: StatusCode,
    pub body: String,
    pub retry_after: Option<HeaderValue>,
    pub version_confirmed: bool,
}

impl HttpResponse {
    fn has_standard_status(&self) -> bool {
        self.status.as_u16() < 600
    }

    fn expected_rejection_error(&self) -> Option<&'static str> {
        if !self.version_confirmed {
            return None;
        }
        match self.status {
            StatusCode::NOT_FOUND => Some("ResourceNotFound"),
            StatusCode::FORBIDDEN => Some("NotPermitted"),
            _ => None,
        }
    }

    /// These responses establish their outcome from the headers alone.
    pub(crate) fn skip_body(&self) -> bool {
        (self.status.is_client_error() && self.expected_rejection_error().is_none())
            || self.status.is_server_error()
            || !self.has_standard_status()
    }
}
pub(crate) enum Decision {
    Complete(Result<ProviderReply, Failure>),
    Retry { delay: f64, rejection: Failure },
}

/// Uses the configuration already validated by the provider constructor.
pub(crate) fn request(
    config: &PolarLicenseConfig,
    intent: Intent,
) -> Result<(ExpectedReply, String), Failure> {
    let encode = |key, activation_id, benefit_id, label| {
        serde_json::to_string(&RequestBody {
            activation_id,
            benefit_id,
            key,
            label,
            organization_id: &config.license_scope.organization_id,
        })
        .map_err(|_| bad_configuration())
    };
    match intent.operation {
        Operation::Activate => {
            if intent.activation.is_some() {
                return Err(bad_configuration());
            }
            let key = Zeroizing::new(required_license_key(
                intent.license_key.unwrap_or_default(),
            )?);
            let body = encode(&key, None, None, Some(&config.activation_instance_name))?;
            Ok((ExpectedReply::Activate(key), body))
        }
        Operation::Validate | Operation::Deactivate => {
            let activation = intent.activation.ok_or_else(bad_configuration)?;
            if activation.source != SOURCE
                || !config
                    .license_scope
                    .admits_benefit(&activation.plan_identifier)
            {
                return Err(Failure::new(ErrorCode::InvalidLicense));
            }
            let mut activation = activation.normalized()?;
            let key = Zeroizing::new(
                activation
                    .license_key
                    .take()
                    .ok_or_else(bad_configuration)?,
            );
            let instance = activation
                .activation_identifier
                .take()
                .ok_or_else(bad_configuration)?;
            canonical_uuid(&instance).map_err(|_| bad_configuration())?;
            let validating = intent.operation == Operation::Validate;
            let benefit = std::mem::take(&mut activation.plan_identifier);
            let body = encode(
                &key,
                Some(&instance),
                validating.then_some(benefit.as_str()),
                None,
            )?;
            let expected = if validating {
                ExpectedReply::Validate(SavedIdentity {
                    key,
                    instance,
                    benefit,
                })
            } else {
                ExpectedReply::Deactivate
            };
            Ok((expected, body))
        }
    }
}
/// A successful activation retains its device identity even if expiration occurs
/// while the response is in flight. The core persists it without granting access.
pub(crate) fn respond(
    config: &PolarLicenseConfig,
    expected: &ExpectedReply,
    response: HttpResponse,
    attempt: u32,
    now: f64,
) -> Decision {
    if response.body.len() > MAX_RESPONSE_BYTES || !response.has_standard_status() {
        return Decision::Complete(Err(bad_response()));
    }
    // Versioned response evidence survives an unavailable local wall clock.
    let now = valid_time(now).is_ok().then_some(now);
    let read_only = matches!(expected, ExpectedReply::Validate(_));
    if response.status.is_success() {
        let deactivating = matches!(expected, ExpectedReply::Deactivate);
        let result = match response.status {
            StatusCode::OK if response.version_confirmed && !deactivating => {
                parse(config, expected, &response.body, now)
            }
            StatusCode::NO_CONTENT
                if response.version_confirmed && deactivating && response.body.is_empty() =>
            {
                Ok(ProviderReply::Deactivated)
            }
            _ => Err(bad_response()),
        };
        return Decision::Complete(result.map_err(|mut failure| {
            if !read_only && failure.mutation_outcome.is_none() {
                failure.mutation_outcome = Some(MutationOutcome::Unknown);
            }
            failure
        }));
    }

    let retry_advice = retry_after(response.retry_after.as_ref(), now);
    let retryable = (response.status == StatusCode::TOO_MANY_REQUESTS
        && (read_only || response.version_confirmed))
        || (read_only && response.status.is_server_error());
    if retryable
        && attempt < config.maximum_request_attempts
        && let Ok(retry_advice) = retry_advice
    {
        let wait =
            retry_advice.unwrap_or(config.base_retry_delay * 2f64.powi((attempt - 1) as i32));
        if wait <= config.maximum_retry_delay {
            return Decision::Retry {
                delay: wait,
                rejection: http_failure(&response, Some(wait), read_only),
            };
        }
    }
    Decision::Complete(Err(http_failure(
        &response,
        retry_advice.unwrap_or_default(),
        read_only,
    )))
}
fn parse(
    config: &PolarLicenseConfig,
    expected: &ExpectedReply,
    body: &str,
    now: Option<f64>,
) -> Result<ProviderReply, Failure> {
    let (mut license, mut instance, expected_key, saved) = match expected {
        ExpectedReply::Activate(key) => {
            let (instance, license) = fields::reply(body, Member::LicenseKey)?;
            (license, instance, key.as_str(), None)
        }
        ExpectedReply::Validate(saved) => {
            let (license, instance) = fields::reply(body, Member::Activation)?;
            (license, instance, saved.key.as_str(), Some(saved))
        }
        ExpectedReply::Deactivate => return Err(bad_response()),
    };
    license.require_object()?;
    let license_id = uuid_field(license.take(Member::Id))?;
    let org = uuid_field(license.take(Member::OrganizationId))?;
    let benefit = uuid_field(license.take(Member::BenefitId))?;
    let identity_failure = || {
        if saved.is_some() {
            bad_response()
        } else {
            Failure::new(ErrorCode::InvalidLicense)
        }
    };
    // The validation request already admitted the saved benefit to the allowlist.
    if org != config.license_scope.organization_id
        || !saved.map_or_else(
            || config.license_scope.admits_benefit(&benefit),
            |identity| identity.benefit == benefit.as_ref(),
        )
        || license.take(Member::Key).value().as_deref() != Some(expected_key)
    {
        return Err(identity_failure());
    }
    instance.require_object()?;
    let instance_id = uuid_field(instance.take(Member::Id))?;
    if uuid_field(instance.take(Member::LicenseKeyId))? != license_id
        || saved.is_some_and(|identity| identity.instance != instance_id.as_ref())
    {
        return Err(identity_failure());
    }
    match license.take(Member::Status).value().as_deref() {
        Some("granted") => {}
        Some("revoked" | "disabled") => return Err(Failure::new(ErrorCode::InvalidLicense)),
        _ => return Err(bad_response()),
    }
    // Both subscriptions and perpetual purchases may have null expiry. Never infer
    // product tier or lifetime ownership from this field; benefit identity owns that.
    let expires_at = date(license.take(Member::ExpiresAt))?;
    if saved.is_some() {
        if let Some(expires_at) = expires_at
            && expires_at <= now.ok_or_else(bad_response)?
        {
            return Err(Failure::new(ErrorCode::ExpiredLicense));
        }
        return Ok(ProviderReply::Validated {
            validation: Validation {
                is_valid: true,
                plan_identifier: Some(benefit.into_owned()),
                expires_at,
            },
        });
    }
    let activated_at = date(instance.take(Member::CreatedAt))?.ok_or_else(bad_response)?;
    Ok(ProviderReply::Activated {
        activation: Activation {
            source: SOURCE.into(),
            plan_identifier: benefit.into_owned(),
            activated_at,
            license_key: Some(expected_key.into()),
            activation_identifier: Some(instance_id.into_owned()),
            expires_at,
        }
        .normalized()
        .map_err(|_| bad_response())?,
    })
}
fn uuid_field(field: Text<'_>) -> Result<Cow<'_, str>, Failure> {
    let value = field.value().ok_or_else(bad_response)?;
    canonical_uuid(&value)?;
    Ok(value)
}
fn date(field: Text<'_>) -> Result<Option<f64>, Failure> {
    if matches!(field, Text::Null) {
        return Ok(None);
    }
    let value = field.value().ok_or_else(bad_response)?;
    let date = OffsetDateTime::parse(&value, &Rfc3339).map_err(|_| bad_response())?;
    let seconds = date.unix_timestamp() as f64 + f64::from(date.nanosecond()) / 1e9;
    valid_time(seconds).map_err(|_| bad_response())?;
    Ok(Some(seconds))
}

fn http_failure(response: &HttpResponse, retry_delay: Option<f64>, read_only: bool) -> Failure {
    let status = response.status;
    let confirmed_rejection = status.is_client_error() && response.version_confirmed;
    // Unsupported/removed API versions also produce 404 without Polar-Version.
    // Generic proxy/router errors cannot establish the result of a license operation.
    let code = match status {
        StatusCode::TOO_MANY_REQUESTS => ErrorCode::RateLimited,
        status if status.is_server_error() => ErrorCode::ServerFailure,
        _ if response
            .expected_rejection_error()
            .is_some_and(|expected| fields::is_rejection(&response.body, expected)) =>
        {
            ErrorCode::InvalidLicense
        }
        _ => ErrorCode::RequestFailure,
    };
    let mut failure = Failure::new(code);
    failure.status_code = Some(status.as_u16());
    failure.retry_after_seconds = retry_delay.map(|d| d.ceil() as u64);
    if !read_only {
        failure.mutation_outcome = Some(if confirmed_rejection {
            MutationOutcome::NotApplied
        } else {
            MutationOutcome::Unknown
        });
    }
    failure
}
// A valid absolute date without a clock blocks automatic retry. Missing or
// malformed advice still allows the configured backoff.
fn retry_after(header: Option<&HeaderValue>, now: Option<f64>) -> Result<Option<f64>, ()> {
    let Some(value) = header.and_then(|value| value.to_str().ok()).map(str::trim) else {
        return Ok(None);
    };
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(Some(value.parse::<f64>().unwrap_or(f64::INFINITY)));
    }
    let Some(date) = httpdate::parse_http_date(value)
        .ok()
        .and_then(|date| date.duration_since(std::time::UNIX_EPOCH).ok())
    else {
        return Ok(None);
    };
    Ok(Some((date.as_secs_f64() - now.ok_or(())?).max(0.0)))
}
