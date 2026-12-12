use crate::{
    protocol::{API_VERSION, Decision, Environment, HttpResponse, Intent, request, respond},
    test_fixtures::{
        BENEFIT, CREATED, INSTANCE, ORGANIZATION, OTHER, acknowledge_save, activation, config,
        granted_response, intent, pending_save, restore_session,
    },
};
use serde_json::{Value, json};
use software_licensing::{
    Activation, Command, Effect, ErrorCode, Failure, MutationOutcome, Operation, ProviderReply,
    Record, Reply, Session, Status,
};

const NOW: f64 = CREATED + 100.0;

fn response(status: u16, value: Option<Value>) -> HttpResponse {
    HttpResponse {
        status: reqwest::StatusCode::from_u16(status).unwrap(),
        body: value.map_or_else(String::new, |v| v.to_string()),
        retry_after: None,
        version_confirmed: true,
    }
}
fn decision(operation: Operation, status: u16, value: Option<Value>) -> Decision {
    decide(intent(operation), response(status, value))
}
fn decide(intent: Intent, response: HttpResponse) -> Decision {
    let config = config();
    let (request, _) = request(&config, intent).unwrap();
    respond(&config, &request, response, 1, NOW)
}
fn complete(decision: Decision) -> Result<ProviderReply, Failure> {
    match decision {
        Decision::Complete(result) => result,
        Decision::Retry { .. } => panic!("Expected completion"),
    }
}
fn failure(decision: Decision) -> Failure {
    complete(decision).err().expect("Expected failure")
}
fn session_reply(decision: Decision) -> ProviderReply {
    complete(decision).unwrap_or_else(|failure| ProviderReply::Failed { failure })
}
fn complete_provider_effect(
    session: &mut Session,
    start: Reply,
    expected_operation: Operation,
    expected_activation: Option<&Activation>,
    response: HttpResponse,
) -> Reply {
    let Some(Effect::Provider {
        id,
        operation,
        license_key,
        activation,
    }) = start.effect
    else {
        panic!("Expected provider effect for {expected_operation:?}");
    };
    assert_eq!(operation, expected_operation);
    assert_eq!(activation.as_ref(), expected_activation);
    let result = session_reply(decide(
        Intent {
            operation,
            license_key,
            activation,
        },
        response,
    ));
    session
        .dispatch(Command::Provider {
            id,
            result,
            now: NOW,
        })
        .unwrap()
}

