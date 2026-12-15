//! Minimal SOCKS5 TCP CONNECT client (RFC 1928, RFC 1929).
//!
//! Only the CONNECT command is supported; UDP ASSOCIATE and BIND are
//! intentionally out of scope.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use qsync_core::{QsyncError, Result};

const VERSION: u8 = 0x05;
const AUTH_VERSION: u8 = 0x01;
const METHOD_NO_AUTH: u8 = 0x00;
const METHOD_USER_PASSWORD: u8 = 0x02;
const METHOD_NO_ACCEPTABLE: u8 = 0xff;
const COMMAND_CONNECT: u8 = 0x01;
const ADDRESS_IPV4: u8 = 0x01;
const ADDRESS_DOMAIN: u8 = 0x03;
const ADDRESS_IPV6: u8 = 0x04;

/// Parsed `--socks5 host:port` proxy address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Socks5Proxy {
    pub host: String,
    pub port: u16,
}

impl Socks5Proxy {
    pub fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        if input.is_empty() {
            return Err(QsyncError::Config(
                "--socks5 requires a proxy address in host:port form".into(),
            ));
        }

        let (host, port_text) = if let Some(rest) = input.strip_prefix('[') {
            let (host, after_host) = rest.split_once(']').ok_or_else(|| {
                QsyncError::Config(format!(
                    "invalid --socks5 proxy address {input:?}: expected [IPv6]:port"
                ))
            })?;
            let port_text = after_host.strip_prefix(':').ok_or_else(|| {
                QsyncError::Config(format!(
                    "invalid --socks5 proxy address {input:?}: expected [IPv6]:port"
                ))
            })?;
            if host.parse::<Ipv6Addr>().is_err() {
                return Err(QsyncError::Config(format!(
                    "invalid --socks5 IPv6 address {input:?}"
                )));
            }
            (host, port_text)
        } else {
            let (host, port_text) = input.rsplit_once(':').ok_or_else(|| {
                QsyncError::Config(format!(
                    "invalid --socks5 proxy address {input:?}: expected host:port"
                ))
            })?;
            if host.is_empty() || host.contains(':') || host.contains(['[', ']']) {
                return Err(QsyncError::Config(format!(
                    "invalid --socks5 proxy address {input:?}: expected host:port or [IPv6]:port"
                )));
            }
            (host, port_text)
        };

        if host.is_empty() {
            return Err(QsyncError::Config(
                "SOCKS5 proxy host must not be empty".into(),
            ));
        }
        let port = port_text
            .parse::<u16>()
            .map_err(|_| QsyncError::Config(format!("invalid --socks5 port in {input:?}")))?;
        if port == 0 {
            return Err(QsyncError::Config(
                "SOCKS5 proxy port must be in 1..=65535".into(),
            ));
        }
        Ok(Self {
            host: host.to_string(),
            port,
        })
    }

    fn display(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Optional SOCKS5 username/password credentials (RFC 1929).
pub struct Socks5Auth {
    username: String,
    password: String,
}

impl std::fmt::Debug for Socks5Auth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Socks5Auth")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl Socks5Auth {
    pub fn new(username: &str, password: &str) -> Result<Self> {
        if !(1..=255).contains(&username.len()) {
            return Err(QsyncError::Config(
                "--socks5-user must be 1..=255 bytes".into(),
            ));
        }
        if !(1..=255).contains(&password.len()) {
            return Err(QsyncError::Config(
                "--socks5-password must be 1..=255 bytes".into(),
            ));
        }
        Ok(Self {
            username: username.to_string(),
            password: password.to_string(),
        })
    }
}

