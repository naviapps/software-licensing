//! macOS secure storage for one host-selected license record.

use software_licensing::{ErrorCode, Failure, MAX_BYTES, identifier};
use zeroize::Zeroizing;

/// Stores opaque bytes in the default Keychain under one service and account.
///
/// Select a stable pair unique to the application and environment.
pub struct KeychainLicenseStorage {
    service: String,
    account: String,
}

impl KeychainLicenseStorage {
    /// Validates the item identifiers without opening the Keychain.
    pub fn new(service: &str, account: &str) -> Result<Self, Failure> {
        Ok(Self {
            service: identifier(service)?,
            account: identifier(account)?,
        })
    }

    /// Returns the original bytes. Only a missing item returns `None`.
    pub fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
        native::load(&self.service, &self.account)
    }

    /// Inserts a new item or atomically updates the existing item.
    pub fn save(&self, bytes: &[u8]) -> Result<(), Failure> {
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(storage_failure());
        }
        native::save(&self.service, &self.account, bytes)
    }

    /// Removes only the local item. An already absent item is allowed.
    pub fn delete(&self) -> Result<(), Failure> {
        native::delete(&self.service, &self.account)
    }
}

fn storage_failure() -> Failure {
    Failure::new(ErrorCode::StorageFailure)
}

#[cfg(target_os = "macos")]
mod native;

#[cfg(not(target_os = "macos"))]
mod native {
    use super::*;

    pub(super) fn load(_: &str, _: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
        Err(Failure::new(ErrorCode::UnsupportedPlatform))
    }

    pub(super) fn save(_: &str, _: &str, _: &[u8]) -> Result<(), Failure> {
        Err(Failure::new(ErrorCode::UnsupportedPlatform))
    }

    pub(super) fn delete(_: &str, _: &str) -> Result<(), Failure> {
        Err(Failure::new(ErrorCode::UnsupportedPlatform))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_identifiers_without_keychain_access() {
        let storage = KeychainLicenseStorage::new(" com.example.fixture ", " license-record ")
            .expect("valid identifiers");
        assert_eq!(storage.service, "com.example.fixture");
        assert_eq!(storage.account, "license-record");
        for value in ["", " ", "with\0control", &"a".repeat(4097)] {
            assert_eq!(
                KeychainLicenseStorage::new(value, "fixture").err(),
                Some(Failure::new(ErrorCode::InvalidData))
            );
            assert_eq!(
                KeychainLicenseStorage::new("fixture", value).err(),
                Some(Failure::new(ErrorCode::InvalidData))
            );
        }
    }

    #[test]
    fn rejects_empty_and_oversized_writes_before_keychain_access() {
        let storage = KeychainLicenseStorage::new("com.example.fixture", "license-record").unwrap();
        assert_eq!(storage.save(&[]), Err(storage_failure()));
        assert_eq!(
            storage.save(&vec![0; MAX_BYTES + 1]),
            Err(storage_failure())
        );
    }
}