#[test]
fn fixed_versioned_public_json_requests_do_not_send_tokens_or_usage() {
    for environment in [Environment::Production, Environment::Sandbox] {
        let mut cfg = config();
        cfg.environment = environment;
        for operation in [
            Operation::Activate,
            Operation::Validate,
            Operation::Deactivate,
        ] {
            let (request, body) = request(&cfg, intent(operation)).unwrap();
            let base = if environment == Environment::Production {
                "https://api.polar.sh"
            } else {
                "https://sandbox-api.polar.sh"
            };
            let action = match operation {
                Operation::Activate => "activate",
                Operation::Validate => "validate",
                Operation::Deactivate => "deactivate",
            };
            assert_eq!(
                request.url(cfg.environment.origin()),
                format!("{base}/v1/customer-portal/license-keys/{action}")
            );
            let expected = match operation {
                Operation::Activate => json!({
                    "key": "TEST-KEY", "label": "Fixture", "organization_id": ORGANIZATION,
                }),
                Operation::Validate => json!({
                    "activation_id": INSTANCE, "benefit_id": BENEFIT,
                    "key": "TEST-KEY", "organization_id": ORGANIZATION,
                }),
                Operation::Deactivate => json!({
                    "activation_id": INSTANCE, "key": "TEST-KEY", "organization_id": ORGANIZATION,
                }),
            };
            assert_eq!(body, expected.to_string());
        }
    }
    let mut input = intent(Operation::Activate);
    input.license_key = Some(" quote\"&=\\\n key ".into());
    let (_, body) = request(&config(), input).unwrap();
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["key"], "quote\"&=\\key");
}
#[test]
fn valid_activation_and_validation_preserve_benefit_and_optional_expiration() {
    for operation in [Operation::Activate, Operation::Validate] {
        for (expires, expected_expiry) in [
            (Value::Null, None),
            (json!("2023-11-15T22:13:20.125Z"), Some(CREATED + 86400.125)),
        ] {
            let mut value = granted_response(operation);
            let key = if operation == Operation::Activate {
                &mut value["license_key"]
            } else {
                &mut value
            };
            key["expires_at"] = expires;
            match complete(decision(operation, 200, Some(value))).unwrap() {
                ProviderReply::Activated { activation } => {
                    assert_eq!(activation.source, "polar");
                    assert_eq!(activation.plan_identifier, BENEFIT);
                    assert_eq!(activation.activation_identifier.as_deref(), Some(INSTANCE));
                    assert_eq!(activation.activated_at, CREATED);
                    assert_eq!(activation.expires_at, expected_expiry);
                }
                ProviderReply::Validated { validation } => {
                    assert!(validation.is_valid);
                    assert_eq!(validation.plan_identifier.as_deref(), Some(BENEFIT));
                    assert_eq!(validation.expires_at, expected_expiry);
                }
                _ => panic!("Expected accepted key"),
            }
        }
    }
}
#[test]
fn scope_key_and_activation_identity_must_match_for_both_success_shapes() {
    for operation in [Operation::Activate, Operation::Validate] {
        let prefix = if operation == Operation::Activate {
            "/license_key"
        } else {
            ""
        };
        let activation_prefix = if operation == Operation::Activate {
            ""
        } else {
            "/activation"
        };
        for (pointer, replacement) in [
            (format!("{prefix}/organization_id"), json!(OTHER)),
            (format!("{prefix}/benefit_id"), json!(OTHER)),
            (format!("{prefix}/key"), json!("DIFFERENT-KEY")),
            (format!("{activation_prefix}/license_key_id"), json!(OTHER)),
        ] {
            let mut value = granted_response(operation);
            *value.pointer_mut(&pointer).unwrap() = replacement;
            let failure = failure(decision(operation, 200, Some(value)));
            assert_eq!(
                failure.code,
                if operation == Operation::Validate {
                    ErrorCode::UnexpectedProviderResponse
                } else {
                    ErrorCode::InvalidLicense
                }
            );
            assert_eq!(
                failure.mutation_outcome,
                if operation == Operation::Activate {
                    Some(MutationOutcome::Unknown)
                } else {
                    None
                }
            );
        }
        for pointer in [
            format!("{prefix}/id"),
            format!("{prefix}/organization_id"),
            format!("{prefix}/benefit_id"),
            format!("{activation_prefix}/id"),
        ] {
            let mut value = granted_response(operation);
            *value.pointer_mut(&pointer).unwrap() = json!("malformed");
            assert_eq!(
                failure(decision(operation, 200, Some(value))).code,
                ErrorCode::UnexpectedProviderResponse
            );
        }
    }
    let mut value = granted_response(Operation::Validate);
    value["activation"]["id"] = json!(OTHER);
    assert_eq!(
        failure(decision(Operation::Validate, 200, Some(value))).code,
        ErrorCode::UnexpectedProviderResponse
    );

    let mut configuration = config();
    configuration.license_scope.benefit_ids.push(OTHER.into());
    let mut value = granted_response(Operation::Validate);
    value["benefit_id"] = json!(OTHER);
    let (request, _) = request(&configuration, intent(Operation::Validate)).unwrap();
    let result = respond(&configuration, &request, response(200, Some(value)), 1, NOW);
    assert_eq!(failure(result).code, ErrorCode::UnexpectedProviderResponse);
}
#[test]
fn successful_response_requires_explicit_expiry_status_and_created_identity() {
    for operation in [Operation::Activate, Operation::Validate] {
        for missing in [true, false] {
            let mut value = granted_response(operation);
            let key = if operation == Operation::Activate {
                &mut value["license_key"]
            } else {
                &mut value
            };
            if missing {
                key.as_object_mut().unwrap().remove("expires_at");
            } else {
                key["expires_at"] = json!("bad-date");
            }
            assert_eq!(
                failure(decision(operation, 200, Some(value))).code,
                ErrorCode::UnexpectedProviderResponse
            );
        }
        for status in ["revoked", "disabled", "active", "GRANTED"] {
            let mut value = granted_response(operation);
            let key = if operation == Operation::Activate {
                &mut value["license_key"]
            } else {
                &mut value
            };
            key["status"] = json!(status);
            assert_eq!(
                failure(decision(operation, 200, Some(value))).code,
                if matches!(status, "revoked" | "disabled") {
                    ErrorCode::InvalidLicense
                } else {
                    ErrorCode::UnexpectedProviderResponse
                }
            );
        }
    }
    for created in [Value::Null, json!("invalid"), json!(1)] {
        let mut value = granted_response(Operation::Activate);
        value["created_at"] = created;
        assert_eq!(
            failure(decision(Operation::Activate, 200, Some(value))).code,
            ErrorCode::UnexpectedProviderResponse
        );
    }
}
#[test]
fn expired_in_flight_activation_retains_release_identity_and_validation_rejects_elapsed_key() {
    let expiry = CREATED + 50.0;
    let mut created = granted_response(Operation::Activate);
    created["license_key"]["expires_at"] = json!("2023-11-14T22:14:10Z");
    let ProviderReply::Activated { activation } =
        complete(decision(Operation::Activate, 200, Some(created))).unwrap()
    else {
        panic!("Need activation identity")
    };
    assert_eq!(activation.expires_at, Some(expiry));
    assert!(activation.expired(NOW));
    assert_eq!(activation.activation_identifier.as_deref(), Some(INSTANCE));
    let mut checked = granted_response(Operation::Validate);
    checked["expires_at"] = json!("2023-11-14T22:14:10Z");
    assert_eq!(
        failure(decision(Operation::Validate, 200, Some(checked))).code,
        ErrorCode::ExpiredLicense
    );
}
#[test]
fn only_versioned_empty_204_confirms_deactivation() {
    assert!(matches!(
        complete(decision(Operation::Deactivate, 204, None)),
        Ok(ProviderReply::Deactivated)
    ));
    for (status, value) in [
        (200, None),
        (200, Some(json!({"deactivated":true}))),
        (204, Some(json!({}))),
        (404, Some(json!({"error":"ResourceNotFound"}))),
    ] {
        let failed = failure(decision(Operation::Deactivate, status, value));
        assert_ne!(failed.code, ErrorCode::Cancelled);
    }
}
#[test]
fn typed_rejections_differ_from_generic_version_router_404_and_never_echo_provider_input() {
    for operation in [
        Operation::Activate,
        Operation::Validate,
        Operation::Deactivate,
    ] {
        for (status, kind, version, expected) in [
            (
                404,
                "ResourceNotFound",
                Some(API_VERSION),
                ErrorCode::InvalidLicense,
            ),
            (404, "ResourceNotFound", None, ErrorCode::RequestFailure),
            (
                404,
                "ResourceNotFound",
                Some("2025-01"),
                ErrorCode::RequestFailure,
            ),
            (
                404,
                "Not Found",
                Some(API_VERSION),
                ErrorCode::RequestFailure,
            ),
            (
                403,
                "NotPermitted",
                Some(API_VERSION),
                ErrorCode::InvalidLicense,
            ),
            (
                422,
                "RequestValidationError",
                Some(API_VERSION),
                ErrorCode::RequestFailure,
            ),
            (
                400,
                "BadRequest",
                Some(API_VERSION),
                ErrorCode::RequestFailure,
            ),
        ] {
            let mut reply = response(
                status,
                Some(json!({"error":kind,"detail":"PRIVATE-KEY","input":"PRIVATE-KEY"})),
            );
            reply.version_confirmed = version == Some(API_VERSION);
            let failure = failure(decide(intent(operation), reply));
            assert_eq!(failure.code, expected);
            assert_eq!(failure.status_code, Some(status));
            assert!(
                !serde_json::to_string(&failure)
                    .unwrap()
                    .contains("PRIVATE-KEY")
            );
            if operation != Operation::Validate {
                let expected = if version == Some(API_VERSION) {
                    MutationOutcome::NotApplied
                } else {
                    MutationOutcome::Unknown
                };
                assert_eq!(failure.mutation_outcome, Some(expected));
            }
        }
    }
}
#[test]
fn retries_preserve_rate_limit_advice_and_never_replay_uncertain_mutation() {
    for operation in [
        Operation::Activate,
        Operation::Validate,
        Operation::Deactivate,
    ] {
        let reply = decide(intent(operation), response(503, None));
        assert_eq!(
            matches!(reply, Decision::Retry { .. }),
            operation == Operation::Validate
        );
        if operation != Operation::Validate {
            assert_eq!(
                failure(reply).mutation_outcome,
                Some(MutationOutcome::Unknown)
            );
        }
        let mut limited = response(429, None);
        limited.retry_after = Some("2".parse().unwrap());
        let Decision::Retry { delay, rejection } = decide(intent(operation), limited) else {
            panic!("Expected rate-limit retry");
        };
        assert_eq!(delay, 2.0);
        assert_eq!(rejection.retry_after_seconds, Some(2));
        for after in [
            "9999999999999999999999999999999999999999999999999999999999",
            "Wed, 15 Nov 2023 00:00:00 GMT",
        ] {
            let mut limited = response(429, None);
            limited.retry_after = Some(after.parse().unwrap());
            assert_eq!(
                failure(decide(intent(operation), limited)).code,
                ErrorCode::RateLimited
            );
        }
    }
}
#[test]
fn malformed_json_success_and_redirect_mutations_remain_unknown() {
    for operation in [Operation::Activate, Operation::Deactivate] {
        for (status, body) in [(200, "{"), (302, ""), (204, "not empty")] {
            let mut reply = response(status, None);
            reply.body = body.into();
            assert_eq!(
                failure(decide(intent(operation), reply)).mutation_outcome,
                Some(MutationOutcome::Unknown)
            );
        }
    }
}

