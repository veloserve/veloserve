//! Listening sockets for the HTTP server: TCP and Unix domain sockets.

use std::future::Future;
use std::io;
use std::net::SocketAddr;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;

/// A bound socket that yields connections and the client address to report.
pub(super) trait Accept: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;

    fn accept(&self) -> impl Future<Output = io::Result<(Self::Stream, SocketAddr)>> + Send;
}

impl Accept for TcpListener {
    type Stream = tokio::net::TcpStream;

    async fn accept(&self) -> io::Result<(Self::Stream, SocketAddr)> {
        TcpListener::accept(self).await
    }
}

#[cfg(unix)]
pub(super) use unix::{bind_unix, set_mode};

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::io::{self, ErrorKind};
    use std::net::{Ipv4Addr, SocketAddr};
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::path::Path;

    use tokio::net::{UnixListener, UnixStream};

    use super::Accept;

    impl Accept for UnixListener {
        type Stream = UnixStream;

        /// Unix peers have no IP address. They are always on this machine, so
        /// they are reported as loopback, as a local proxy using TCP would be.
        async fn accept(&self) -> io::Result<(Self::Stream, SocketAddr)> {
            let (stream, _) = UnixListener::accept(self).await?;
            Ok((stream, SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))
        }
    }

    /// Bind a Unix socket at `path` with the given permission bits.
    ///
    /// The kernel leaves the socket file behind when a server exits, so a file
    /// nobody is listening on is replaced. Anything else at `path` is an error.
    pub(in crate::server) async fn bind_unix(path: &Path, mode: u32) -> io::Result<UnixListener> {
        remove_stale_socket(path).await?;
        let listener = UnixListener::bind(path)?;
        set_mode(path, mode)?;
        Ok(listener)
    }

    pub(in crate::server) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    async fn remove_stale_socket(path: &Path) -> io::Result<()> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        if !metadata.file_type().is_socket() {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "a file that is not a socket already exists there",
            ));
        }
        match UnixStream::connect(path).await {
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => fs::remove_file(path),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => Err(e),
            _ => Err(io::Error::new(
                ErrorKind::AddrInUse,
                "another process is listening on it",
            )),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn mode_of(path: &Path) -> u32 {
            fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        #[tokio::test]
        async fn applies_the_configured_mode() {
            let dir = tempfile::tempdir().unwrap();
            for mode in [0o600, 0o666] {
                let path = dir.path().join(format!("{mode:o}.sock"));
                let _listener = bind_unix(&path, mode).await.unwrap();
                assert_eq!(mode_of(&path), mode);
            }
        }

        #[tokio::test]
        async fn replaces_a_stale_socket_but_not_a_live_one() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("http.sock");

            let first = bind_unix(&path, 0o666).await.unwrap();
            let err = bind_unix(&path, 0o666).await.unwrap_err();
            assert_eq!(err.kind(), ErrorKind::AddrInUse);

            drop(first);
            assert!(path.exists(), "dropping a listener leaves its file");
            bind_unix(&path, 0o666).await.unwrap();
        }

        #[tokio::test]
        async fn never_deletes_a_regular_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("important.txt");
            fs::write(&path, "data").unwrap();
            assert!(bind_unix(&path, 0o666).await.is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "data");
        }
    }
}
