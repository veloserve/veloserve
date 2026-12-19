//! vephp Worker Server
//!
//! Manages the socket server that receives PHP requests from VeloServe
//! and dispatches them to worker processes using EA-PHP or system PHP.
//! Unix-only: uses Unix domain sockets for IPC.
//!
//! The socket has no authentication of its own, so on a shared host the
//! filesystem permissions on the socket are the entire access control story
//! and every request that arrives is treated as untrusted input. See
//! [`crate::sandbox`] for the checks applied to each request.

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use crate::pool::{self, WorkerPool};
#[cfg(unix)]
use crate::protocol::{self, PhpRequest, PhpResponse, RequestType};
#[cfg(unix)]
use crate::sandbox::Sandbox;
use crate::Config;

/// Socket mode: owner and group only.
///
/// The previous `0o666` let every local user on the box connect. On the
/// shared-hosting and cPanel deployments this daemon targets, every tenant is
/// a local user, so a world-writable socket in front of an unauthenticated
/// "execute this file" service is a cross-tenant privilege escalation.
#[cfg(unix)]
const SOCKET_MODE: u32 = 0o660;

/// How long a single connection may take to send its request or receive its
/// response before the serving thread gives up. Without this a caller can hold
/// threads open indefinitely and starve the daemon.
#[cfg(unix)]
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an Execute request waits for a free worker slot before vephp
/// answers 503. Short bursts above the worker count queue briefly, as they
/// would in front of php-fpm, instead of failing outright.
#[cfg(unix)]
pub(crate) const SLOT_WAIT: Duration = Duration::from_secs(10);

pub struct PhpWorkerServer {
    config: Config,
    #[cfg(unix)]
    pool: Arc<Mutex<WorkerPool>>,
}

/// Everything a connection thread needs, so the accept loop clones one handle.
#[cfg(unix)]
struct ServerContext {
    pool: Arc<Mutex<WorkerPool>>,
    /// Signalled whenever a slot is released, to wake one waiting request.
    slot_freed: Condvar,
    sandbox: Arc<Sandbox>,
    verbose: bool,
}

impl PhpWorkerServer {
    pub fn new(config: Config, php_binary: PathBuf) -> Self {
        #[cfg(unix)]
        let pool = Arc::new(Mutex::new(WorkerPool::new(
            config.workers,
            config.memory_limit.clone(),
            config.max_execution_time,
            config.php_ini.clone(),
            php_binary,
        )));

        Self {
            config,
            #[cfg(unix)]
            pool,
        }
    }

    #[cfg(unix)]
    pub fn run(&self) -> Result<(), Box<dyn std::error::Error>> {
        let (sandbox, rejected_roots) = Sandbox::new(&self.config.doc_roots);

        for root in &rejected_roots {
            eprintln!(
                "[vephp] WARNING: --docroot {} does not resolve to a directory; ignoring it",
                root.display()
            );
        }

        if sandbox.is_empty() {
            eprintln!(
                "[vephp] WARNING: no usable --docroot configured. Execute requests will be \
                 refused. Pass --docroot <PATH> (repeatable) to allow PHP execution."
            );
        } else {
            for root in sandbox.roots() {
                println!("[vephp] Document root: {}", root.display());
            }
        }

        if self.config.socket.starts_with('/') {
            let _ = std::fs::remove_file(&self.config.socket);

            if let Some(parent) = std::path::Path::new(&self.config.socket).parent() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let listener = UnixListener::bind(&self.config.socket)?;

        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::metadata(&self.config.socket)?;
            let mut permissions = metadata.permissions();
            permissions.set_mode(SOCKET_MODE);
            std::fs::set_permissions(&self.config.socket, permissions)?;
        }

        println!(
            "[vephp] Listening on: {} (mode {:o})",
            self.config.socket, SOCKET_MODE
        );

        let context = Arc::new(ServerContext {
            pool: Arc::clone(&self.pool),
            slot_freed: Condvar::new(),
            sandbox: Arc::new(sandbox),
            verbose: self.config.verbose,
        });

        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let context = Arc::clone(&context);

                    thread::spawn(move || {
                        if let Err(e) = handle_connection(stream, &context) {
                            eprintln!("[vephp] Connection error: {}", e);
                        }
                    });
                }
                Err(e) => {
                    eprintln!("[vephp] Accept error: {}", e);
                }
            }
        }

        Ok(())
    }

    #[cfg(not(unix))]
    pub fn run(&self) -> Result<(), Box<dyn std::error::Error>> {
        Err("vephp requires Unix (Linux/macOS). Windows is not supported.".into())
    }
}

