use core_foundation::{
    base::{CFType, OSStatus, TCFType},
    boolean::CFBoolean,
    data::CFData,
    dictionary::CFDictionary,
    string::{CFString, CFStringRef},
};
use security_framework_sys::{
    base::{
        errSecDuplicateItem as DUPLICATE_ITEM, errSecItemNotFound as ITEM_NOT_FOUND,
        errSecSuccess as SUCCESS,
    },
    item::{
        kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecMatchLimit,
        kSecReturnData, kSecValueData,
    },
    keychain_item::{SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate},
};

use super::{Failure, MAX_BYTES, Zeroizing, storage_failure};

// These Security framework constants are declared in the macOS SDK's SecItem.h.
unsafe extern "C" {
    static kSecMatchLimitOne: CFStringRef;
    static kSecAttrAccessible: CFStringRef;
    static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;
}

type ItemQuery = CFDictionary<CFString, CFType>;

fn item_identity(service: &str, account: &str) -> [(CFString, CFType); 3] {
    // Security exports valid, process-lifetime CFString references for these symbols.
    unsafe {
        [
            (
                CFString::wrap_under_get_rule(kSecClass),
                CFString::wrap_under_get_rule(kSecClassGenericPassword).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrService),
                CFString::new(service).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrAccount),
                CFString::new(account).into_CFType(),
            ),
        ]
    }
}

pub(super) fn load(service: &str, account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
    load_item(service, account, |query| {
        let mut item = std::ptr::null();
        // The query lives through the synchronous call. A non-null result is owned by the caller.
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut item) };
        let item = (!item.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(item) });
        (status, item)
    })
}

fn load_item(
    service: &str,
    account: &str,
    copy: impl FnOnce(&ItemQuery) -> (OSStatus, Option<CFType>),
) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
    let [class, service, account] = item_identity(service, account);
    let query = unsafe {
        ItemQuery::from_CFType_pairs(&[
            class,
            service,
            account,
            (
                CFString::wrap_under_get_rule(kSecReturnData),
                CFBoolean::true_value().into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecMatchLimit),
                CFString::wrap_under_get_rule(kSecMatchLimitOne).into_CFType(),
            ),
        ])
    };
    let (status, item) = copy(&query);
    if status == ITEM_NOT_FOUND {
        return Ok(None);
    }
    if status != SUCCESS {
        return Err(storage_failure());
    }
    let data = item
        .and_then(CFType::downcast_into::<CFData>)
        .ok_or_else(storage_failure)?;
    if data.len() as usize > MAX_BYTES {
        return Err(storage_failure());
    }
    Ok(Some(Zeroizing::new(data.bytes().to_vec())))
}

pub(super) fn save(service: &str, account: &str, record: &[u8]) -> Result<(), Failure> {
    save_item(
        service,
        account,
        record,
        // The dictionaries remain live through each synchronous call.
        |insert| unsafe { SecItemAdd(insert.as_concrete_TypeRef(), std::ptr::null_mut()) },
        |query, values| unsafe {
            SecItemUpdate(query.as_concrete_TypeRef(), values.as_concrete_TypeRef())
        },
    )
}

fn save_item(
    service: &str,
    account: &str,
    record: &[u8],
    add: impl FnOnce(&ItemQuery) -> OSStatus,
    update: impl FnOnce(&ItemQuery, &ItemQuery) -> OSStatus,
) -> Result<(), Failure> {
    let identity = item_identity(service, account);
    let values = unsafe {
        [
            (
                CFString::wrap_under_get_rule(kSecValueData),
                CFData::from_buffer(record).into_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrAccessible),
                CFString::wrap_under_get_rule(kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly)
                    .into_CFType(),
            ),
        ]
    };
    let [class, service, account] = identity.clone();
    let [data, protection] = values.clone();
    let insert = ItemQuery::from_CFType_pairs(&[class, service, account, data, protection]);
    let status = match add(&insert) {
        DUPLICATE_ITEM => update(
            &ItemQuery::from_CFType_pairs(&identity),
            &ItemQuery::from_CFType_pairs(&values),
        ),
        status => status,
    };
    if status != SUCCESS {
        return Err(storage_failure());
    }
    Ok(())
}

pub(super) fn delete(service: &str, account: &str) -> Result<(), Failure> {
    // The dictionary remains live through the synchronous call.
    delete_item(service, account, |query| unsafe {
        SecItemDelete(query.as_concrete_TypeRef())
    })
}

fn delete_item(
    service: &str,
    account: &str,
    delete: impl FnOnce(&ItemQuery) -> OSStatus,
) -> Result<(), Failure> {
    let query = ItemQuery::from_CFType_pairs(&item_identity(service, account));
    match delete(&query) {
        SUCCESS | ITEM_NOT_FOUND => Ok(()),
        _ => Err(storage_failure()),
    }
}

#[cfg(test)]
mod tests;