/// Connect to `target_host:target_port` through the SOCKS5 proxy and return
/// the established TCP stream with handshake timeouts cleared.
pub fn connect(
    proxy: &Socks5Proxy,
    target_host: &str,
    target_port: u16,
    auth: Option<&Socks5Auth>,
    timeout: Duration,
) -> Result<TcpStream> {
    let request = build_connect_request(target_host, target_port)?;
    let proxy_name = proxy.display();
    let deadline = Instant::now() + timeout;

    let addresses: Vec<_> = (proxy.host.as_str(), proxy.port)
        .to_socket_addrs()
        .map_err(|err| {
            QsyncError::DataConnection(format!("resolve SOCKS5 proxy {proxy_name}: {err}"))
        })?
        .collect();
    if addresses.is_empty() {
        return Err(QsyncError::DataConnection(format!(
            "no addresses for SOCKS5 proxy {proxy_name}"
        )));
    }

    let mut stream = None;
    let mut last_connect_error = None;
    for address in &addresses {
        let Some(remaining) = remaining_until(deadline) else {
            break;
        };
        match TcpStream::connect_timeout(address, remaining) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(err) => last_connect_error = Some((*address, err)),
        }
    }
    let mut stream = match stream {
        Some(stream) => stream,
        None => {
            return Err(match last_connect_error {
                Some((address, err)) => QsyncError::DataConnection(format!(
                    "connect SOCKS5 proxy {proxy_name} at {address}: {err}"
                )),
                None => QsyncError::DataConnection(format!(
                    "timed out connecting to SOCKS5 proxy {proxy_name} after {timeout:?}"
                )),
            });
        }
    };
    stream.set_nodelay(true).ok();

    let Some(remaining) = remaining_until(deadline) else {
        return Err(QsyncError::DataConnection(format!(
            "timed out before SOCKS5 handshake with proxy {proxy_name}"
        )));
    };
    stream.set_read_timeout(Some(remaining)).map_err(|err| {
        QsyncError::DataConnection(format!("set SOCKS5 proxy {proxy_name} read timeout: {err}"))
    })?;
    stream.set_write_timeout(Some(remaining)).map_err(|err| {
        QsyncError::DataConnection(format!(
            "set SOCKS5 proxy {proxy_name} write timeout: {err}"
        ))
    })?;

    handshake(&mut stream, &proxy_name, &request, auth)?;

    stream.set_read_timeout(None).map_err(|err| {
        QsyncError::DataConnection(format!(
            "clear SOCKS5 proxy {proxy_name} read timeout: {err}"
        ))
    })?;
    stream.set_write_timeout(None).map_err(|err| {
        QsyncError::DataConnection(format!(
            "clear SOCKS5 proxy {proxy_name} write timeout: {err}"
        ))
    })?;
    Ok(stream)
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    (!remaining.is_zero()).then_some(remaining)
}

fn build_connect_request(target_host: &str, target_port: u16) -> Result<Vec<u8>> {
    let mut request = Vec::new();
    request.extend_from_slice(&[VERSION, COMMAND_CONNECT, 0x00]);
    if let Ok(address) = target_host.parse::<Ipv4Addr>() {
        request.push(ADDRESS_IPV4);
        request.extend_from_slice(&address.octets());
    } else if let Ok(address) = target_host.parse::<Ipv6Addr>() {
        request.push(ADDRESS_IPV6);
        request.extend_from_slice(&address.octets());
    } else {
        let bytes = target_host.as_bytes();
        if bytes.is_empty() || bytes.len() > 255 {
            return Err(QsyncError::DataConnection(format!(
                "SOCKS5 target host {target_host:?} must be 1..=255 bytes"
            )));
        }
        request.push(ADDRESS_DOMAIN);
        request.push(bytes.len() as u8);
        request.extend_from_slice(bytes);
    }
    request.extend_from_slice(&target_port.to_be_bytes());
    Ok(request)
}

