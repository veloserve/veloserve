//! The PID file that `veloserve stop`, `status` and `config reload` use to find
//! the running server.

#[cfg(unix)]
use std::fs::TryLockError;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

/// Where the server writes its PID unless `--pid-file` says otherwise.
pub const DEFAULT_PATH: &str = if cfg!(windows) {
    "veloserve.pid"
} else {
    "/var/run/veloserve.pid"
};

/// A PID file owned by this process.
///
/// The file stays locked for as long as the process runs. The lock, not the
/// file, says whether the server is alive: after a crash the file still names a
/// PID, which may belong to an unrelated process by then.
///
/// Windows locks also block reading, so there the file is written without one.
pub struct PidFile(#[cfg_attr(windows, allow(dead_code))] File);

impl PidFile {
    /// Write this process's PID. Fails if another running server owns the file.
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        #[cfg(unix)]
        file.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::AddrInUse,
                "another running server is using this PID file",
            ),
            TryLockError::Error(e) => e,
        })?;
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;
        Ok(Self(file))
    }
}

/// Closing the file is not enough to release the lock: a child process that is just being started
/// holds a copy of the file until it runs its own program. Unlocking releases it for both.
#[cfg(unix)]
impl Drop for PidFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// PID of the server that owns the file, or `None` if it is not running.
///
/// On Windows the PID may be left over from a server that has ended.
pub fn running_pid(path: &Path) -> io::Result<Option<i32>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    match file.try_lock_shared() {
        Ok(()) => {
            file.unlock()?;
            return Ok(None);
        }
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(e)) => return Err(e),
    }
    let mut pid = String::new();
    file.read_to_string(&mut pid)?;
    // Zero and negative numbers would address whole groups of processes.
    match pid.trim().parse() {
        Ok(pid) if pid > 0 => Ok(Some(pid)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the PID file does not contain a PID",
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn names_the_owner_only_while_it_is_alive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("veloserve.pid");
        assert_eq!(running_pid(&path).unwrap(), None);

        std::fs::write(&path, "1234567890 left over from a crash").unwrap();
        assert_eq!(running_pid(&path).unwrap(), None);

        let owner = PidFile::create(&path).unwrap();
        let this_process = std::process::id() as i32;
        assert_eq!(running_pid(&path).unwrap(), Some(this_process));
        assert!(PidFile::create(&path).is_err(), "only one owner at a time");
        assert_eq!(running_pid(&path).unwrap(), Some(this_process));

        drop(owner);
        assert_eq!(running_pid(&path).unwrap(), None);
    }
}
