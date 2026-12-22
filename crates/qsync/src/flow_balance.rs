//! Linux bond-aware source selection for direct TCP data connections.
//!
//! A Linux bond with an L3/L4 hash policy can place several concurrent TCP
//! connections on the same slave when they use ephemeral source ports. This
//! module detects an egress bond and probes candidate source ports against
//! the live slave TX counters, then binds each connection to a source port
//! chosen to spread the connections across slaves. Policies where source
//! ports cannot influence the hash or environments where the bond is not
//! visible fall back to the regular connector.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

pub(crate) enum Outcome {
    Connected(Vec<TcpStream>),
    Failed {
        established: usize,
        error: io::Error,
    },
}

#[cfg(target_os = "linux")]
pub(crate) fn connect(
    addresses: &[SocketAddr],
    count: usize,
    timeout: Duration,
) -> Option<Outcome> {
    linux::connect(addresses, count, timeout)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn connect(
    _addresses: &[SocketAddr],
    _count: usize,
    _timeout: Duration,
) -> Option<Outcome> {
    None
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Outcome;
    use std::ffi::CStr;
    use std::fs;
    use std::io;
    use std::mem;
    use std::net::{
        IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpStream, UdpSocket,
    };
    use std::os::fd::FromRawFd;
    use std::path::PathBuf;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    const PORT_POOL_START: u16 = 20_000;
    const PORT_POOL_SIZE: usize = 10_000;
    const PROBE_PAYLOAD: &[u8] = &[0u8; 512];
    const PROBE_MIN_TX_BYTES: u64 = 256;
    const PROBE_POLL: Duration = Duration::from_micros(200);
    const PROBE_TIMEOUT: Duration = Duration::from_millis(20);
    const MAX_PROBES_LIMIT: usize = 1024;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum HashPolicy {
        Layer34,
        Layer23,
        Layer2Only,
        Unknown,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FlowSpec {
        src: SocketAddr,
        dst: SocketAddr,
    }

    struct BondContext {
        iface: String,
        policy_name: String,
        policy: HashPolicy,
        slaves: Vec<String>,
        source: (IpAddr, u32),
    }

    pub(super) fn connect(
        addresses: &[SocketAddr],
        count: usize,
        timeout: Duration,
    ) -> Option<Outcome> {
        connect_with_env(addresses, count, timeout, detect_bond, |ctx, spec| {
            probe_slave(spec, &ctx.slaves)
        })
    }

    fn connect_with_env(
        addresses: &[SocketAddr],
        count: usize,
        timeout: Duration,
        mut detect: impl FnMut(&SocketAddr) -> Option<BondContext>,
        mut probe: impl FnMut(&BondContext, &FlowSpec) -> Option<usize>,
    ) -> Option<Outcome> {
        if count < 2 {
            return None;
        }
        for (address_index, dst) in addresses.iter().enumerate() {
            let Some(ctx) = detect(dst) else {
                continue;
            };
            if !supports_source_port_balancing(ctx.policy) {
                tracing::debug!(
                    iface = %ctx.iface,
                    policy = %ctx.policy_name,
                    "bond hash policy cannot be balanced with source ports; using default connector"
                );
                continue;
            }
            let Some(plan) =
                plan_for_bond(&ctx, *dst, count, address_index, |spec| probe(&ctx, spec))
            else {
                tracing::debug!(
                    iface = %ctx.iface,
                    policy = %ctx.policy_name,
                    "no balanced source port found; using default connector"
                );
                continue;
            };
            let mut counts = vec![0usize; ctx.slaves.len()];
            for (_, slave) in &plan {
                counts[*slave] += 1;
            }
            tracing::debug!(
                iface = %ctx.iface,
                policy = %ctx.policy_name,
                slaves = ?ctx.slaves,
                ?counts,
                "balancing direct TCP data connections across bond slaves"
            );
            let mut streams = Vec::with_capacity(count);
            for (spec, _) in &plan {
                match connect_planned_stream(spec, timeout) {
                    Ok(stream) => streams.push(stream),
                    Err(err) => {
                        return Some(Outcome::Failed {
                            established: streams.len(),
                            error: err,
                        });
                    }
                }
            }
            return Some(Outcome::Connected(streams));
        }
        None
    }

    fn connect_planned_stream(spec: &FlowSpec, timeout: Duration) -> io::Result<TcpStream> {
        match connect_bound(spec.src, spec.dst, timeout) {
            Ok(stream) => Ok(stream),
            Err(err) if is_local_port_error(&err) => {
                tracing::debug!(
                    error = %err,
                    "balanced source port unavailable; using ephemeral source port"
                );
                TcpStream::connect_timeout(&spec.dst, timeout)
            }
            Err(err) => Err(err),
        }
    }

    fn detect_bond(dst: &SocketAddr) -> Option<BondContext> {
        let route_local = route_local_addr(dst)?;
        let local_ip = route_local.ip();
        let interfaces = net_interfaces();
        let iface = interfaces
            .iter()
            .find(|(_, ip, _)| *ip == local_ip)
            .map(|(name, _, _)| name.clone())?;
        let (bond_iface, bond_dir) = find_bond_dir(&iface)?;
        let slaves: Vec<String> = fs::read_to_string(bond_dir.join("slaves"))
            .ok()?
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if slaves.len() < 2 {
            return None;
        }
        let policy_text = fs::read_to_string(bond_dir.join("xmit_hash_policy")).ok()?;
        let policy_name = policy_text.split_whitespace().next()?.to_string();
        let policy = classify_policy(&policy_name);
        let mut source_scope = match route_local {
            SocketAddr::V6(addr) => addr.scope_id(),
            SocketAddr::V4(_) => 0,
        };
        if source_scope == 0 {
            if let Some((_, _, scope)) = interfaces.iter().find(|(_, ip, _)| *ip == local_ip) {
                source_scope = *scope;
            }
        }
        Some(BondContext {
            iface: bond_iface,
            policy_name,
            policy,
            slaves,
            source: (local_ip, source_scope),
        })
    }

    fn route_local_addr(dst: &SocketAddr) -> Option<SocketAddr> {
        let bind = if dst.is_ipv4() {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
        } else {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
        };
        let socket = UdpSocket::bind(bind).ok()?;
        socket.connect(dst).ok()?;
        socket.local_addr().ok()
    }

    fn net_interfaces() -> Vec<(String, IpAddr, u32)> {
        // SAFETY: `getifaddrs` initializes `list`; the guard frees it. Every
        // non-null entry is read only while the list is alive, and address
        // casts match the family checked before dereferencing.
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return Vec::new();
        }
        let guard = IfAddrsGuard(list);
        let mut out = Vec::new();
        let mut current = guard.0;
        while !current.is_null() {
            // SAFETY: `current` is a valid node in the getifaddrs list.
            let ifa = unsafe { &*current };
            current = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            // SAFETY: both pointers are non-null and owned by the list.
            let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
            match family {
                libc::AF_INET => {
                    // SAFETY: `sa_family` selects the sockaddr_in layout.
                    let addr = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    let ip = Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes());
                    out.push((name, IpAddr::V4(ip), 0));
                }
                libc::AF_INET6 => {
                    // SAFETY: `sa_family` selects the sockaddr_in6 layout.
                    let addr = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                    let ip = Ipv6Addr::from(addr.sin6_addr.s6_addr);
                    out.push((name, IpAddr::V6(ip), addr.sin6_scope_id));
                }
                _ => {}
            }
        }
        drop(guard);
        out
    }

    struct IfAddrsGuard(*mut libc::ifaddrs);

    impl Drop for IfAddrsGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the pointer came from `getifaddrs` and is freed once.
                unsafe { libc::freeifaddrs(self.0) };
            }
        }
    }

    fn find_bond_dir(iface: &str) -> Option<(String, PathBuf)> {
        let mut name = iface.to_string();
        for _ in 0..4 {
            let dir = PathBuf::from(format!("/sys/class/net/{name}/bonding"));
            if dir.join("slaves").exists() {
                return Some((name, dir));
            }
            let master = fs::read_link(format!("/sys/class/net/{name}/master")).ok()?;
            let next = master.file_name()?.to_string_lossy().into_owned();
            if next.is_empty() || next == name {
                break;
            }
            name = next;
        }
        None
    }

    fn classify_policy(policy: &str) -> HashPolicy {
        match policy {
            "layer3+4" | "encap3+4" => HashPolicy::Layer34,
            "layer2+3" | "encap2+3" => HashPolicy::Layer23,
            "layer2" | "layer1" | "vlan+srcmac" => HashPolicy::Layer2Only,
            _ => HashPolicy::Unknown,
        }
    }

    fn supports_source_port_balancing(policy: HashPolicy) -> bool {
        matches!(policy, HashPolicy::Layer34 | HashPolicy::Unknown)
    }

    fn target_counts(count: usize, slaves: usize) -> Vec<usize> {
        let base = count / slaves;
        let remainder = count % slaves;
        (0..slaves)
            .map(|index| base + usize::from(index < remainder))
            .collect()
    }

    fn plan_for_bond(
        ctx: &BondContext,
        dst: SocketAddr,
        count: usize,
        seed: usize,
        probe: impl FnMut(&FlowSpec) -> Option<usize>,
    ) -> Option<Vec<(FlowSpec, usize)>> {
        let specs = CandidateSpecs {
            source: ctx.source,
            dst,
            port_pool: PortPool::new(seed),
        };
        let max_probes = count
            .saturating_mul(8)
            .saturating_add(32)
            .min(MAX_PROBES_LIMIT);
        select_balanced(count, ctx.slaves.len(), max_probes, specs, probe)
    }

    struct CandidateSpecs {
        source: (IpAddr, u32),
        dst: SocketAddr,
        port_pool: PortPool,
    }

    impl Iterator for CandidateSpecs {
        type Item = FlowSpec;

        fn next(&mut self) -> Option<FlowSpec> {
            let port = self.port_pool.next()?;
            let (ip, scope) = self.source;
            Some(FlowSpec {
                src: source_socket_addr(ip, port, scope),
                dst: self.dst,
            })
        }
    }

    struct PortPool {
        start: usize,
        emitted: usize,
    }

    impl PortPool {
        fn new(seed: usize) -> Self {
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.subsec_nanos() as usize)
                .unwrap_or(0);
            let offset = (time
                ^ (std::process::id() as usize).wrapping_mul(0x9e37_79b9)
                ^ seed.wrapping_mul(7919))
                % PORT_POOL_SIZE;
            Self {
                start: offset,
                emitted: 0,
            }
        }

        fn next(&mut self) -> Option<u16> {
            if self.emitted >= PORT_POOL_SIZE {
                return None;
            }
            let index = (self.start + self.emitted) % PORT_POOL_SIZE;
            self.emitted += 1;
            Some(PORT_POOL_START + index as u16)
        }
    }

    fn source_socket_addr(ip: IpAddr, port: u16, scope_id: u32) -> SocketAddr {
        match ip {
            IpAddr::V4(addr) => SocketAddr::V4(SocketAddrV4::new(addr, port)),
            IpAddr::V6(addr) => SocketAddr::V6(SocketAddrV6::new(addr, port, 0, scope_id)),
        }
    }

    fn select_balanced<I>(
        count: usize,
        slave_count: usize,
        max_probes: usize,
        mut specs: I,
        mut probe: impl FnMut(&FlowSpec) -> Option<usize>,
    ) -> Option<Vec<(FlowSpec, usize)>>
    where
        I: Iterator<Item = FlowSpec>,
    {
        if count == 0 || slave_count < 2 {
            return None;
        }
        let targets = target_counts(count, slave_count);
        let mut by_slave: Vec<Vec<FlowSpec>> = vec![Vec::new(); slave_count];
        let mut seen = vec![false; slave_count];
        let mut probes = 0usize;
        while probes < max_probes && (0..slave_count).any(|s| by_slave[s].len() < targets[s]) {
            let Some(spec) = specs.next() else {
                break;
            };
            probes += 1;
            let Some(slave) = probe(&spec) else {
                continue;
            };
            if slave >= slave_count {
                continue;
            }
            seen[slave] = true;
            by_slave[slave].push(spec);
        }
        if seen.iter().filter(|seen| **seen).count() < 2 {
            return None;
        }
        let mut chosen = Vec::with_capacity(count);
        let mut taken = vec![0usize; slave_count];
        let mut assigned = vec![0usize; slave_count];
        for slave in 0..slave_count {
            let take = targets[slave].min(by_slave[slave].len());
            for _ in 0..take {
                chosen.push((by_slave[slave][taken[slave]], slave));
                taken[slave] += 1;
                assigned[slave] += 1;
            }
        }
        while chosen.len() < count {
            let next_slave = (0..slave_count)
                .filter(|slave| taken[*slave] < by_slave[*slave].len())
                .min_by_key(|slave| assigned[*slave]);
            let Some(slave) = next_slave else {
                break;
            };
            chosen.push((by_slave[slave][taken[slave]], slave));
            taken[slave] += 1;
            assigned[slave] += 1;
        }
        if chosen.len() < count {
            return None;
        }
        Some(chosen)
    }

    fn probe_slave(spec: &FlowSpec, slaves: &[String]) -> Option<usize> {
        let socket = UdpSocket::bind(spec.src).ok()?;
        let before = read_slave_tx(slaves)?;
        socket.send_to(PROBE_PAYLOAD, spec.dst).ok()?;
        let deadline = Instant::now() + PROBE_TIMEOUT;
        loop {
            let after = read_slave_tx(slaves)?;
            let mut best_index = 0usize;
            let mut best_delta = 0u64;
            for (index, (before, after)) in before.iter().zip(after.iter()).enumerate() {
                let delta = after.saturating_sub(*before);
                if delta > best_delta {
                    best_delta = delta;
                    best_index = index;
                }
            }
            if best_delta >= PROBE_MIN_TX_BYTES {
                return Some(best_index);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(PROBE_POLL);
        }
    }

    fn read_slave_tx(slaves: &[String]) -> Option<Vec<u64>> {
        let text = fs::read_to_string("/proc/net/dev").ok()?;
        parse_netdev_tx(&text, slaves)
    }

    fn parse_netdev_tx(text: &str, slaves: &[String]) -> Option<Vec<u64>> {
        let mut values = vec![0u64; slaves.len()];
        let mut found = vec![false; slaves.len()];
        for line in text.lines().skip(2) {
            let Some((name, rest)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            let Some(index) = slaves.iter().position(|slave| slave == name) else {
                continue;
            };
            let tx_bytes = rest.split_whitespace().nth(8)?.parse::<u64>().ok()?;
            values[index] = tx_bytes;
            found[index] = true;
        }
        if found.iter().all(|found| *found) {
            Some(values)
        } else {
            None
        }
    }

    fn is_local_port_error(err: &io::Error) -> bool {
        matches!(
            err.raw_os_error(),
            Some(libc::EADDRINUSE) | Some(libc::EADDRNOTAVAIL)
        )
    }

    fn connect_bound(src: SocketAddr, dst: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
        if src.is_ipv4() != dst.is_ipv4() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source and destination address families differ",
            ));
        }
        // SAFETY: the socket is owned by `guard` until `from_raw_fd`
        // consumes it; every early return closes it through the guard.
        let family = if dst.is_ipv4() {
            libc::AF_INET
        } else {
            libc::AF_INET6
        };
        let fd = unsafe {
            libc::socket(
                family,
                libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                libc::IPPROTO_TCP,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let guard = FdGuard(fd);
        let (src_storage, src_len) = sockaddr_storage(src);
        // SAFETY: `src_storage` is a valid sockaddr buffer of `src_len` bytes.
        if unsafe {
            libc::bind(
                guard.0,
                &src_storage as *const libc::sockaddr_storage as *const libc::sockaddr,
                src_len,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let (dst_storage, dst_len) = sockaddr_storage(dst);
        // SAFETY: `dst_storage` is a valid sockaddr buffer of `dst_len` bytes.
        let rc = unsafe {
            libc::connect(
                guard.0,
                &dst_storage as *const libc::sockaddr_storage as *const libc::sockaddr,
                dst_len,
            )
        };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(err);
            }
            wait_connect(guard.0, timeout)?;
        }
        // Clear O_NONBLOCK before handing the fd to std TcpStream.
        // SAFETY: `guard.0` is a valid socket descriptor.
        let flags = unsafe { libc::fcntl(guard.0, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: flags came from F_GETFL above.
        if unsafe { libc::fcntl(guard.0, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = unsafe { TcpStream::from_raw_fd(guard.0) };
        mem::forget(guard);
        Ok(stream)
    }

    fn wait_connect(fd: libc::c_int, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "connection timed out",
                ));
            }
            let timeout_ms = remaining.as_millis().max(1).min(i32::MAX as u128) as i32;
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: `pollfd` points to one valid pollfd entry.
            let rc = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if rc == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "connection timed out",
                ));
            }
            let mut so_error: libc::c_int = 0;
            let mut len = mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: `so_error` and `len` are valid buffers; `fd` is a socket.
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    &mut so_error as *mut libc::c_int as *mut libc::c_void,
                    &mut len,
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            if so_error != 0 {
                return Err(io::Error::from_raw_os_error(so_error));
            }
            return Ok(());
        }
    }

    struct FdGuard(libc::c_int);

    impl Drop for FdGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an owned socket descriptor.
            unsafe { libc::close(self.0) };
        }
    }

    fn sockaddr_storage(addr: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
        // SAFETY: all-zero is a valid initial value for sockaddr_storage, and
        // the typed write initializes the active family member.
        let mut storage: libc::sockaddr_storage = unsafe { mem::zeroed() };
        let len = match addr {
            SocketAddr::V4(addr) => {
                let sin = libc::sockaddr_in {
                    sin_family: libc::AF_INET as libc::sa_family_t,
                    sin_port: addr.port().to_be(),
                    sin_addr: libc::in_addr {
                        s_addr: u32::from_ne_bytes(addr.ip().octets()),
                    },
                    sin_zero: [0; 8],
                };
                // SAFETY: `storage` has sufficient size and alignment for
                // sockaddr_in.
                unsafe {
                    std::ptr::write(
                        &mut storage as *mut libc::sockaddr_storage as *mut libc::sockaddr_in,
                        sin,
                    );
                }
                mem::size_of::<libc::sockaddr_in>() as libc::socklen_t
            }
            SocketAddr::V6(addr) => {
                let sin6 = libc::sockaddr_in6 {
                    sin6_family: libc::AF_INET6 as libc::sa_family_t,
                    sin6_port: addr.port().to_be(),
                    sin6_flowinfo: addr.flowinfo(),
                    sin6_addr: libc::in6_addr {
                        s6_addr: addr.ip().octets(),
                    },
                    sin6_scope_id: addr.scope_id(),
                };
                // SAFETY: `storage` has sufficient size and alignment for
                // sockaddr_in6.
                unsafe {
                    std::ptr::write(
                        &mut storage as *mut libc::sockaddr_storage as *mut libc::sockaddr_in6,
                        sin6,
                    );
                }
                mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t
            }
        };
        (storage, len)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::net::TcpListener;

        fn test_spec(port: u16) -> FlowSpec {
            FlowSpec {
                src: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                dst: SocketAddr::from((Ipv4Addr::LOCALHOST, 41_860)),
            }
        }

        fn test_bond_context(policy: HashPolicy, slaves: &[&str]) -> BondContext {
            BondContext {
                iface: "bond-test0".to_string(),
                policy_name: "layer3+4".to_string(),
                policy,
                slaves: slaves.iter().map(|slave| (*slave).to_string()).collect(),
                source: (IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            }
        }

        #[test]
        fn classifies_bond_hash_policies() {
            assert_eq!(classify_policy("layer3+4"), HashPolicy::Layer34);
            assert_eq!(classify_policy("encap3+4"), HashPolicy::Layer34);
            assert_eq!(classify_policy("layer2+3"), HashPolicy::Layer23);
            assert_eq!(classify_policy("encap2+3"), HashPolicy::Layer23);
            assert_eq!(classify_policy("layer2"), HashPolicy::Layer2Only);
            assert_eq!(classify_policy("layer1"), HashPolicy::Layer2Only);
            assert_eq!(classify_policy("vlan+srcmac"), HashPolicy::Layer2Only);
            assert_eq!(classify_policy("future-policy"), HashPolicy::Unknown);
        }

        #[test]
        fn supports_source_port_balancing_only_for_relevant_policies() {
            assert!(supports_source_port_balancing(HashPolicy::Layer34));
            assert!(!supports_source_port_balancing(HashPolicy::Layer23));
            assert!(!supports_source_port_balancing(HashPolicy::Layer2Only));
            assert!(supports_source_port_balancing(HashPolicy::Unknown));
        }

        #[test]
        fn computes_even_target_counts() {
            assert_eq!(target_counts(8, 2), vec![4, 4]);
            assert_eq!(target_counts(5, 2), vec![3, 2]);
            assert_eq!(target_counts(2, 4), vec![1, 1, 0, 0]);
            assert_eq!(target_counts(3, 2), vec![2, 1]);
        }

        #[test]
        fn parses_slave_tx_counters_from_proc_net_dev() {
            let text = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
enp65s0f0np0: 100 1 0 0 0 0 0 0 500 2 0 0 0 0 0 0
enp65s0f1np1: 200 1 0 0 0 0 0 0 700 3 0 0 0 0 0 0
";
            let slaves = vec!["enp65s0f0np0".to_string(), "enp65s0f1np1".to_string()];
            assert_eq!(parse_netdev_tx(text, &slaves), Some(vec![500, 700]));
            assert_eq!(parse_netdev_tx(text, &["missing".to_string()]), None);
        }

        #[test]
        fn balances_connections_across_slaves() {
            let specs: Vec<FlowSpec> = (0..64).map(|i| test_spec(20_000 + i)).collect();
            let chosen = select_balanced(8, 2, 64, specs.into_iter(), |spec| {
                Some(spec.src.port() as usize % 2)
            })
            .expect("balanced plan");
            assert_eq!(chosen.len(), 8);
            let counts = [
                chosen.iter().filter(|(_, slave)| *slave == 0).count(),
                chosen.iter().filter(|(_, slave)| *slave == 1).count(),
            ];
            assert_eq!(counts, [4, 4]);
            let mut ports: Vec<u16> = chosen.iter().map(|(spec, _)| spec.src.port()).collect();
            ports.sort_unstable();
            ports.dedup();
            assert_eq!(ports.len(), 8);
            for (spec, slave) in &chosen {
                assert_eq!(spec.src.port() as usize % 2, *slave);
            }
        }

        #[test]
        fn balances_odd_connection_count() {
            let specs: Vec<FlowSpec> = (0..32).map(|i| test_spec(20_000 + i)).collect();
            let chosen = select_balanced(5, 2, 32, specs.into_iter(), |spec| {
                Some(spec.src.port() as usize % 2)
            })
            .expect("balanced plan");
            assert_eq!(chosen.iter().filter(|(_, slave)| *slave == 0).count(), 3);
            assert_eq!(chosen.iter().filter(|(_, slave)| *slave == 1).count(), 2);
        }

        #[test]
        fn skips_unavailable_probe_candidates() {
            let specs: Vec<FlowSpec> = (0..32).map(|i| test_spec(20_000 + i)).collect();
            let chosen = select_balanced(4, 2, 32, specs.into_iter(), |spec| {
                if spec.src.port() % 4 == 0 {
                    None
                } else {
                    Some((spec.src.port() as usize / 2) % 2)
                }
            })
            .expect("balanced plan");
            assert_eq!(chosen.len(), 4);
            assert!(chosen.iter().all(|(spec, _)| spec.src.port() % 4 != 0));
        }

        #[test]
        fn returns_none_without_slave_variation() {
            let specs: Vec<FlowSpec> = (0..32).map(|i| test_spec(20_000 + i)).collect();
            assert!(select_balanced(4, 2, 32, specs.into_iter(), |_| Some(0)).is_none());
        }

        #[test]
        fn uses_least_loaded_slave_when_one_slave_is_limited() {
            let specs: Vec<FlowSpec> = (0..32).map(|i| test_spec(20_000 + i)).collect();
            let chosen = select_balanced(4, 2, 16, specs.into_iter(), |spec| {
                if spec.src.port() == 20_003 {
                    Some(1)
                } else {
                    Some(0)
                }
            })
            .expect("partially balanced plan");
            assert_eq!(chosen.iter().filter(|(_, slave)| *slave == 0).count(), 3);
            assert_eq!(chosen.iter().filter(|(_, slave)| *slave == 1).count(), 1);
        }

        #[test]
        fn source_port_pool_stays_unique_and_in_range() {
            let mut pool = PortPool::new(0);
            let ports: Vec<u16> = (0..64).filter_map(|_| pool.next()).collect();
            assert_eq!(ports.len(), 64);
            let mut unique = ports.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), 64);
            assert!(ports.iter().all(|port| *port >= 20_000 && *port < 30_000));
        }

        #[test]
        fn single_connection_skips_bond_detection() {
            let dst = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
            let mut detected = false;
            let result = connect_with_env(
                &[dst],
                1,
                Duration::from_millis(100),
                |_| {
                    detected = true;
                    Some(test_bond_context(
                        HashPolicy::Layer34,
                        &["slave0", "slave1"],
                    ))
                },
                |_, _| Some(0),
            );
            assert!(result.is_none());
            assert!(!detected);
        }

        #[test]
        fn no_bond_falls_back_without_probing() {
            let dst = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
            let mut probes = 0;
            let result = connect_with_env(
                &[dst],
                2,
                Duration::from_millis(100),
                |_| None,
                |_, _| {
                    probes += 1;
                    None
                },
            );
            assert!(result.is_none());
            assert_eq!(probes, 0);
        }

        #[test]
        fn loopback_without_bond_is_not_balanced() {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let address = listener.local_addr().unwrap();
            assert!(connect(&[address], 2, Duration::from_millis(100)).is_none());
        }

        #[test]
        fn unsupported_bond_policies_fall_back_without_probing() {
            let dst = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
            for policy in [HashPolicy::Layer23, HashPolicy::Layer2Only] {
                let mut probes = 0;
                let result = connect_with_env(
                    &[dst],
                    2,
                    Duration::from_millis(100),
                    |_| Some(test_bond_context(policy, &["slave0", "slave1"])),
                    |_, _| {
                        probes += 1;
                        Some(0)
                    },
                );
                assert!(result.is_none(), "{policy:?}");
                assert_eq!(probes, 0, "{policy:?}");
            }
        }

        #[test]
        fn probe_failure_falls_back_to_default_connector() {
            let dst = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
            let mut probes = 0;
            let result = connect_with_env(
                &[dst],
                2,
                Duration::from_millis(100),
                |_| {
                    Some(test_bond_context(
                        HashPolicy::Layer34,
                        &["slave0", "slave1"],
                    ))
                },
                |_, _| {
                    probes += 1;
                    None
                },
            );
            assert!(result.is_none());
            assert!(probes > 0);
        }

        #[test]
        fn probe_without_slave_variation_falls_back_to_default_connector() {
            let dst = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
            let result = connect_with_env(
                &[dst],
                2,
                Duration::from_millis(100),
                |_| {
                    Some(test_bond_context(
                        HashPolicy::Layer34,
                        &["slave0", "slave1"],
                    ))
                },
                |_, _| Some(0),
            );
            assert!(result.is_none());
        }

        #[test]
        fn occupied_source_port_falls_back_to_ephemeral_connection() {
            let target = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let target_addr = target.local_addr().unwrap();
            let occupied = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let occupied_port = occupied.local_addr().unwrap().port();
            let accept = thread::spawn(move || target.accept().unwrap());
            let spec = FlowSpec {
                src: SocketAddr::from((Ipv4Addr::LOCALHOST, occupied_port)),
                dst: target_addr,
            };
            let stream = connect_planned_stream(&spec, Duration::from_millis(500))
                .expect("ephemeral fallback connection");
            let local = stream.local_addr().unwrap();
            assert_eq!(local.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
            assert_ne!(local.port(), occupied_port);
            let (accepted, _) = accept.join().unwrap();
            assert_eq!(accepted.peer_addr().unwrap().port(), local.port());
            drop(occupied);
        }

        #[test]
        fn balanced_plan_connects_requested_stream_count() {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let accept = thread::spawn(move || {
                let mut accepted = Vec::new();
                for _ in 0..4 {
                    accepted.push(listener.accept().unwrap().0);
                }
                accepted
            });
            let result = connect_with_env(
                &[address],
                4,
                Duration::from_millis(500),
                |_| {
                    Some(test_bond_context(
                        HashPolicy::Layer34,
                        &["slave0", "slave1"],
                    ))
                },
                |_, spec| Some(spec.src.port() as usize % 2),
            );
            let Some(Outcome::Connected(streams)) = result else {
                panic!("expected balanced connections");
            };
            assert_eq!(streams.len(), 4);
            let accepted = accept.join().unwrap();
            assert_eq!(accepted.len(), 4);
            let mut ports: Vec<u16> = streams
                .iter()
                .map(|stream| stream.local_addr().unwrap().port())
                .collect();
            ports.sort_unstable();
            ports.dedup();
            assert_eq!(ports.len(), 4);
        }

        #[test]
        fn balanced_connect_failure_returns_failed_outcome() {
            let closed = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let closed_address = closed.local_addr().unwrap();
            drop(closed);
            let result = connect_with_env(
                &[closed_address],
                2,
                Duration::from_millis(500),
                |_| {
                    Some(test_bond_context(
                        HashPolicy::Layer34,
                        &["slave0", "slave1"],
                    ))
                },
                |_, spec| Some(spec.src.port() as usize % 2),
            );
            match result {
                Some(Outcome::Failed { established, .. }) => assert_eq!(established, 0),
                Some(Outcome::Connected(_)) => panic!("expected failed outcome"),
                None => panic!("balanced attempt must not fall back to default connector"),
            }
        }
    }
}