fn handshake(
    stream: &mut TcpStream,
    proxy_name: &str,
    request: &[u8],
    auth: Option<&Socks5Auth>,
) -> Result<()> {
    let mut methods = vec![METHOD_NO_AUTH];
    if auth.is_some() {
        methods.push(METHOD_USER_PASSWORD);
    }
    let mut greeting = Vec::with_capacity(2 + methods.len());
    greeting.push(VERSION);
    greeting.push(methods.len() as u8);
    greeting.extend_from_slice(&methods);
    write_all(stream, &greeting, proxy_name, "greeting")?;

    let mut method_reply = [0u8; 2];
    read_exact(stream, &mut method_reply, proxy_name, "method reply")?;
    if method_reply[0] != VERSION {
        return Err(invalid_reply(
            proxy_name,
            format!("unsupported method reply version 0x{:02x}", method_reply[0]),
        ));
    }
    match method_reply[1] {
        METHOD_NO_AUTH => {}
        METHOD_USER_PASSWORD => {
            let auth = auth.ok_or_else(|| {
                QsyncError::DataConnection(format!(
                    "SOCKS5 proxy {proxy_name} requested username/password authentication; use --socks5-user and --socks5-password"
                ))
            })?;
            authenticate(stream, proxy_name, auth)?;
        }
        METHOD_NO_ACCEPTABLE => {
            let message = if auth.is_some() {
                format!("SOCKS5 proxy {proxy_name} rejected the offered authentication methods")
            } else {
                format!(
                    "SOCKS5 proxy {proxy_name} requires authentication; use --socks5-user and --socks5-password"
                )
            };
            return Err(QsyncError::DataConnection(message));
        }
        other => {
            return Err(invalid_reply(
                proxy_name,
                format!("unsupported authentication method 0x{other:02x}"),
            ));
        }
    }

    write_all(stream, request, proxy_name, "connect request")?;
    let mut reply = [0u8; 4];
    read_exact(stream, &mut reply, proxy_name, "connect reply")?;
    if reply[0] != VERSION {
        return Err(invalid_reply(
            proxy_name,
            format!("unsupported connect reply version 0x{:02x}", reply[0]),
        ));
    }
    if reply[1] != 0x00 {
        let description = reply_description(reply[1]);
        let target = describe_request_target(request);
        return Err(QsyncError::DataConnection(format!(
            "SOCKS5 proxy {proxy_name} could not connect to {target}: {description} (reply 0x{:02x})",
            reply[1]
        )));
    }
    if reply[2] != 0x00 {
        return Err(invalid_reply(
            proxy_name,
            format!("non-zero reserved byte 0x{:02x}", reply[2]),
        ));
    }

    let bound_address_len = match reply[3] {
        ADDRESS_IPV4 => 4,
        ADDRESS_IPV6 => 16,
        ADDRESS_DOMAIN => {
            let mut length = [0u8; 1];
            read_exact(stream, &mut length, proxy_name, "bound domain length")?;
            if length[0] == 0 {
                return Err(invalid_reply(
                    proxy_name,
                    "empty bound domain address".into(),
                ));
            }
            usize::from(length[0])
        }
        other => {
            return Err(invalid_reply(
                proxy_name,
                format!("unsupported bound address type 0x{other:02x}"),
            ));
        }
    };
    let mut discard = vec![0u8; bound_address_len + 2];
    read_exact(stream, &mut discard, proxy_name, "bound address")?;
    Ok(())
}

fn authenticate(stream: &mut TcpStream, proxy_name: &str, auth: &Socks5Auth) -> Result<()> {
    let mut message = Vec::with_capacity(3 + auth.username.len() + auth.password.len());
    message.push(AUTH_VERSION);
    message.push(auth.username.len() as u8);
    message.extend_from_slice(auth.username.as_bytes());
    message.push(auth.password.len() as u8);
    message.extend_from_slice(auth.password.as_bytes());
    write_all(stream, &message, proxy_name, "username/password request")?;

    let mut reply = [0u8; 2];
    read_exact(stream, &mut reply, proxy_name, "username/password reply")?;
    if reply[0] != AUTH_VERSION {
        return Err(invalid_reply(
            proxy_name,
            format!(
                "unsupported authentication reply version 0x{:02x}",
                reply[0]
            ),
        ));
    }
    if reply[1] != 0x00 {
        return Err(QsyncError::DataConnection(format!(
            "SOCKS5 proxy {proxy_name} authentication failed (status 0x{:02x})",
            reply[1]
        )));
    }
    Ok(())
}

fn reply_description(code: u8) -> &'static str {
    match code {
        0x01 => "general SOCKS server failure",
        0x02 => "connection not allowed by ruleset",
        0x03 => "network unreachable",
        0x04 => "host unreachable",
        0x05 => "connection refused",
        0x06 => "TTL expired",
        0x07 => "command not supported",
        0x08 => "address type not supported",
        _ => "unknown SOCKS error",
    }
}

