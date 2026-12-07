//! Request Sandboxing
//!
//! The vephp socket is reachable by every local user on a shared host, so a
//! request arriving on it is untrusted input. This module holds the two checks
//! that keep an untrusted request from turning into arbitrary code execution:
//! confining `script_path` to an operator-configured document root, and
//! dropping environment variables that would let a caller steer the PHP
//! process (loader preloads, alternate php.ini locations, and similar).

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Why a request was refused before it reached a PHP worker.
#[derive(Debug, PartialEq, Eq)]
pub enum SandboxError {
    /// vephp was started without `--docroot`, so nothing may be executed.
    NoDocumentRoots,
    /// The path does not exist, or resolving it failed.
    Unresolvable,
    /// The path resolved to something other than a regular file.
    NotAFile,
    /// The path does not have a `.php` extension.
    NotPhp,
    /// The path resolved outside every configured document root.
    OutsideDocumentRoots,
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDocumentRoots => write!(
                f,
                "vephp was started without --docroot, so it refuses to execute anything"
            ),
            Self::Unresolvable => write!(f, "script path does not exist"),
            Self::NotAFile => write!(f, "script path is not a regular file"),
            Self::NotPhp => write!(f, "script path is not a .php file"),
            Self::OutsideDocumentRoots => {
                write!(f, "script path is outside every configured document root")
            }
        }
    }
}

impl std::error::Error for SandboxError {}

/// The set of document roots vephp is allowed to execute out of.
///
/// Roots are canonicalized once at startup so that per-request checks compare
/// two fully resolved paths and a symlinked root does not defeat the check.
pub struct Sandbox {
    roots: Vec<PathBuf>,
}

impl Sandbox {
    /// Canonicalize the configured roots, dropping any that cannot be resolved.
    ///
    /// Returns the sandbox alongside the roots that were rejected, so the
    /// caller can report them rather than silently running with fewer roots
    /// than the operator asked for.
    pub fn new(roots: &[PathBuf]) -> (Self, Vec<PathBuf>) {
        let mut resolved = Vec::with_capacity(roots.len());
        let mut rejected = Vec::new();

        for root in roots {
            match root.canonicalize() {
                Ok(path) if path.is_dir() => resolved.push(path),
                _ => rejected.push(root.clone()),
            }
        }

        (Self { roots: resolved }, rejected)
    }

    /// True when no usable document root is configured.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// The resolved roots, for startup logging.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Resolve a client-supplied script path to a path that is safe to execute.
    ///
    /// The returned path is the canonical one and is what the caller must hand
    /// to PHP — passing the original back would reopen the symlink and `..`
    /// escapes that canonicalization just closed.
    pub fn resolve(&self, script_path: &Path) -> Result<PathBuf, SandboxError> {
        if self.roots.is_empty() {
            return Err(SandboxError::NoDocumentRoots);
        }

        let resolved = script_path
            .canonicalize()
            .map_err(|_| SandboxError::Unresolvable)?;

        if !resolved.is_file() {
            return Err(SandboxError::NotAFile);
        }

        let is_php = resolved
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("php"));
        if !is_php {
            return Err(SandboxError::NotPhp);
        }

        if !self.roots.iter().any(|root| resolved.starts_with(root)) {
            return Err(SandboxError::OutsideDocumentRoots);
        }

        Ok(resolved)
    }
}

/// CGI/1.1 variables vephp forwards verbatim.
///
/// Anything outside this list plus `HTTP_*` is dropped. An allowlist is used
/// deliberately: a denylist would have to keep pace with every future loader
/// and PHP knob that happens to be spelled as an environment variable.
const ALLOWED_CGI_VARS: &[&str] = &[
    "AUTH_TYPE",
    "CONTENT_LENGTH",
    "CONTENT_TYPE",
    "DOCUMENT_ROOT",
    "GATEWAY_INTERFACE",
    "HTTPS",
    "PATH_INFO",
    "PATH_TRANSLATED",
    "QUERY_STRING",
    "REDIRECT_STATUS",
    "REMOTE_ADDR",
    "REMOTE_HOST",
    "REMOTE_PORT",
    "REMOTE_USER",
    "REQUEST_METHOD",
    "REQUEST_URI",
    "SCRIPT_FILENAME",
    "SCRIPT_NAME",
    "SERVER_ADDR",
    "SERVER_NAME",
    "SERVER_PORT",
    "SERVER_PROTOCOL",
    "SERVER_SOFTWARE",
];

