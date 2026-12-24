//! Optional TCP socket buffer configuration for data connections.

use std::io;
use std::mem::size_of;
use std::os::fd::AsRawFd;

/// Request `requested` bytes for both `SO_RCVBUF` and `SO_SNDBUF` on
/// `socket`. Returns the effective `(receive, send)` values reported by the
/// kernel.
///
/// Linux caps requests at `net.core.rmem_max`/`net.core.wmem_max` and
/// doubles the effective socket buffer size.
pub(crate) fn set_socket_buffer<S: AsRawFd>(socket: &S, requested: u64) -> io::Result<(u64, u64)> {
    let size = requested.min(libc::c_int::MAX as u64) as libc::c_int;
    for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        // SAFETY: `socket` owns a valid fd; `size` is a valid c_int value.
        let rc = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                &size as *const libc::c_int as *const libc::c_void,
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((
        get_socket_buffer(socket, libc::SO_RCVBUF)?,
        get_socket_buffer(socket, libc::SO_SNDBUF)?,
    ))
}

fn get_socket_buffer<S: AsRawFd>(socket: &S, option: libc::c_int) -> io::Result<u64> {
    let mut effective: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `socket` owns a valid fd; `effective` and `len` are valid
    // out-parameters for the option.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            &mut effective as *mut libc::c_int as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(effective.max(0) as u64)
}

/// Apply the optional per-socket buffer request. Leaving `requested` unset
/// preserves the operating system's automatic TCP buffer tuning.
pub(crate) fn apply_socket_buffer<S: AsRawFd>(
    socket: &S,
    requested: Option<u64>,
    role: &'static str,
) {
    let Some(requested) = requested else {
        return;
    };
    match set_socket_buffer(socket, requested) {
        Ok((receive, send)) => {
            let expected = requested.min(libc::c_int::MAX as u64).saturating_mul(2);
            if receive < expected || send < expected {
                tracing::warn!(
                    role,
                    requested,
                    receive,
                    send,
                    "TCP socket buffer request was capped; raise net.core.rmem_max/net.core.wmem_max or lower --tcp-socket-buffer"
                );
            } else {
                tracing::debug!(
                    role,
                    requested,
                    receive,
                    send,
                    "configured TCP socket buffer"
                );
            }
        }
        Err(error) => {
            tracing::warn!(
                role,
                requested,
                %error,
                "failed to set TCP socket buffer"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn sets_and_inherits_listener_socket_buffer() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let requested = 32 * 1024;
        let (receive, send) = set_socket_buffer(&listener, requested).unwrap();
        assert!(receive >= requested);
        assert!(send >= requested);

        let address = listener.local_addr().unwrap();
        let client = thread::spawn(move || TcpStream::connect(address).unwrap());
        let (accepted, _) = listener.accept().unwrap();
        let _client = client.join().unwrap();
        let accepted_receive = get_socket_buffer(&accepted, libc::SO_RCVBUF).unwrap();
        let accepted_send = get_socket_buffer(&accepted, libc::SO_SNDBUF).unwrap();
        assert!(accepted_receive >= requested);
        assert!(accepted_send >= requested);
    }
}