fn describe_request_target(request: &[u8]) -> String {
    // The request layout is: VER, CMD, RSV, ATYP, ADDR..., PORT.
    match request.get(3).copied() {
        Some(ADDRESS_IPV4) => {
            let addr = Ipv4Addr::new(request[4], request[5], request[6], request[7]);
            let port = u16::from_be_bytes([request[8], request[9]]);
            format!("{addr}:{port}")
        }
        Some(ADDRESS_IPV6) => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&request[4..20]);
            let port = u16::from_be_bytes([request[20], request[21]]);
            format!("[{}]:{port}", Ipv6Addr::from(octets))
        }
        Some(ADDRESS_DOMAIN) => {
            let len = usize::from(request[4]);
            let host = String::from_utf8_lossy(&request[5..5 + len]);
            let port = u16::from_be_bytes([request[5 + len], request[6 + len]]);
            format!("{host}:{port}")
        }
        _ => "<target>".into(),
    }
}

fn invalid_reply(proxy_name: &str, detail: String) -> QsyncError {
    QsyncError::DataConnection(format!(
        "SOCKS5 proxy {proxy_name}: invalid reply: {detail}"
    ))
}

fn read_exact(
    stream: &mut TcpStream,
    buffer: &mut [u8],
    proxy_name: &str,
    stage: &str,
) -> Result<()> {
    stream
        .read_exact(buffer)
        .map_err(|err| io_error(proxy_name, &format!("handshake {stage}"), err))
}

fn write_all(stream: &mut TcpStream, buffer: &[u8], proxy_name: &str, stage: &str) -> Result<()> {
    stream
        .write_all(buffer)
        .map_err(|err| io_error(proxy_name, &format!("handshake {stage}"), err))
}

