use super::*;
use std::{
    fs::{self, File},
    io::{self, Write},
};

#[test]
fn successful_replacement_preserves_reused_temporary_path() {
    let directory = tempfile::tempdir().unwrap();
    let completed = directory.path().join("completed");
    let mut reused = PathBuf::new();

    temporary::with_file(directory.path(), |mut file, path| {
        file.write_all(b"replacement")?;
        file.sync_all()?;
        drop(file);
        fs::rename(path, &completed)?;
        reused = path.to_owned();
        fs::write(path, b"other writer")
    })
    .unwrap();

    assert_eq!(fs::read(completed).unwrap(), b"replacement");
    assert_eq!(fs::read(reused).unwrap(), b"other writer");
}

#[test]
fn failed_write_cleans_owned_file_and_preserves_foreign_file_and_target() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("license.dpapi");
    let foreign = directory.path().join("license-other.tmp");
    fs::write(&target, b"original target").unwrap();
    fs::write(&foreign, b"foreign recovery bytes").unwrap();

    let result = temporary::with_file(directory.path(), |mut file, path| {
        file.write_all(b"partial write")?;
        drop(file);
        // Deterministically fail a write after bytes reached the owned file.
        File::open(path)?.write_all(b"remaining bytes")
    });

    assert!(result.is_err());
    assert_eq!(directory.path().read_dir().unwrap().count(), 2);
    assert_eq!(fs::read(foreign).unwrap(), b"foreign recovery bytes");
    assert_eq!(fs::read(target).unwrap(), b"original target");
}

#[test]
fn failed_replacement_cleans_owned_file_and_preserves_original_target() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("license.dpapi");
    fs::write(&target, b"original target").unwrap();

    let result = temporary::with_file(directory.path(), |mut file, _| {
        file.write_all(b"replacement")?;
        file.sync_all()?;
        drop(file);
        Err(io::Error::other("injected replacement failure"))
    });

    assert!(result.is_err());
    assert_eq!(directory.path().read_dir().unwrap().count(), 1);
    assert_eq!(fs::read(target).unwrap(), b"original target");
}

#[cfg(windows)]
#[test]
fn native_save_replaces_target_and_round_trips_dpapi() {
    let directory = tempfile::tempdir().unwrap();
    let storage =
        WindowsLicenseStorage::new(directory.path().canonicalize().unwrap(), "temporary-tests")
            .unwrap();

    storage.save(b"original").unwrap();
    let original: Zeroizing<Vec<u8>> = storage.load().unwrap().unwrap();
    assert_eq!(original.as_slice(), b"original");
    storage.save(b"replacement").unwrap();
    assert_eq!(storage.load().unwrap().unwrap().as_slice(), b"replacement");
    assert_eq!(directory.path().read_dir().unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn native_storage_preserves_opaque_bytes_and_rejects_the_wrong_namespace() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap();
    let storage = WindowsLicenseStorage::new(&path, "storage-fixture").unwrap();
    let wrong_namespace = WindowsLicenseStorage::new(path, "other-fixture").unwrap();
    let record = b"\x00\xffsynthetic-storage-payload\r\n";
    let marker = b"synthetic-storage-payload";
    let target = directory.path().join("license.dpapi");

    assert!(storage.load().unwrap().is_none());
    storage.save(record).unwrap();
    let ciphertext = fs::read(&target).unwrap();
    assert!(
        !ciphertext
            .windows(marker.len())
            .any(|bytes| bytes == marker)
    );

    assert_eq!(
        wrong_namespace.load().unwrap_err().code,
        ErrorCode::StorageFailure
    );
    assert_eq!(fs::read(&target).unwrap(), ciphertext);
    assert_eq!(storage.load().unwrap().unwrap().as_slice(), record);

    storage.delete().unwrap();
    storage.delete().unwrap();
    assert!(storage.load().unwrap().is_none());
}

#[cfg(windows)]
#[test]
fn native_replacement_failure_preserves_ciphertext_and_cleans_owned_file() {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let directory = tempfile::tempdir().unwrap();
    let storage =
        WindowsLicenseStorage::new(directory.path().canonicalize().unwrap(), "temporary-tests")
            .unwrap();
    storage.save(b"original").unwrap();
    let target = directory.path().join("license.dpapi");
    let original = fs::read(&target).unwrap();
    // Deny delete sharing so MoveFileExW cannot replace the existing target.
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&target)
        .unwrap();

    assert_eq!(
        storage.save(b"replacement").unwrap_err().code,
        ErrorCode::StorageFailure
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    assert_eq!(storage.load().unwrap().unwrap().as_slice(), b"original");
    assert_eq!(directory.path().read_dir().unwrap().count(), 1);
    drop(lock);
}
