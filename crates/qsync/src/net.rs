//! Shared small network helpers.

use qsync_core::{QsyncError, Result};

pub(crate) fn parse_port_range(range: &str) -> Result<(u16, u16)> {
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| QsyncError::Config("port range must be A-B".into()))?;
    let start = start
        .parse::<u16>()
        .map_err(|_| QsyncError::Config(format!("invalid port range {range:?}")))?;
    let end = end
        .parse::<u16>()
        .map_err(|_| QsyncError::Config(format!("invalid port range {range:?}")))?;
    if start == 0 || start > end {
        return Err(QsyncError::Config(format!("invalid port range {range:?}")));
    }
    Ok((start, end))
}

pub(crate) fn is_ipv6_unavailable(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EAFNOSUPPORT) | Some(libc::EPROTONOSUPPORT) | Some(libc::EADDRNOTAVAIL)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_port_ranges() {
        assert_eq!(parse_port_range("41000-41010").unwrap(), (41000, 41010));
        assert_eq!(parse_port_range("41000-41000").unwrap(), (41000, 41000));
        assert!(parse_port_range("41010-41000").is_err());
        assert!(parse_port_range("0-10").is_err());
        assert!(parse_port_range("41000").is_err());
        assert!(parse_port_range("a-b").is_err());
    }

    #[test]
    fn identifies_ipv6_unavailable_errors() {
        for errno in [
            libc::EAFNOSUPPORT,
            libc::EPROTONOSUPPORT,
            libc::EADDRNOTAVAIL,
        ] {
            assert!(is_ipv6_unavailable(&std::io::Error::from_raw_os_error(
                errno
            )));
        }
        assert!(!is_ipv6_unavailable(&std::io::Error::from_raw_os_error(
            libc::EADDRINUSE
        )));
    }
}
