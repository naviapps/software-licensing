use software_licensing::{
    AccessInput, Command, Effect, EffectCompletion, Failure, Policy, Session, access_reply,
};

pub(crate) fn main() -> Result<(), Failure> {
    let now = 1_000.0;
    let mut session = Session::default();
    session.dispatch(Command::Restore {
        policy: Policy::default(),
        record: None,
        now,
    })?;

    let mut saved = None;
    let mut reply = session.dispatch(Command::Activate {
        license_key: None,
        now,
    })?;
    loop {
        if let Some(error) = reply.error {
            return Err(error);
        }
        let Some(effect) = reply.effect else {
            break;
        };
        let (id, completion) = match effect {
            Effect::Provider { id, intent } => {
                let result = access_reply(AccessInput {
                    source: "local-access".into(),
                    plan_identifier: "paid".into(),
                    operation: intent.operation(),
                    activation: intent.activation().cloned(),
                    license_key: None,
                    has_access: Some(true),
                    now,
                })?
                .expect("the fixture supplies its access decision");
                (id, EffectCompletion::Provider(result))
            }
            Effect::Persist { id, record } => {
                let success = record.encode().map(|bytes| saved = Some(bytes)).is_ok();
                (id, EffectCompletion::Persisted(success))
            }
        };
        reply = session.complete_effect(id, completion, Some(now))?;
    }
    assert!(reply.state.plan.is_licensed);

    let mut reopened = Session::default();
    reopened.stage_stored_record(&saved.expect("the fixture saved a record"))?;
    reopened.dispatch(Command::Restore {
        policy: Policy::default(),
        record: None,
        now,
    })?;
    assert!(reopened.snapshot(now).plan.is_licensed);
    Ok(())
}
