use super::*;
use serde_json::{Value, json};
#[cfg(windows)]
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn stored_record_decoding_reserves_json_null_for_absence() {
    assert_eq!(decode_stored_record(None).unwrap(), Value::Null);
    for valid in [
        json!({"version": 2}),
        json!([]),
        json!(true),
        json!("value"),
    ] {
        let bytes = serde_json::to_vec(&valid).unwrap();
        assert_eq!(decode_stored_record(Some(bytes)).unwrap(), valid);
    }
    for invalid in [b"null".as_slice(), b" \r\nnull\t", b"{", b""] {
        assert_eq!(
            decode_stored_record(Some(invalid.to_vec()))
                .unwrap_err()
                .code,
            ErrorCode::InvalidData
        );
    }
}

#[cfg(windows)]
const NAMESPACE: &str = "com.example.software-licensing.ffi-fixture";

#[cfg(windows)]
struct OwnedDirectory(PathBuf);

#[cfg(windows)]
impl OwnedDirectory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "software-licensing-ffi-test-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&temp).unwrap();
        Self(temp)
    }

    fn dispatch(&self, namespace: &str, operation: &str, record: Option<&[u8]>) -> (u32, Value) {
        let input = serde_json::to_vec(&json!({
            "directory": self.0.to_str().unwrap(),
            "namespace": namespace,
            "operation": operation,
        }))
        .unwrap();
        let (data, length) =
            record.map_or((std::ptr::null(), 0), |bytes| (bytes.as_ptr(), bytes.len()));
        let owner = unsafe {
            software_licensing_windows_storage(input.as_ptr(), input.len(), data, length)
        };
        let view = unsafe { software_licensing_json_view(owner) };
        let json = serde_json::from_slice::<Value>(unsafe {
            std::slice::from_raw_parts(view.data, view.length)
        });
        unsafe { software_licensing_json_destroy(owner) };
        (view.code, json.unwrap())
    }
}

#[cfg(windows)]
impl Drop for OwnedDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
#[test]
fn windows_ffi_storage_preserves_original_record_bytes_and_rejects_null() {
    use software_licensing_windows::WindowsLicenseStorage;

    let directory = OwnedDirectory::new();
    let storage = WindowsLicenseStorage::new(&directory.0, NAMESPACE).unwrap();
    let dispatch = |operation, record| directory.dispatch(NAMESPACE, operation, record);
    let load = || dispatch("load", None);

    assert_eq!(load(), (0, Value::Null));
    let raw = b" \nnull\t";
    storage.save(raw).unwrap();
    let target = directory.0.join("license.dpapi");
    let encrypted = fs::read(&target).unwrap();
    assert_eq!(load(), (1, json!({"code": "invalidData"})));
    assert_eq!(fs::read(&target).unwrap(), encrypted);
    assert_eq!(storage.load().unwrap().as_deref(), Some(raw.as_slice()));

    let supplied = b"{ \"version\": 2, \"secret\": \"FIXTURE-KEY\" }\r\n";
    assert_eq!(dispatch("save", Some(supplied)), (0, Value::Null));
    assert_eq!(
        storage.load().unwrap().as_deref(),
        Some(supplied.as_slice())
    );
    let marker = b"FIXTURE-KEY";
    let ciphertext = fs::read(&target).unwrap();
    assert!(!ciphertext.windows(marker.len()).any(|part| part == marker));
    assert_eq!(
        directory.dispatch("com.example.software-licensing.other", "load", None),
        (1, json!({"code": "storageFailure"}))
    );
    assert_eq!(fs::read(&target).unwrap(), ciphertext);
    for invalid in [b"null".as_slice(), b"", b"{"] {
        assert_eq!(
            dispatch("save", Some(invalid)),
            (1, json!({"code": "invalidData"}))
        );
    }
    assert_eq!(
        dispatch("delete", Some(supplied)),
        (1, json!({"code": "invalidData"}))
    );
    assert_eq!(
        storage.load().unwrap().as_deref(),
        Some(supplied.as_slice())
    );
    assert_eq!(load(), (0, json!({"version": 2, "secret": "FIXTURE-KEY"})));
    assert_eq!(dispatch("delete", None), (0, Value::Null));
    assert_eq!(load(), (0, Value::Null));
}

