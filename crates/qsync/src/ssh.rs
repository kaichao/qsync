//! Remote target parsing and the remote server command line.
//!
//! Destination paths are never interpolated into the remote shell command;
//! only `remote_bin` and the port range are shell-escaped arguments.

use qsync_core::{QsyncError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSpec {
    /// Target passed to ssh, including `user@` and IPv6 brackets.
    pub ssh_target: String,
    /// Host used for the TCP data connection, without brackets.
    pub connect_host: String,
    /// Remote destination path.
    pub path: String,
}

pub fn parse_destination(input: &str) -> Result<RemoteSpec> {
    let mut in_brackets = false;
    let mut separator = None;
    for (index, ch) in input.char_indices() {
        match ch {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' if !in_brackets => {
                separator = Some(index);
                break;
            }
            _ => {}
        }
    }
    let separator =
        separator.ok_or_else(|| QsyncError::Config("destination must be user@host:path".into()))?;
    let target = &input[..separator];
    let path = &input[separator + 1..];
    if target.is_empty() {
        return Err(QsyncError::Config("destination host is empty".into()));
    }
    if path.is_empty() {
        return Err(QsyncError::Config("destination path is empty".into()));
    }
    if path.ends_with('/') {
        return Err(QsyncError::Config(
            "destination must name a file, not a directory".into(),
        ));
    }

    let (user, host) = match target.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, target),
    };
    if user.is_some_and(str::is_empty) {
        return Err(QsyncError::Config("destination user is empty".into()));
    }
    if host.is_empty() {
        return Err(QsyncError::Config("destination host is empty".into()));
    }
    let connect_host = if let Some(inner) = host.strip_prefix('[') {
        let inner = inner
            .strip_suffix(']')
            .ok_or_else(|| QsyncError::Config("unterminated IPv6 bracket".into()))?;
        if inner.is_empty() {
            return Err(QsyncError::Config("destination host is empty".into()));
        }
        inner
    } else {
        if host.contains(']') {
            return Err(QsyncError::Config("unmatched IPv6 bracket".into()));
        }
        host
    };

    Ok(RemoteSpec {
        ssh_target: target.to_string(),
        connect_host: connect_host.to_string(),
        path: path.to_string(),
    })
}

pub fn shell_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            escaped.push_str("'\\''");
        } else {
            escaped.push(ch);
        }
    }
    escaped.push('\'');
    escaped
}

pub fn remote_command(remote_bin: &str, port_range: Option<&str>, verbose: bool) -> String {
    let mut command = format!("{} server --stdio", shell_escape(remote_bin));
    if verbose {
        command.push_str(" --verbose");
    }
    if let Some(range) = port_range {
        command.push_str(" --port-range ");
        command.push_str(&shell_escape(range));
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipv4_and_optional_user() {
        let spec = parse_destination("alice@example.com:/tmp/out.bin").unwrap();
        assert_eq!(spec.ssh_target, "alice@example.com");
        assert_eq!(spec.connect_host, "example.com");
        assert_eq!(spec.path, "/tmp/out.bin");

        let spec = parse_destination("example.com:out.bin").unwrap();
        assert_eq!(spec.ssh_target, "example.com");
        assert_eq!(spec.path, "out.bin");
    }

    #[test]
    fn parses_ipv6_and_colons_in_path() {
        let spec = parse_destination("alice@[2001:db8::1]:/tmp/a:b.bin").unwrap();
        assert_eq!(spec.ssh_target, "alice@[2001:db8::1]");
        assert_eq!(spec.connect_host, "2001:db8::1");
        assert_eq!(spec.path, "/tmp/a:b.bin");
    }

    #[test]
    fn rejects_bad_destinations() {
        assert!(parse_destination("host").is_err());
        assert!(parse_destination("host:").is_err());
        assert!(parse_destination("host:/tmp/").is_err());
        assert!(parse_destination("@host:/tmp/x").is_err());
        assert!(parse_destination("user@[::1:/tmp/x").is_err());
    }

    #[test]
    fn shell_escaping_handles_quotes() {
        assert_eq!(shell_escape("qsync"), "'qsync'");
        assert_eq!(shell_escape("a'b"), "'a'\\''b'");
    }
}
