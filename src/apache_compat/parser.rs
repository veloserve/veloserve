//! Apache Configuration Parser
//!
//! Parses Apache httpd.conf and vhost files into structured data.

use std::fs;
use std::path::{Path, PathBuf};

use crate::apache_compat::{
    errors::{ApacheParseError, ParseResult},
    ApacheConfig, ApacheDirective, ApacheSslConfig, ApacheVirtualHost,
};

/// Maximum nesting depth of `<Block>` directives the parser will descend into.
const MAX_BLOCK_DEPTH: usize = 32;

/// Parser for Apache configuration files
pub struct ApacheConfigParser {
    /// Enable verbose logging
    verbose: bool,
    /// Expand includes (Include, IncludeOptional directives)
    expand_includes: bool,
}

impl ApacheConfigParser {
    /// Create a new parser with default settings
    pub fn new() -> Self {
        Self {
            verbose: false,
            expand_includes: true,
        }
    }

    /// Enable/disable verbose logging
    pub fn verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Enable/disable expanding include directives
    pub fn expand_includes(mut self, expand: bool) -> Self {
        self.expand_includes = expand;
        self
    }

    /// Parse configuration from a file
    pub fn parse_file<P: AsRef<Path>>(&self, path: P) -> ParseResult<ApacheConfig> {
        let content = fs::read_to_string(&path).map_err(|e| ApacheParseError::IoError {
            path: path.as_ref().to_path_buf(),
            source: e,
        })?;

        self.parse(&content)
    }

    /// Parse configuration from string content
    pub fn parse(&self, content: &str) -> ParseResult<ApacheConfig> {
        let lines: Vec<&str> = content.lines().collect();
        let mut cursor = 0;
        let directives = self.parse_directives(&lines, &mut cursor, 0, None)?;

        let mut config = ApacheConfig::default();
        self.collect_config(&directives, &mut config);
        config.global_directives = directives;

        Ok(config)
    }

    /// Parse directives until the end of `lines`, or until the block opened as
    /// `block` is closed.
    ///
    /// `cursor` is the index of the next line to read and is advanced in place so
    /// that the caller resumes after the block this call consumed.
    fn parse_directives(
        &self,
        lines: &[&str],
        cursor: &mut usize,
        depth: usize,
        block: Option<&str>,
    ) -> ParseResult<Vec<ApacheDirective>> {
        if depth > MAX_BLOCK_DEPTH {
            return Err(ApacheParseError::NestingTooDeep {
                max_depth: MAX_BLOCK_DEPTH,
            });
        }

        let mut directives = Vec::new();

        while *cursor < lines.len() {
            let line_number = *cursor + 1;
            let trimmed = lines[*cursor].trim();
            *cursor += 1;

            // Skip empty lines
            if trimmed.is_empty() {
                continue;
            }

            // Handle comments (kept for context)
            if trimmed.starts_with('#') {
                directives.push(ApacheDirective::Comment(trimmed.to_string()));
                continue;
            }

            // A closing tag ends the block we are parsing; anything else is a
            // stray or mismatched tag and the surrounding config cannot be
            // trusted, so fail rather than silently dropping directives.
            if let Some(closing) = closing_block_name(trimmed) {
                return match block {
                    Some(open) if open == closing => Ok(directives),
                    _ => Err(ApacheParseError::SyntaxError {
                        line: line_number,
                        message: format!("unexpected closing tag </{}>", closing),
                    }),
                };
            }

            if trimmed.starts_with('<') {
                let (name, args) = parse_block_header(trimmed)?;
                // Consume the block body even when the block type is unsupported,
                // so its directives do not leak into the enclosing scope.
                let content = self.parse_directives(lines, cursor, depth + 1, Some(&name))?;

                match build_block(&name, &args, content) {
                    Ok(directive) => directives.push(directive),
                    Err(e) => {
                        if self.verbose {
                            eprintln!("Warning at line {}: {:?}", line_number, e);
                        }
                    }
                }
                continue;
            }

            // Parse directive
            match self.parse_line(trimmed) {
                Ok(directive) => directives.push(directive),
                Err(e) => {
                    if self.verbose {
                        eprintln!("Warning at line {}: {:?}", line_number, e);
                    }
                    // Continue parsing even if one line fails
                }
            }
        }

        if block.is_some() {
            return Err(ApacheParseError::UnclosedBlock);
        }

        Ok(directives)
    }

    /// Walk parsed directives and pull out virtual hosts, includes and modules.
    ///
    /// Recurses into container blocks because real configurations routinely wrap
    /// a `<VirtualHost>` in `<IfModule ssl_module>`.
    fn collect_config(&self, directives: &[ApacheDirective], config: &mut ApacheConfig) {
        for directive in directives {
            match directive {
                ApacheDirective::VirtualHost { addresses, content } => {
                    if let Ok(vhost) = self.parse_virtual_host(addresses, content) {
                        config.virtual_hosts.push(vhost);
                    }
                }
                ApacheDirective::Directory { content, .. }
                | ApacheDirective::IfModule { content, .. }
                | ApacheDirective::Files { content, .. } => {
                    self.collect_config(content, config);
                }
                ApacheDirective::Simple { name, value } => match name.as_str() {
                    "Include" | "IncludeOptional" => {
                        if self.expand_includes {
                            config.includes.push(PathBuf::from(value));
                        }
                    }
                    "LoadModule" => {
                        let parts: Vec<&str> = value.split_whitespace().collect();
                        if parts.len() >= 2 {
                            config
                                .modules
                                .push((parts[0].to_string(), PathBuf::from(parts[1])));
                        }
                    }
                    _ => {}
                },
                ApacheDirective::Comment(_) => {}
            }
        }
    }