#[cfg(windows)]
#[test]
fn windows_ffi_storage_persists_session_lifecycle() {
    use software_licensing::{Effect, LicenseRefreshOutcome, Operation, ProviderReply};

    let directory = OwnedDirectory::new();
    let reopen = |now| {
        let (code, record) = directory.dispatch(NAMESPACE, "load", None);
        assert_eq!(code, 0);
        let mut session = Session::default();
        let restored = session
            .dispatch(Command::Restore {
                policy: Policy::default(),
                record: (!record.is_null()).then_some(record),
                now,
            })
            .unwrap();
        (session, restored.state)
    };
    let persist = |session: &mut Session, reply: Reply, now| {
        let Some(Effect::Persist { id, .. }) = reply.effect.as_ref() else {
            panic!("expected persistence before acknowledging the session");
        };
        let id = *id;
        let (_, record) = reply.into_wire_parts();
        assert_eq!(
            directory.dispatch(NAMESPACE, "save", Some(record.unwrap().as_slice())),
            (0, Value::Null)
        );
        session
            .dispatch(Command::Persisted {
                id,
                success: true,
                now,
            })
            .unwrap()
    };
    let provide = |session: &mut Session, reply: Reply, expected, result, now| {
        let Some(Effect::Provider { id, operation, .. }) = reply.effect else {
            panic!("expected a provider operation for the synthetic reply");
        };
        assert_eq!(operation, expected);
        session
            .dispatch(Command::Provider { id, result, now })
            .unwrap()
    };

    let now = 1000.0;
    let (mut session, state) = reopen(now);
    assert!(!state.plan.is_licensed && !state.has_activation);
    let pending = session
        .dispatch(Command::Activate {
            license_key: Some("FIXTURE-KEY".into()),
            now,
        })
        .unwrap();
    let request = persist(&mut session, pending, now);
    let activation = Activation {
        source: "com.example.software-licensing.fixture".into(),
        plan_identifier: "paid".into(),
        activated_at: now,
        license_key: Some("FIXTURE-KEY".into()),
        activation_identifier: Some("fixture-instance".into()),
        expires_at: None,
    };
    let pending = provide(
        &mut session,
        request,
        Operation::Activate,
        ProviderReply::Activated { activation },
        now,
    );
    assert!(!pending.state.plan.is_licensed);
    assert!(persist(&mut session, pending, now).state.plan.is_licensed);
    drop(session);

    let now = now + 1.0;
    let (mut session, state) = reopen(now);
    assert!(state.plan.is_licensed && state.plan.identifier == "paid");
    let request = session
        .dispatch(Command::Refresh {
            only_if_due: false,
            now,
        })
        .unwrap();
    let validation = Validation {
        is_valid: true,
        plan_identifier: None,
        expires_at: None,
    };
    let pending = provide(
        &mut session,
        request,
        Operation::Validate,
        ProviderReply::Validated { validation },
        now,
    );
    let refreshed = persist(&mut session, pending, now);
    assert_eq!(refreshed.outcome, Some(LicenseRefreshOutcome::Validated));
    assert!(refreshed.state.plan.is_licensed);
    assert_eq!(refreshed.state.last_validated_at, Some(now));

    let now = now + 1.0;
    let pending = session.dispatch(Command::Deactivate { now }).unwrap();
    let request = persist(&mut session, pending, now);
    let pending = provide(
        &mut session,
        request,
        Operation::Deactivate,
        ProviderReply::Deactivated,
        now,
    );
    let released = persist(&mut session, pending, now);
    assert!(!released.state.plan.is_licensed && !released.state.has_activation);
    let (_, restored) = reopen(now + 1.0);
    assert!(!restored.plan.is_licensed && !restored.has_activation);
}