#[test]
fn malformed_extensions_and_duplicate_reply_fields_do_not_establish_evidence() {
    let activation = granted_response(Operation::Activate).to_string();
    let body = activation.strip_suffix('}').unwrap();
    for extension in [
        r#""extension":"\uD800""#,
        r#""extension":{"\uD800":null}"#,
        r#""extension":1e999"#,
        &format!(r#""extension":{}0{}"#, "[".repeat(128), "]".repeat(128)),
        &format!(r#""\u0069d":"{INSTANCE}""#),
    ] {
        let mut reply = response(200, None);
        reply.body = format!("{body},{extension}}}");
        let failure = failure(decide(intent(Operation::Activate), reply));
        assert_eq!(failure.code, ErrorCode::UnexpectedProviderResponse);
        assert_eq!(failure.mutation_outcome, Some(MutationOutcome::Unknown));
    }

    for body in [
        r#"["ResourceNotFound"]"#,
        r#"{"error":"ResourceNotFound","detail":"\uD800"}"#,
        r#"{"error":"ResourceNotFound","detail":1e999}"#,
        r#"{"error":"Other","error":"ResourceNotFound"}"#,
    ] {
        let mut reply = response(404, None);
        reply.body = body.into();
        let failure = failure(decide(intent(Operation::Activate), reply));
        assert_eq!(failure.code, ErrorCode::RequestFailure);
        assert_eq!(failure.mutation_outcome, Some(MutationOutcome::NotApplied));
    }
}

#[test]
fn projected_reply_accepts_escaped_fields_and_well_formed_extensions() {
    let activation = granted_response(Operation::Activate)
        .to_string()
        .replace("TEST-KEY", r#"\u0054EST-KEY"#);
    let mut reply = response(200, None);
    let extension = r#"{"flags":[true,null,-3,1.25],"id":"ignored","id":"still ignored"}"#;
    reply.body = activation.replacen('{', &format!(r#"{{"activation":{extension},"#), 1);
    let ProviderReply::Activated { activation } =
        complete(decide(intent(Operation::Activate), reply)).unwrap()
    else {
        panic!("Expected admitted activation evidence");
    };
    assert_eq!(activation.license_key.as_deref(), Some("TEST-KEY"));
}

#[test]
fn untrusted_validation_failures_keep_only_the_saved_grants_bounded_grace() {
    let mut generic_missing = response(404, Some(json!({"detail": "Not Found"})));
    generic_missing.version_confirmed = false;
    let mut other_activation = granted_response(Operation::Validate);
    other_activation["status"] = json!("revoked");
    other_activation["activation"]["id"] = json!(OTHER);
    let rejected = response(404, Some(json!({"error": "ResourceNotFound"})));

    let mut saved = activation();
    saved.expires_at = Some(NOW + 600.0);
    for (response, expected_error, expected_status) in [
        (
            generic_missing,
            ErrorCode::RequestFailure,
            Status::GracePeriod,
        ),
        (
            response(200, Some(other_activation)),
            ErrorCode::UnexpectedProviderResponse,
            Status::GracePeriod,
        ),
        (rejected, ErrorCode::InvalidLicense, Status::Invalid),
    ] {
        let record = Record {
            activation: Some(saved.clone()),
            status: Status::Active,
            last_validated_at: Some(CREATED),
            ..Record::default()
        };
        let (mut session, _) = restore_session(Some(serde_json::to_value(record).unwrap()), NOW);
        let start = session
            .dispatch(Command::Refresh {
                only_if_due: false,
                now: NOW,
            })
            .unwrap();
        let reply = complete_provider_effect(
            &mut session,
            start,
            Operation::Validate,
            Some(&saved),
            response,
        );
        let (id, record) = pending_save(reply);
        assert_eq!(record.activation.as_ref(), Some(&saved));
        assert_eq!(record.last_validated_at, Some(CREATED));
        assert_eq!(
            record.last_refresh_failure.as_ref().unwrap().code,
            expected_error
        );
        let grace_expiry = if expected_status == Status::GracePeriod {
            saved.expires_at
        } else {
            None
        };
        assert_eq!(record.grace_period_expires_at, grace_expiry);
        let state = acknowledge_save(&mut session, id, NOW).state;
        assert!(state.has_activation);
        assert_eq!(state.status, expected_status);
        assert_eq!(state.plan.expires_at, grace_expiry);
    }
}

#[test]
fn failed_deactivation_keeps_saved_instance_and_pending_release_after_restart() {
    for version_confirmed in [false, true] {
        let a = activation();
        let record = Record {
            activation: Some(a.clone()),
            status: Status::Active,
            last_validated_at: Some(CREATED),
            ..Record::default()
        };
        let (mut session, _) = restore_session(Some(serde_json::to_value(record).unwrap()), NOW);
        let (id, _) = pending_save(session.dispatch(Command::Deactivate { now: NOW }).unwrap());
        let start = acknowledge_save(&mut session, id, NOW);
        let mut reply = response(404, Some(json!({"error":"ResourceNotFound"})));
        reply.version_confirmed = version_confirmed;
        let reply =
            complete_provider_effect(&mut session, start, Operation::Deactivate, Some(&a), reply);
        let (id, record) = pending_save(reply);
        assert!(record.pending_deactivation);
        assert_eq!(record.activation.as_ref(), Some(&a));
        let saved = serde_json::to_value(record).unwrap();
        let reply = acknowledge_save(&mut session, id, NOW);
        assert!(reply.state.has_pending_deactivation);
        assert!(!reply.state.plan.is_licensed);
        let (_, reply) = restore_session(Some(saved), NOW);
        assert!(reply.state.has_pending_deactivation);
        assert!(reply.state.has_activation);
    }
}
