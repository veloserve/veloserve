//! Communication Protocol
//!
//! Defines the protocol between VeloServe and veloserve-php workers.
//! Messages are encoded with postcard, so VeloServe and vephp have to come from
//! the same release.
//!
//! # Wire format
//!
//! Every message in both directions is a frame: a 4-byte big-endian length
//! followed by exactly that many bytes of postcard payload. Framing is what
//! makes a message boundary knowable — without it a reader cannot tell a
//! complete message from a short read, and anything larger than the read
//! buffer is silently truncated into a deserialization error.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;

/// Largest frame accepted in either direction: an upload on its way to PHP, or
/// a file PHP sends back. Uploads are limited before this by `[server]
/// max_body_size`.
pub const MAX_FRAME_BYTES: u32 = 1024 * 1024 * 1024;

/// Memory set aside for a frame before any of it has arrived.
///
/// A caller on the socket is untrusted, so the length it declares must not
/// decide how much is allocated. Beyond this, memory grows with the bytes that
/// were really sent.
const INITIAL_FRAME_CAPACITY: usize = 64 * 1024;

fn frame_buffer(length: u32) -> Vec<u8> {
    Vec::with_capacity((length as usize).min(INITIAL_FRAME_CAPACITY))
}

fn check_complete(payload: Vec<u8>, length: u32) -> io::Result<Option<Vec<u8>>> {
    if payload.len() == length as usize {
        return Ok(Some(payload));
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        format!("frame ended after {} of {length} bytes", payload.len()),
    ))
}

/// Read one length-prefixed frame.
///
/// Returns `Ok(None)` when the peer closed the connection before sending
/// anything, which is an ordinary way for a connection to end rather than an
/// error.
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut length_bytes = [0u8; 4];
    match reader.read_exact(&mut length_bytes) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }

    let length = u32::from_be_bytes(length_bytes);
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {length} outside 1..={MAX_FRAME_BYTES}"),
        ));
    }

    let mut payload = frame_buffer(length);
    reader.take(u64::from(length)).read_to_end(&mut payload)?;
    check_complete(payload, length)
}

/// Write one length-prefixed frame.
pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len())
        .ok()
        .filter(|len| *len <= MAX_FRAME_BYTES)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame of {} bytes exceeds {MAX_FRAME_BYTES}", payload.len()),
            )
        })?;

    writer.write_all(&length.to_be_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

/// Async [`read_frame`], for the VeloServe side of the socket.
pub async fn read_frame_async<R>(reader: &mut R) -> io::Result<Option<Vec<u8>>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;

    let mut length_bytes = [0u8; 4];
    match reader.read_exact(&mut length_bytes).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }

    let length = u32::from_be_bytes(length_bytes);
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {length} outside 1..={MAX_FRAME_BYTES}"),
        ));
    }

    let mut payload = frame_buffer(length);
    reader
        .take(u64::from(length))
        .read_to_end(&mut payload)
        .await?;
    check_complete(payload, length)
}

/// Async [`write_frame`], for the VeloServe side of the socket.
pub async fn write_frame_async<W>(writer: &mut W, payload: &[u8]) -> io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;

    let length = u32::try_from(payload.len())
        .ok()
        .filter(|len| *len <= MAX_FRAME_BYTES)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("frame of {} bytes exceeds {MAX_FRAME_BYTES}", payload.len()),
            )
        })?;

    writer.write_all(&length.to_be_bytes()).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

/// Types of PHP requests
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum RequestType {
    /// Execute a PHP script
    Execute,
    /// Health check
    HealthCheck,
    /// Get status
    Status,
}

/// PHP request from VeloServe to veloserve-php
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PhpRequest {
    /// Type of request
    pub request_type: RequestType,
    /// Path to PHP script
    pub script_path: PathBuf,
    /// Request method (GET, POST, etc.)
    pub method: String,
    /// Request URI
    pub uri: String,
    /// HTTP headers
    pub headers: HashMap<String, String>,
    /// POST data or request body
    pub body: Vec<u8>,
    /// Query string parameters
    pub query_params: HashMap<String, String>,
    /// Server/environment variables ($_SERVER)
    pub server_vars: HashMap<String, String>,
    /// Document root
    pub document_root: PathBuf,
    /// Remote IP address
    pub remote_addr: String,
    /// Request timeout
    pub timeout_secs: u32,
}

impl PhpRequest {
    /// Create a simple PHP execution request
    pub fn execute(script_path: PathBuf) -> Self {
        Self {
            request_type: RequestType::Execute,
            script_path,
            method: "GET".to_string(),
            uri: "/".to_string(),
            headers: HashMap::new(),
            body: Vec::new(),
            query_params: HashMap::new(),
            server_vars: HashMap::new(),
            document_root: PathBuf::from("/var/www"),
            remote_addr: "127.0.0.1".to_string(),
            timeout_secs: 30,
        }
    }

    /// Create a health check request
    pub fn health_check() -> Self {
        Self {
            request_type: RequestType::HealthCheck,
            script_path: PathBuf::new(),
            method: "GET".to_string(),
            uri: "/health".to_string(),
            headers: HashMap::new(),
            body: Vec::new(),
            query_params: HashMap::new(),
            server_vars: HashMap::new(),
            document_root: PathBuf::from("/var/www"),
            remote_addr: "127.0.0.1".to_string(),
            timeout_secs: 5,
        }
    }
}

