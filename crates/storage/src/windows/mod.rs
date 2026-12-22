//! User-scoped Windows secure storage adapter.
use software_licensing::{ErrorCode, Failure, MAX_BYTES, identifier};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// One host-owned directory and namespace. DPAPI binds data to the current user;
/// the namespace is additional entropy, not a secret or machine fingerprint.
pub struct WindowsLicenseStorage {
    directory: PathBuf,
    namespace: String,
}
impl WindowsLicenseStorage {
    pub fn new(directory: impl Into<PathBuf>, namespace: &str) -> Result<Self, Failure> {
        let directory = directory.into();
        if !directory.is_absolute() {
            return Err(Failure::new(ErrorCode::InvalidData));
        }
        Ok(Self {
            directory,
            namespace: identifier(namespace)?,
        })
    }
    /// Returns the original bytes. Only a missing file returns `None`.
    pub fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
        native::load(&self.directory, &self.namespace)
    }
    pub fn save(&self, bytes: &[u8]) -> Result<(), Failure> {
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(Failure::new(ErrorCode::InvalidData));
        }
        native::save(&self.directory, &self.namespace, bytes)
    }
    pub fn delete(&self) -> Result<(), Failure> {
        native::delete(&self.directory)
    }
}
#[cfg(any(windows, test))]
mod temporary {
    use std::{fs::File, io, path::Path};

    pub(super) fn with_file(
        directory: &Path,
        operation: impl FnOnce(File, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        // MoveFileExW retains attributes, so create a regular file before replacement.
        let temporary = tempfile::Builder::new()
            .prefix("license-")
            .suffix(".tmp")
            .make_in(directory, |path| {
                File::options().write(true).create_new(true).open(path)
            })?;
        let (file, mut path) = temporary.into_parts();
        operation(file, &path)?;
        // The operation moved the file. Another writer can now reuse the path.
        path.disable_cleanup(true);
        Ok(())
    }
}
#[cfg(not(windows))]
mod native {
    use super::*;
    pub fn load(_: &Path, _: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
        Err(Failure::new(ErrorCode::UnsupportedPlatform))
    }
    pub fn save(_: &Path, _: &str, _: &[u8]) -> Result<(), Failure> {
        Err(Failure::new(ErrorCode::UnsupportedPlatform))
    }
    pub fn delete(_: &Path) -> Result<(), Failure> {
        Err(Failure::new(ErrorCode::UnsupportedPlatform))
    }
}
#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        os::windows::{ffi::OsStrExt, fs::MetadataExt},
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
        Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            MoveFileExW,
        },
    };
    const NAME: &str = "license.dpapi";
    fn failure() -> Failure {
        Failure::new(ErrorCode::StorageFailure)
    }
    fn check_directory(path: &Path) -> Result<(), Failure> {
        for parent in path.ancestors() {
            match fs::symlink_metadata(parent) {
                Ok(m) if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                    return Err(failure());
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(failure()),
            }
        }
        Ok(())
    }
    fn check_file(path: &Path) -> Result<(), Failure> {
        match fs::symlink_metadata(path) {
            Ok(m) if !m.is_file() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                Err(failure())
            }
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(failure()),
        }
    }
    struct DpapiBlob(CRYPT_INTEGER_BLOB);
    impl DpapiBlob {
        fn bytes(&self) -> &[u8] {
            // crypt admits only a non-null allocation owned by this guard.
            unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
        }
    }
    impl Drop for DpapiBlob {
        fn drop(&mut self) {
            if !self.0.pbData.is_null() {
                // Both DPAPI operations return buffers to free with LocalFree.
                unsafe {
                    zeroize::Zeroize::zeroize(std::slice::from_raw_parts_mut(
                        self.0.pbData,
                        self.0.cbData as usize,
                    ));
                    LocalFree(self.0.pbData.cast());
                }
            }
        }
    }
    fn crypt(bytes: &[u8], namespace: &str, encrypt: bool) -> Result<DpapiBlob, Failure> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: bytes.len().try_into().map_err(|_| failure())?,
            pbData: bytes.as_ptr().cast_mut(),
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: namespace.len().try_into().map_err(|_| failure())?,
            pbData: namespace.as_ptr().cast_mut(),
        };
        let mut output = DpapiBlob(CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        });
        let ok = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output.0,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output.0,
                )
            }
        };
        if ok == 0 || output.0.pbData.is_null() {
            return Err(failure());
        }
        Ok(output)
    }
    pub fn load(directory: &Path, namespace: &str) -> Result<Option<Zeroizing<Vec<u8>>>, Failure> {
        check_directory(directory)?;
        let path = directory.join(NAME);
        check_file(&path)?;
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(failure()),
        };
        let mut encrypted = Vec::new();
        file.take((MAX_BYTES * 2 + 1) as u64)
            .read_to_end(&mut encrypted)
            .map_err(|_| failure())?;
        if encrypted.is_empty() || encrypted.len() > MAX_BYTES * 2 {
            return Err(failure());
        }
        let plaintext = crypt(&encrypted, namespace, false)?;
        let bytes = plaintext.bytes();
        if bytes.len() > MAX_BYTES {
            return Err(failure());
        }
        Ok(Some(Zeroizing::new(bytes.to_vec())))
    }
    pub fn save(directory: &Path, namespace: &str, bytes: &[u8]) -> Result<(), Failure> {
        check_directory(directory)?;
        fs::create_dir_all(directory).map_err(|_| failure())?;
        let target = directory.join(NAME);
        check_file(&target)?;
        let encrypted = crypt(bytes, namespace, true)?;
        temporary::with_file(directory, |mut file, temporary| {
            file.write_all(encrypted.bytes())?;
            file.sync_all()?;
            drop(file);
            let from: Vec<u16> = temporary.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
            if unsafe {
                MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
        .map_err(|_| failure())
    }
    pub fn delete(directory: &Path) -> Result<(), Failure> {
        check_directory(directory)?;
        let path = directory.join(NAME);
        check_file(&path)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(failure()),
        }
    }
}

#[cfg(test)]
mod tests;
