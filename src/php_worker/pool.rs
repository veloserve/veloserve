//! Worker Pool Management
//!
//! Manages a pool of PHP worker processes for handling concurrent requests.
//! Uses EA-PHP, CloudLinux alt-PHP, or system php-cgi as the execution engine.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::protocol::{PhpRequest, PhpResponse};
use crate::sandbox;

pub struct PhpWorker {
    pub id: usize,
    pub process: Child,
    pub busy: bool,
}

pub struct WorkerPool {
    workers: Vec<PhpWorker>,
    max_workers: usize,
    memory_limit: String,
    max_execution_time: u32,
    php_ini: Option<PathBuf>,
    php_binary: PathBuf,
}

/// What a claimed execution slot needs to run PHP without holding the pool
/// lock: the lock only guards slot bookkeeping, never the PHP run itself.
pub struct ExecutionSlot {
    pub worker_id: usize,
    pub php_binary: PathBuf,
    pub memory_limit: String,
    pub max_execution_time: u32,
}

impl WorkerPool {
    pub fn new(
        max_workers: usize,
        memory_limit: String,
        max_execution_time: u32,
        php_ini: Option<PathBuf>,
        php_binary: PathBuf,
    ) -> Self {
        let mut pool = Self {
            workers: Vec::with_capacity(max_workers),
            max_workers,
            memory_limit,
            max_execution_time,
            php_ini,
            php_binary,
        };

        pool.spawn_workers();
        pool
    }

    fn spawn_workers(&mut self) {
        for id in 0..self.max_workers {
            match self.spawn_worker(id) {
                Ok(worker) => {
                    self.workers.push(worker);
                }
                Err(e) => {
                    eprintln!("[vephp] Failed to spawn worker {}: {}", id, e);
                }
            }
        }
    }

    fn spawn_worker(&self, id: usize) -> Result<PhpWorker, Box<dyn std::error::Error>> {
        let mut cmd = Command::new(&self.php_binary);

        if let Some(ref ini) = self.php_ini {
            cmd.arg("-c").arg(ini);
        }

        cmd.arg("-d")
            .arg(format!("memory_limit={}", self.memory_limit));
        cmd.arg("-d")
            .arg(format!("max_execution_time={}", self.max_execution_time));
        cmd.arg("-q");

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let process = cmd.spawn()?;

        Ok(PhpWorker {
            id,
            process,
            busy: false,
        })
    }

    /// Claim a free execution slot, or `None` when every slot is busy.
    ///
    /// The caller runs PHP with the returned settings after dropping the pool
    /// lock, then hands the slot back with [`WorkerPool::release`]. Holding the
    /// lock across the run would serialize every PHP request on the server.
    pub fn try_claim(&mut self) -> Option<ExecutionSlot> {
        let worker = self.workers.iter_mut().find(|w| !w.busy)?;
        worker.busy = true;
        Some(ExecutionSlot {
            worker_id: worker.id,
            php_binary: self.php_binary.clone(),
            memory_limit: self.memory_limit.clone(),
            max_execution_time: self.max_execution_time,
        })
    }

    /// Return a slot claimed with [`WorkerPool::try_claim`].
    pub fn release(&mut self, worker_id: usize) {
        if let Some(worker) = self.workers.iter_mut().find(|w| w.id == worker_id) {
            worker.busy = false;
        }
    }

    pub fn status_json(&self) -> String {
        let total = self.workers.len();
        let busy = self.workers.iter().filter(|w| w.busy).count();
        let available = total - busy;

        format!(
            "{{\"total_workers\":{},\"busy\":{},\"available\":{},\"php_binary\":\"{}\"}}",
            total,
            busy,
            available,
            self.php_binary.display()
        )
    }

    pub fn shutdown(&mut self) {
        for worker in &mut self.workers {
            let _ = worker.process.kill();
        }
        self.workers.clear();
    }
}

pub fn run_php(
    php_binary: &Path,
    memory_limit: &str,
    max_execution_time: u32,
    request: &PhpRequest,
    script: &Path,
) -> PhpResponse {
    let mut cmd = Command::new(php_binary);
    cmd.arg("-d").arg(format!("memory_limit={}", memory_limit));
    cmd.arg("-d")
        .arg(format!("max_execution_time={}", max_execution_time));
    cmd.arg(script);

    // `server_vars` is caller-supplied. Passing it through wholesale would let
    // a caller set LD_PRELOAD, PHPRC or PHP_INI_SCAN_DIR and execute its own
    // code as the vephp user regardless of which script it is allowed to run.
    // `php_cgi_env` also pins SCRIPT_FILENAME to `script`: php-cgi in CGI mode
    // runs that file, not its argv path.
    for (key, value) in sandbox::php_cgi_env(&request.server_vars, script) {
        cmd.env(key, value);
    }

    // php-cgi reads a POST body from stdin, exactly as in VeloServe's CGI mode.
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.spawn().and_then(|mut child| {
        let body = request.body.clone();
        let stdin = child.stdin.take();
        // Fed from a thread so a large body cannot deadlock against php-cgi
        // filling its stdout pipe before it has read all of stdin.
        let writer = std::thread::spawn(move || {
            if let Some(mut stdin) = stdin {
                // A script that never reads its body closes the pipe early;
                // that is not an error worth failing the request over.
                let _ = stdin.write_all(&body);
            }
        });
        let output = child.wait_with_output();
        let _ = writer.join();
        output
    });

    match output {
        Ok(result) => {
            let stdout = String::from_utf8_lossy(&result.stdout);
            let stderr = String::from_utf8_lossy(&result.stderr);

            // Same rule as VeloServe's CGI mode: output wins over the exit
            // code, so a script that prints an error page and exits non-zero
            // (a PHP fatal with display_errors on) still reaches the client.
            if result.status.success() || !result.stdout.is_empty() {
                PhpResponse::ok(&stdout, &stderr)
            } else {
                PhpResponse::error(&format!(
                    "PHP exit code {:?}: {}",
                    result.status.code(),
                    stderr
                ))
            }
        }
        Err(e) => PhpResponse::error(&format!("Failed to execute PHP ({:?}): {}", php_binary, e)),
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool_with(workers: usize) -> WorkerPool {
        // The idle worker processes are irrelevant here; /bin/true exits at once.
        WorkerPool::new(
            workers,
            "128M".to_string(),
            30,
            None,
            PathBuf::from("/bin/true"),
        )
    }

    #[test]
    fn slots_run_out_and_come_back() {
        let mut pool = pool_with(2);

        let first = pool.try_claim().expect("first slot");
        let second = pool.try_claim().expect("second slot");
        assert_ne!(first.worker_id, second.worker_id);
        assert!(
            pool.try_claim().is_none(),
            "a full pool must refuse, not queue"
        );

        pool.release(first.worker_id);
        let again = pool.try_claim().expect("released slot is reusable");
        assert_eq!(again.worker_id, first.worker_id);
    }
}