#[cfg(unix)]
fn handle_connection(
    mut stream: UnixStream,
    context: &ServerContext,
) -> Result<(), Box<dyn std::error::Error>> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;

    let frame = match protocol::read_frame(&mut stream)? {
        Some(frame) => frame,
        // Peer connected and closed without sending anything.
        None => return Ok(()),
    };

    let request: PhpRequest = match postcard::from_bytes(&frame) {
        Ok(req) => req,
        Err(e) => {
            let response = PhpResponse::error(&format!("Invalid request: {}", e));
            send_response(&mut stream, &response)?;
            return Ok(());
        }
    };

    if context.verbose {
        println!(
            "[vephp] Request: {:?} {}",
            request.request_type,
            request.script_path.display()
        );
    }

    let response = match request.request_type {
        RequestType::Execute => execute(context, &request),
        RequestType::HealthCheck => PhpResponse::ok("healthy", ""),
        RequestType::Status => {
            let pool = lock_pool(&context.pool);
            PhpResponse::ok("status", &pool.status_json())
        }
    };

    send_response(&mut stream, &response)?;

    Ok(())
}

/// Validate the requested script, then run it.
///
/// The sandbox returns the canonical path and that is what reaches PHP, so the
/// worker never sees the caller's spelling of the path.
#[cfg(unix)]
fn execute(context: &ServerContext, request: &PhpRequest) -> PhpResponse {
    let script = match context.sandbox.resolve(&request.script_path) {
        Ok(script) => script,
        Err(e) => {
            eprintln!("[vephp] Refused {}: {}", request.script_path.display(), e);
            // The caller is told it was refused but not which check tripped,
            // so the socket cannot be used to probe the filesystem.
            return PhpResponse::error("Refused: script path is not executable by this worker")
                .with_status(403);
        }
    };

    let deadline = std::time::Instant::now() + SLOT_WAIT;
    let mut pool = lock_pool(&context.pool);
    let slot = loop {
        if let Some(slot) = pool.try_claim() {
            break slot;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return PhpResponse::error("All PHP workers are busy").with_status(503);
        }
        pool = match context.slot_freed.wait_timeout(pool, deadline - now) {
            Ok((guard, _)) => guard,
            Err(poisoned) => poisoned.into_inner().0,
        };
    };
    drop(pool);

    // Hands the slot back however the run ends, including a panic in it, and
    // wakes one request waiting for a slot.
    struct Release<'a> {
        context: &'a ServerContext,
        worker_id: usize,
    }
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            lock_pool(&self.context.pool).release(self.worker_id);
            self.context.slot_freed.notify_one();
        }
    }
    let _release = Release {
        context,
        worker_id: slot.worker_id,
    };

    // The pool lock is not held here, so requests run concurrently up to the
    // number of slots.
    pool::run_php(
        &slot.php_binary,
        &slot.memory_limit,
        slot.max_execution_time,
        request,
        &script,
    )
}

/// Take the pool lock, recovering from a poisoned mutex.
///
/// A panic in one connection thread must not turn every later request into a
/// panic too. The pool's guarded state is worker bookkeeping and a queue, both
/// of which are safe to keep using after a failed request.
#[cfg(unix)]
fn lock_pool(pool: &Mutex<WorkerPool>) -> std::sync::MutexGuard<'_, WorkerPool> {
    pool.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(unix)]
fn send_response(
    stream: &mut UnixStream,
    response: &PhpResponse,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut response_bytes = postcard::to_stdvec(response)?;
    // Without this, VeloServe only sees the connection close and cannot log why.
    if response_bytes.len() > protocol::MAX_FRAME_BYTES as usize {
        let message = format!(
            "PHP response of {} bytes is larger than the {} bytes vephp can pass on",
            response_bytes.len(),
            protocol::MAX_FRAME_BYTES
        );
        eprintln!("[vephp] {}", message);
        response_bytes = postcard::to_stdvec(&PhpResponse::error(&message))?;
    }
    protocol::write_frame(stream, &response_bytes)?;
    Ok(())
}