    /// Parse a single line into a directive
    fn parse_line(&self, line: &str) -> ParseResult<ApacheDirective> {
        // Simple directive: Name value
        let parts: Vec<&str> = line.splitn(2, char::is_whitespace).collect();
        if parts.is_empty() {
            return Err(ApacheParseError::EmptyDirective);
        }

        let name = parts[0].to_string();
        let value = parts.get(1).unwrap_or(&"").trim().to_string();

        Ok(ApacheDirective::Simple { name, value })
    }

    /// Parse VirtualHost block content into structured VirtualHost
    fn parse_virtual_host(
        &self,
        addresses: &[String],
        content: &[ApacheDirective],
    ) -> ParseResult<ApacheVirtualHost> {
        let mut vhost = ApacheVirtualHost::default();

        // Extract port from address (e.g., "*:80" or "127.0.0.1:443")
        for addr in addresses {
            if let Some(port_str) = addr.split(':').nth(1) {
                if let Ok(port) = port_str.parse::<u16>() {
                    vhost.port = port;
                    break;
                }
            }
        }

        // Parse content directives
        for directive in content {
            if let ApacheDirective::Simple { name, value } = directive {
                match name.as_str() {
                    "ServerName" => {
                        if vhost.server_names.is_empty() {
                            vhost.server_names.push(value.clone());
                        }
                    }
                    "ServerAlias" => {
                        for alias in value.split_whitespace() {
                            vhost.server_names.push(alias.to_string());
                        }
                    }
                    "DocumentRoot" => {
                        vhost.document_root = Some(PathBuf::from(value));
                    }
                    "SSLEngine" => {
                        let enabled = value.eq_ignore_ascii_case("on");
                        if vhost.ssl.is_none() {
                            vhost.ssl = Some(ApacheSslConfig {
                                enabled,
                                ..Default::default()
                            });
                        } else if let Some(ref mut ssl) = vhost.ssl {
                            ssl.enabled = enabled;
                        }
                    }
                    "SSLCertificateFile" => {
                        if vhost.ssl.is_none() {
                            vhost.ssl = Some(ApacheSslConfig::default());
                        }
                        if let Some(ref mut ssl) = vhost.ssl {
                            ssl.certificate_file = Some(PathBuf::from(value));
                        }
                    }
                    "SSLCertificateKeyFile" => {
                        if vhost.ssl.is_none() {
                            vhost.ssl = Some(ApacheSslConfig::default());
                        }
                        if let Some(ref mut ssl) = vhost.ssl {
                            ssl.certificate_key_file = Some(PathBuf::from(value));
                        }
                    }
                    "DirectoryIndex" => {
                        vhost.directory_index =
                            value.split_whitespace().map(|s| s.to_string()).collect();
                    }
                    "ErrorLog" => {
                        vhost.error_log = Some(PathBuf::from(value));
                    }
                    "CustomLog" => {
                        // CustomLog has format: path format [env]
                        let path = value.split_whitespace().next().map(PathBuf::from);
                        vhost.custom_log = path;
                    }
                    name if name.starts_with("php_admin_") => {
                        let key = name.strip_prefix("php_admin_").unwrap_or(name);
                        vhost.php_settings.insert(key.to_string(), value.clone());
                    }
                    _ => {}
                }
            }
        }

        Ok(vhost)
    }
}

impl Default for ApacheConfigParser {
    fn default() -> Self {
        Self::new()
    }
}

/// Split a block opening line such as `<VirtualHost *:80>` into its lowercased
/// block name and its arguments.
fn parse_block_header(line: &str) -> ParseResult<(String, Vec<String>)> {
    let end_pos = line.find('>').ok_or(ApacheParseError::UnclosedBlock)?;
    let mut parts = line[1..end_pos].split_whitespace();

    let name = parts
        .next()
        .ok_or(ApacheParseError::EmptyBlock)?
        .to_lowercase();
    let args = parts.map(|s| s.to_string()).collect();

    Ok((name, args))
}

/// Return the lowercased block name of a closing tag such as `</VirtualHost>`.
fn closing_block_name(line: &str) -> Option<String> {
    let rest = line.strip_prefix("</")?;
    let end_pos = rest.find('>')?;

    Some(rest[..end_pos].trim().to_lowercase())
}

/// Build the directive for a parsed block, or report the block type as unsupported.
fn build_block(
    name: &str,
    args: &[String],
    content: Vec<ApacheDirective>,
) -> ParseResult<ApacheDirective> {
    match name {
        "virtualhost" => Ok(ApacheDirective::VirtualHost {
            addresses: args.to_vec(),
            content,
        }),
        "directory" => Ok(ApacheDirective::Directory {
            path: args.first().cloned().unwrap_or_else(|| "/".to_string()),
            content,
        }),
        "ifmodule" => Ok(ApacheDirective::IfModule {
            module: args.first().cloned().unwrap_or_default(),
            content,
        }),
        "files" => Ok(ApacheDirective::Files {
            pattern: args.first().cloned().unwrap_or_default(),
            content,
        }),
        _ => Err(ApacheParseError::UnknownBlock(name.to_string())),
    }
}