/// PHP response from veloserve-php to VeloServe
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PhpResponse {
    /// Whether the request was successful
    pub success: bool,
    /// HTTP status code (if applicable)
    pub status_code: u16,
    /// Response headers
    pub headers: HashMap<String, String>,
    /// Response body (stdout from PHP), as bytes because PHP also sends images
    /// and archives. Encoded the same way as the `String` it used to be.
    pub body: Vec<u8>,
    /// Error message (if any)
    pub error: Option<String>,
    ///stderr output
    pub stderr: String,
    /// Execution time in milliseconds
    pub execution_time_ms: u64,
    /// Whether response was queued
    pub queued: bool,
}

impl PhpResponse {
    /// Create a successful response
    pub fn ok(body: impl Into<Vec<u8>>, stderr: &str) -> Self {
        Self {
            success: true,
            status_code: 200,
            headers: HashMap::new(),
            body: body.into(),
            error: None,
            stderr: stderr.to_string(),
            execution_time_ms: 0,
            queued: false,
        }
    }

    /// Create an error response
    pub fn error(message: &str) -> Self {
        Self {
            success: false,
            status_code: 500,
            headers: HashMap::new(),
            body: Vec::new(),
            error: Some(message.to_string()),
            stderr: message.to_string(),
            execution_time_ms: 0,
            queued: false,
        }
    }

    /// Create a queued response (will be processed later)
    pub fn queued() -> Self {
        Self {
            success: true,
            status_code: 202,
            headers: HashMap::new(),
            body: Vec::new(),
            error: None,
            stderr: String::new(),
            execution_time_ms: 0,
            queued: true,
        }
    }

    /// Add a header to the response
    pub fn with_header(mut self, key: &str, value: &str) -> Self {
        self.headers.insert(key.to_string(), value.to_string());
        self
    }

    /// Set HTTP status code
    pub fn with_status(mut self, code: u16) -> Self {
        self.status_code = code;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn async_frames_interoperate_with_sync_frames() {
        // Client (async) writes, worker (sync) reads.
        let mut wire = Vec::new();
        write_frame_async(&mut wire, b"request")
            .await
            .expect("write");
        assert_eq!(
            read_frame(&mut wire.as_slice()).expect("read").as_deref(),
            Some(&b"request"[..])
        );

        // Worker (sync) writes, client (async) reads.
        let mut wire = Vec::new();
        write_frame(&mut wire, b"response").expect("write");
        assert_eq!(
            read_frame_async(&mut wire.as_slice())
                .await
                .expect("read")
                .as_deref(),
            Some(&b"response"[..])
        );
    }

    #[tokio::test]
    async fn async_read_rejects_an_oversized_length() {
        let frame = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
        let error = read_frame_async(&mut frame.as_slice())
            .await
            .expect_err("must reject");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn round_trips_a_frame() {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, b"payload").expect("write");

        let read = read_frame(&mut buffer.as_slice()).expect("read");
        assert_eq!(read.as_deref(), Some(&b"payload"[..]));
    }

    #[test]
    fn round_trips_a_request_larger_than_the_old_64_kib_buffer() {
        let mut request = PhpRequest::execute(PathBuf::from("/var/www/index.php"));
        request.body = vec![b'x'; 200_000];
        let encoded = postcard::to_stdvec(&request).expect("serialize");
        assert!(encoded.len() > 65536);

        let mut buffer = Vec::new();
        write_frame(&mut buffer, &encoded).expect("write");

        let read = read_frame(&mut buffer.as_slice())
            .expect("read")
            .expect("frame present");
        let decoded: PhpRequest = postcard::from_bytes(&read).expect("deserialize");
        assert_eq!(decoded.body.len(), 200_000);
    }

    #[test]
    fn reads_two_frames_from_one_stream() {
        let mut buffer = Vec::new();
        write_frame(&mut buffer, b"first").expect("write");
        write_frame(&mut buffer, b"second").expect("write");

        let mut reader = buffer.as_slice();
        assert_eq!(
            read_frame(&mut reader).expect("read").as_deref(),
            Some(&b"first"[..])
        );
        assert_eq!(
            read_frame(&mut reader).expect("read").as_deref(),
            Some(&b"second"[..])
        );
        assert_eq!(read_frame(&mut reader).expect("read"), None);
    }

    #[test]
    fn reports_a_clean_close_as_no_frame() {
        assert_eq!(read_frame(&mut [].as_slice()).expect("read"), None);
    }

    #[test]
    fn rejects_a_length_beyond_the_cap_without_allocating() {
        let mut frame = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
        frame.extend_from_slice(b"nowhere near that long");

        let error = read_frame(&mut frame.as_slice()).expect_err("must reject");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    /// The declared length alone must not reserve memory for the whole frame.
    #[test]
    fn a_declared_length_does_not_decide_the_allocation() {
        assert!(frame_buffer(MAX_FRAME_BYTES).capacity() <= 2 * INITIAL_FRAME_CAPACITY);
    }

    #[tokio::test]
    async fn async_read_rejects_a_truncated_payload() {
        let mut frame = MAX_FRAME_BYTES.to_be_bytes().to_vec();
        frame.extend_from_slice(b"only a few bytes");

        let error = read_frame_async(&mut frame.as_slice())
            .await
            .expect_err("must reject");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn rejects_a_zero_length_frame() {
        let frame = 0u32.to_be_bytes().to_vec();

        let error = read_frame(&mut frame.as_slice()).expect_err("must reject");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_a_truncated_payload_instead_of_accepting_a_short_read() {
        let mut frame = 64u32.to_be_bytes().to_vec();
        frame.extend_from_slice(b"only a few bytes");

        let error = read_frame(&mut frame.as_slice()).expect_err("must reject");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
}
