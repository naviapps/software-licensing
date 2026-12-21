use super::*;
use security_framework_sys::base::errSecAuthFailed as AUTH_FAILED;

const SERVICE: &str = "com.example.license.fixture";
const ACCOUNT: &str = "license-record";
const BYTES: &[u8] = b"\0fixture\xff";

fn attribute(query: &ItemQuery, key: CFStringRef) -> CFType {
    let query = query.to_untyped();
    // The test dictionary retains the value returned by this lookup.
    unsafe { CFType::wrap_under_get_rule(*query.get(key.cast())) }
}

fn assert_identity(query: &ItemQuery) {
    unsafe {
        assert_eq!(
            attribute(query, kSecClass).downcast_into::<CFString>(),
            Some(CFString::wrap_under_get_rule(kSecClassGenericPassword))
        );
        assert_eq!(
            attribute(query, kSecAttrService).downcast_into::<CFString>(),
            Some(CFString::new(SERVICE))
        );
        assert_eq!(
            attribute(query, kSecAttrAccount).downcast_into::<CFString>(),
            Some(CFString::new(ACCOUNT))
        );
    }
}

fn assert_values(query: &ItemQuery) {
    unsafe {
        let data = attribute(query, kSecValueData)
            .downcast_into::<CFData>()
            .unwrap();
        assert_eq!(data.bytes(), BYTES);
        assert_eq!(
            attribute(query, kSecAttrAccessible).downcast_into::<CFString>(),
            Some(CFString::wrap_under_get_rule(
                kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            ))
        );
    }
}

#[test]
fn load_uses_one_matching_generic_password_and_preserves_opaque_bytes() {
    let bytes = load_item(SERVICE, ACCOUNT, |query| {
        assert_eq!(query.len(), 5);
        assert_identity(query);
        unsafe {
            let data = attribute(query, kSecReturnData).downcast_into::<CFBoolean>();
            assert!(data.is_some_and(bool::from));
            assert_eq!(
                attribute(query, kSecMatchLimit).downcast_into::<CFString>(),
                Some(CFString::wrap_under_get_rule(kSecMatchLimitOne))
            );
        }
        (SUCCESS, Some(CFData::from_buffer(BYTES).into_CFType()))
    })
    .unwrap()
    .unwrap();
    assert_eq!(bytes.as_slice(), BYTES);
}

#[test]
fn load_distinguishes_missing_empty_and_unreadable_records() {
    let missing = load_item(SERVICE, ACCOUNT, |_| (ITEM_NOT_FOUND, None)).unwrap();
    assert!(missing.is_none());

    for length in [0, MAX_BYTES] {
        let result = load_item(SERVICE, ACCOUNT, |_| {
            (
                SUCCESS,
                Some(CFData::from_buffer(&vec![7; length]).into_CFType()),
            )
        })
        .unwrap()
        .unwrap();
        assert_eq!(result.len(), length);
    }

    for result in [
        (AUTH_FAILED, None),
        (SUCCESS, None),
        (
            SUCCESS,
            Some(CFString::new("unexpected type").into_CFType()),
        ),
        (
            SUCCESS,
            Some(CFData::from_buffer(&vec![7; MAX_BYTES + 1]).into_CFType()),
        ),
    ] {
        assert_eq!(
            load_item(SERVICE, ACCOUNT, |_| result).err(),
            Some(storage_failure())
        );
    }
}

#[test]
fn save_updates_the_same_item_only_if_the_insert_reports_a_duplicate() {
    let insert = |query: &ItemQuery| {
        assert_eq!(query.len(), 5);
        assert_identity(query);
        assert_values(query);
        SUCCESS
    };
    assert!(save_item(SERVICE, ACCOUNT, BYTES, insert, |_, _| unreachable!()).is_ok());
    assert_eq!(
        save_item(
            SERVICE,
            ACCOUNT,
            BYTES,
            |_| AUTH_FAILED,
            |_, _| unreachable!()
        ),
        Err(storage_failure())
    );

    for status in [SUCCESS, AUTH_FAILED, ITEM_NOT_FOUND] {
        let result = save_item(
            SERVICE,
            ACCOUNT,
            BYTES,
            |_| DUPLICATE_ITEM,
            |query, values| {
                assert_eq!(query.len(), 3);
                assert_identity(query);
                assert_eq!(values.len(), 2);
                assert_values(values);
                status
            },
        );
        assert_eq!(
            result,
            if status == SUCCESS {
                Ok(())
            } else {
                Err(storage_failure())
            }
        );
    }
}

#[test]
fn delete_uses_the_exact_item_identity_and_is_idempotent() {
    for status in [SUCCESS, ITEM_NOT_FOUND, AUTH_FAILED] {
        let result = delete_item(SERVICE, ACCOUNT, |query| {
            assert_eq!(query.len(), 3);
            assert_identity(query);
            status
        });
        assert_eq!(
            result,
            if status == AUTH_FAILED {
                Err(storage_failure())
            } else {
                Ok(())
            }
        );
    }
}
