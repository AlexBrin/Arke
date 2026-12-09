//! A named mutex serializes writers across Arke processes and is released on a crash

#[cfg(windows)]
mod platform {
    use sha2::{Digest, Sha256};
    use std::io;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    use windows::core::PCWSTR;

    pub(in crate::archive::edit) struct Writer {
        handle: HANDLE,
        locked: bool,
    }

    pub(in crate::archive::edit) fn acquire(
        archive: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<Writer> {
        let key = std::fs::canonicalize(archive)?
            .to_string_lossy()
            .to_lowercase();
        let hash = Sha256::digest(key.as_bytes());
        let suffix = crate::format::hex(&hash);
        let name = crate::wide(format!("Local\\ArkeArchiveWrite_{suffix}"));
        // SAFETY: The name is NUL-terminated, with default security and no initial ownership
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }
            .map_err(io::Error::other)?;
        let mut writer = Writer {
            handle,
            locked: false,
        };
        loop {
            super::super::cancelled(cancel)?;
            // SAFETY: The mutex handle lives through the wait and is closed in Drop
            match unsafe { WaitForSingleObject(handle, 100) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => {
                    writer.locked = true;
                    return Ok(writer);
                }
                WAIT_TIMEOUT => {}
                _ => return Err(io::Error::last_os_error()),
            }
        }
    }

    impl Drop for Writer {
        fn drop(&mut self) {
            if self.locked {
                // SAFETY: The current thread owns this mutex
                let _ = unsafe { ReleaseMutex(self.handle) };
            }
            // SAFETY: The handle was obtained from CreateMutexW and is closed exactly once
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

#[cfg(windows)]
pub(super) use platform::acquire;

#[cfg(not(windows))]
pub(super) struct Writer;

#[cfg(not(windows))]
pub(super) fn acquire(
    _: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Writer> {
    super::cancelled(cancel)?;
    Ok(Writer)
}
