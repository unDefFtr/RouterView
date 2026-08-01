use std::io;
use std::path::Path;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

/// Replaces `destination` after its contents have been synced by the caller.
/// Both paths must be on the same filesystem for the operation to stay atomic.
pub(crate) fn atomic_replace(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::rename(source, destination)
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        if !destination.exists() {
            return std::fs::rename(source, destination);
        }

        let source = wide_path(source);
        let destination = wide_path(destination);
        let result = unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}