/// True when `name` may be passed through to the PHP process.
///
/// `HTTP_PROXY` is excluded even though it matches the `HTTP_` prefix: it is
/// derived from a caller-controlled `Proxy:` header and is read as the outbound
/// proxy setting by common HTTP clients (httpoxy, CVE-2016-5385).
pub fn is_forwardable_server_var(name: &str) -> bool {
    let well_formed = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if !well_formed {
        return false;
    }

    if name == "HTTP_PROXY" {
        return false;
    }

    name.starts_with("HTTP_") || ALLOWED_CGI_VARS.contains(&name)
}

/// Drop every environment variable the caller is not allowed to set.
pub fn sanitize_server_vars(vars: &HashMap<String, String>) -> Vec<(&String, &String)> {
    vars.iter()
        .filter(|(name, _)| is_forwardable_server_var(name))
        .collect()
}

/// The environment to run `script` under: the caller's forwardable variables,
/// with `SCRIPT_FILENAME` pinned to the sandbox-validated script.
///
/// In CGI mode (`REDIRECT_STATUS` set) php-cgi executes the file named by
/// `SCRIPT_FILENAME`, or failing that `PATH_TRANSLATED`, rather than its argv
/// path. A caller-chosen `SCRIPT_FILENAME` would therefore run any file on
/// disk after the sandbox had approved a different one. Pinning it here makes
/// the validated path the only one php-cgi can pick; with it set,
/// `PATH_TRANSLATED` is plain request data again and is left alone.
pub fn php_cgi_env(vars: &HashMap<String, String>, script: &Path) -> Vec<(String, String)> {
    sanitize_server_vars(vars)
        .into_iter()
        .filter(|(name, _)| name.as_str() != "SCRIPT_FILENAME")
        .map(|(name, value)| (name.clone(), value.clone()))
        .chain(std::iter::once((
            "SCRIPT_FILENAME".to_string(),
            script.to_string_lossy().into_owned(),
        )))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_php(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, "<?php echo 1;").expect("write fixture");
        path
    }

    #[test]
    fn resolves_a_script_inside_a_document_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let script = write_php(root.path(), "index.php");
        let (sandbox, rejected) = Sandbox::new(&[root.path().to_path_buf()]);

        assert!(rejected.is_empty());
        assert_eq!(
            sandbox.resolve(&script).expect("inside root"),
            script.canonicalize().expect("canonical fixture")
        );
    }

    #[test]
    fn refuses_a_script_outside_every_document_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let script = write_php(elsewhere.path(), "evil.php");
        let (sandbox, _) = Sandbox::new(&[root.path().to_path_buf()]);

        assert_eq!(
            sandbox.resolve(&script),
            Err(SandboxError::OutsideDocumentRoots)
        );
    }

    #[test]
    fn refuses_a_traversal_out_of_a_document_root() {
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("public_html");
        fs::create_dir(&root).expect("create root");
        let script = write_php(base.path(), "secret.php");
        let (sandbox, _) = Sandbox::new(std::slice::from_ref(&root));

        // The literal path a caller would send to climb out of the root.
        let traversal = root.join("..").join("secret.php");
        assert_eq!(
            sandbox.resolve(&traversal),
            Err(SandboxError::OutsideDocumentRoots)
        );
        assert!(script.exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_pointing_out_of_a_document_root() {
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("public_html");
        fs::create_dir(&root).expect("create root");
        let target = write_php(base.path(), "outside.php");
        let link = root.join("shortcut.php");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let (sandbox, _) = Sandbox::new(&[root]);
        assert_eq!(
            sandbox.resolve(&link),
            Err(SandboxError::OutsideDocumentRoots)
        );
    }

    #[test]
    fn refuses_a_non_php_file_inside_a_document_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let script = root.path().join("passwd");
        fs::write(&script, "root:x:0:0").expect("write fixture");
        let (sandbox, _) = Sandbox::new(&[root.path().to_path_buf()]);

        assert_eq!(sandbox.resolve(&script), Err(SandboxError::NotPhp));
    }

    #[test]
    fn refuses_a_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("bundle.php");
        fs::create_dir(&dir).expect("create dir");
        let (sandbox, _) = Sandbox::new(&[root.path().to_path_buf()]);

        assert_eq!(sandbox.resolve(&dir), Err(SandboxError::NotAFile));
    }

    #[test]
    fn refuses_a_missing_script() {
        let root = tempfile::tempdir().expect("tempdir");
        let (sandbox, _) = Sandbox::new(&[root.path().to_path_buf()]);

        assert_eq!(
            sandbox.resolve(&root.path().join("nope.php")),
            Err(SandboxError::Unresolvable)
        );
    }

    #[test]
    fn refuses_everything_when_no_document_root_is_configured() {
        let root = tempfile::tempdir().expect("tempdir");
        let script = write_php(root.path(), "index.php");
        let (sandbox, _) = Sandbox::new(&[]);

        assert!(sandbox.is_empty());
        assert_eq!(sandbox.resolve(&script), Err(SandboxError::NoDocumentRoots));
    }

    #[test]
    fn reports_document_roots_that_cannot_be_resolved() {
        let root = tempfile::tempdir().expect("tempdir");
        let missing = root.path().join("absent");
        let (sandbox, rejected) =
            Sandbox::new(&[root.path().to_path_buf(), missing.clone(), missing.clone()]);

        assert_eq!(sandbox.roots().len(), 1);
        assert_eq!(rejected, vec![missing.clone(), missing]);
    }

    #[test]
    fn forwards_cgi_and_http_variables() {
        assert!(is_forwardable_server_var("REQUEST_METHOD"));
        assert!(is_forwardable_server_var("SCRIPT_FILENAME"));
        assert!(is_forwardable_server_var("HTTP_USER_AGENT"));
        assert!(is_forwardable_server_var("HTTP_X_FORWARDED_FOR"));
    }

    #[test]
    fn drops_variables_that_would_steer_the_php_process() {
        for name in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "PHPRC",
            "PHP_INI_SCAN_DIR",
            "PHP_VALUE",
            "PHP_ADMIN_VALUE",
            "PATH",
            "HTTP_PROXY",
        ] {
            assert!(!is_forwardable_server_var(name), "{name} must be dropped");
        }
    }

    #[test]
    fn drops_malformed_variable_names() {
        for name in ["", "lowercase", "HAS SPACE", "HAS=EQUALS", "HTTP_A;B"] {
            assert!(!is_forwardable_server_var(name), "{name:?} must be dropped");
        }
    }

    #[test]
    fn sanitize_keeps_only_forwardable_variables() {
        let mut vars = HashMap::new();
        vars.insert("REQUEST_METHOD".to_string(), "GET".to_string());
        vars.insert("HTTP_ACCEPT".to_string(), "*/*".to_string());
        vars.insert("LD_PRELOAD".to_string(), "/tmp/evil.so".to_string());

        let kept: Vec<&str> = sanitize_server_vars(&vars)
            .into_iter()
            .map(|(name, _)| name.as_str())
            .collect();

        assert_eq!(kept.len(), 2);
        assert!(kept.contains(&"REQUEST_METHOD"));
        assert!(kept.contains(&"HTTP_ACCEPT"));
    }

    /// Regression: the sandbox validated `script_path`, but php-cgi in CGI
    /// mode ran whatever the caller put in `SCRIPT_FILENAME` instead.
    #[test]
    fn php_cgi_env_pins_script_filename_to_the_validated_script() {
        let mut vars = HashMap::new();
        vars.insert("REDIRECT_STATUS".to_string(), "200".to_string());
        vars.insert(
            "SCRIPT_FILENAME".to_string(),
            "/home/other/evil.php".to_string(),
        );
        vars.insert(
            "PATH_TRANSLATED".to_string(),
            "/var/www/site/extra".to_string(),
        );

        let env = php_cgi_env(&vars, Path::new("/var/www/site/index.php"));

        let script_filenames: Vec<&str> = env
            .iter()
            .filter(|(name, _)| name == "SCRIPT_FILENAME")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(script_filenames, vec!["/var/www/site/index.php"]);
        assert!(env
            .iter()
            .any(|(name, value)| name == "PATH_TRANSLATED" && value == "/var/www/site/extra"));
    }

    #[test]
    fn php_cgi_env_sets_script_filename_when_the_caller_omits_it() {
        let env = php_cgi_env(&HashMap::new(), Path::new("/var/www/site/index.php"));
        assert_eq!(
            env,
            vec![(
                "SCRIPT_FILENAME".to_string(),
                "/var/www/site/index.php".to_string()
            )]
        );
    }
}