fn io_error(proxy_name: &str, action: &str, err: std::io::Error) -> QsyncError {
    let message = if matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        format!("SOCKS5 proxy {proxy_name}: {action} timed out; check proxy connectivity")
    } else {
        format!("SOCKS5 proxy {proxy_name}: {action}: {err}")
    };
    QsyncError::DataConnection(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{SocketAddr, TcpListener};
    use std::thread::{self, JoinHandle};

    fn spawn_proxy<F>(handler: F) -> (SocketAddr, JoinHandle<()>)
    where
        F: FnOnce(TcpStream) + Send + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handler(stream);
        });
        (address, handle)
    }

    fn proxy_at(address: SocketAddr) -> Socks5Proxy {
        Socks5Proxy {
            host: address.ip().to_string(),
            port: address.port(),
        }
    }

    #[test]
    fn parses_proxy_addresses() {
        assert_eq!(
            Socks5Proxy::parse("127.0.0.1:1080").unwrap(),
            Socks5Proxy {
                host: "127.0.0.1".into(),
                port: 1080
            }
        );
        assert_eq!(
            Socks5Proxy::parse("[::1]:7890").unwrap(),
            Socks5Proxy {
                host: "::1".into(),
                port: 7890
            }
        );
        assert_eq!(
            Socks5Proxy::parse("proxy.internal:1080").unwrap(),
            Socks5Proxy {
                host: "proxy.internal".into(),
                port: 1080
            }
        );
        for bad in [
            "",
            "127.0.0.1",
            ":1080",
            "host:",
            "host:0",
            "host:65536",
            "host:notaport",
            "[::1]",
            "::1:1080",
            "[not-v6]:1080",
        ] {
            assert!(Socks5Proxy::parse(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn builds_connect_requests_for_all_address_types() {
        let ipv4 = build_connect_request("1.2.3.4", 80).unwrap();
        assert_eq!(ipv4, vec![5, 1, 0, 1, 1, 2, 3, 4, 0, 80]);

        let ipv6 = build_connect_request("::1", 0x1234).unwrap();
        let mut expected = vec![5, 1, 0, 4];
        expected.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        expected.extend_from_slice(&[0x12, 0x34]);
        assert_eq!(ipv6, expected);

        let domain = build_connect_request("example.com", 443).unwrap();
        let mut expected = vec![5, 1, 0, 3, 11];
        expected.extend_from_slice(b"example.com");
        expected.extend_from_slice(&[0x01, 0xbb]);
        assert_eq!(domain, expected);

        assert!(build_connect_request("", 80).is_err());
        assert!(build_connect_request(&"a".repeat(256), 80).is_err());
    }

    #[test]
    fn no_auth_connect_handshake_succeeds() {
        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            stream.write_all(&[5, 0]).unwrap();

            let mut request = [0u8; 10];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(request, [5, 1, 0, 1, 127, 0, 0, 1, 0x30, 0x39]);
            stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
            stream.write_all(b"ok").unwrap();
        });

        let mut stream = connect(
            &proxy_at(address),
            "127.0.0.1",
            12345,
            None,
            Duration::from_secs(2),
        )
        .unwrap();
        let mut payload = [0u8; 2];
        stream.read_exact(&mut payload).unwrap();
        assert_eq!(&payload, b"ok");
        server.join().unwrap();
    }

    #[test]
    fn username_password_authentication_succeeds() {
        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 4];
            stream.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting, [5, 2, 0, 2]);
            stream.write_all(&[5, 2]).unwrap();

            let mut auth = [0u8; 11];
            stream.read_exact(&mut auth).unwrap();
            assert_eq!(&auth, b"\x01\x04user\x04pass");
            stream.write_all(&[1, 0]).unwrap();

            let mut header = [0u8; 4];
            stream.read_exact(&mut header).unwrap();
            assert_eq!(header, [5, 1, 0, 3]);
            let mut length = [0u8; 1];
            stream.read_exact(&mut length).unwrap();
            let mut target = vec![0u8; usize::from(length[0]) + 2];
            stream.read_exact(&mut target).unwrap();
            assert_eq!(&target[..11], b"example.com");

            // Reply with an IPv6 bound address to exercise reply parsing.
            let mut reply = vec![5, 0, 0, 4];
            reply.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
            reply.extend_from_slice(&[0, 0]);
            stream.write_all(&reply).unwrap();
        });

        let auth = Socks5Auth::new("user", "pass").unwrap();
        let _stream = connect(
            &proxy_at(address),
            "example.com",
            8080,
            Some(&auth),
            Duration::from_secs(2),
        )
        .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn reports_authentication_requirements_and_failures() {
        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            stream.write_all(&[5, 0xff]).unwrap();
        });
        let err = connect(
            &proxy_at(address),
            "127.0.0.1",
            80,
            None,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 4);
        let text = err.to_string();
        assert!(text.contains("requires authentication"), "{text}");
        assert!(text.contains("--socks5-user"), "{text}");
        server.join().unwrap();

        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 4];
            stream.read_exact(&mut greeting).unwrap();
            stream.write_all(&[5, 2]).unwrap();
            let mut auth = [0u8; 11];
            stream.read_exact(&mut auth).unwrap();
            stream.write_all(&[1, 1]).unwrap();
        });
        let auth = Socks5Auth::new("user", "wrong").unwrap();
        let err = connect(
            &proxy_at(address),
            "127.0.0.1",
            80,
            Some(&auth),
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 4);
        assert!(err.to_string().contains("authentication failed"), "{err}");
        server.join().unwrap();
    }

    #[test]
    fn reports_connect_reply_errors() {
        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            stream.write_all(&[5, 0]).unwrap();
            let mut request = [0u8; 10];
            stream.read_exact(&mut request).unwrap();
            stream
                .write_all(&[5, 0x05, 0, 1, 0, 0, 0, 0, 0, 0])
                .unwrap();
        });
        let err = connect(
            &proxy_at(address),
            "127.0.0.1",
            12345,
            None,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 4);
        let text = err.to_string();
        assert!(text.contains("127.0.0.1:12345"), "{text}");
        assert!(text.contains("connection refused"), "{text}");
        assert!(text.contains("reply 0x05"), "{text}");
        server.join().unwrap();
    }

    #[test]
    fn reports_malformed_reply_and_timeout() {
        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            stream.write_all(&[4, 0]).unwrap();
        });
        let err = connect(
            &proxy_at(address),
            "127.0.0.1",
            80,
            None,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 4);
        assert!(err.to_string().contains("invalid reply"), "{err}");
        server.join().unwrap();

        let (address, server) = spawn_proxy(|mut stream| {
            let mut greeting = [0u8; 3];
            stream.read_exact(&mut greeting).unwrap();
            thread::sleep(Duration::from_millis(400));
        });
        let started = Instant::now();
        let err = connect(
            &proxy_at(address),
            "127.0.0.1",
            80,
            None,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 4);
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(1));
        server.join().unwrap();
    }
}
