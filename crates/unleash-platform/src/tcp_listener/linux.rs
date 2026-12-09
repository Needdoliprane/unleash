// SPDX-License-Identifier: Apache-2.0
//! Read-only Linux `/proc` inspection for owned loopback TCP listeners and connections.
//!
//! Zero `unsafe` code: reads `/proc/net/tcp`, `/proc/net/tcp6`, `/proc/<pid>/fd`,
//! and inspects live socket endpoints via `rustix`.

#[cfg(target_os = "linux")]
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, BorrowedFd};
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(not(target_os = "linux"))]
use super::TcpListenerError;
#[cfg(target_os = "linux")]
use super::{
    OsProcessIdentity, TcpConnectionObservation, TcpListenerError, TcpListenerObservation,
    verify_owned_tcp_listener,
};
#[cfg(target_os = "linux")]
use crate::{PlatformError, effective_uid, inspect_process_identity};

#[cfg(target_os = "linux")]
const TCP_ESTABLISHED: u8 = 0x01;
#[cfg(target_os = "linux")]
const TCP_LISTEN: u8 = 0x0A;
#[cfg(target_os = "linux")]
const MAX_ATTEMPTS: usize = 3;
#[cfg(target_os = "linux")]
const INSPECTION_BUDGET: Duration = Duration::from_secs(1);
#[cfg(target_os = "linux")]
const MAX_FD_COUNT: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ProcNetTcpEntry {
    pub(super) local: SocketAddr,
    pub(super) remote: SocketAddr,
    pub(super) state: u8,
    pub(super) uid: u32,
    pub(super) inode: u64,
}

#[cfg(target_os = "linux")]
pub(super) fn observe(
    expected: &OsProcessIdentity,
    endpoint: SocketAddr,
) -> Result<TcpListenerObservation, TcpListenerError> {
    let deadline = Instant::now() + INSPECTION_BUDGET;
    for _ in 0..MAX_ATTEMPTS {
        verify_identity(expected)?;
        let first_fds = match socket_fds(expected.pid, deadline) {
            Ok(fds) => fds,
            Err(TcpListenerError::IncompleteDescriptorList) => continue,
            Err(err) => return Err(err),
        };
        let first_matches = listener_candidates(&first_fds, endpoint)?;
        let last_fds = match socket_fds(expected.pid, deadline) {
            Ok(fds) => fds,
            Err(TcpListenerError::IncompleteDescriptorList) => continue,
            Err(err) => return Err(err),
        };
        if first_fds != last_fds {
            continue;
        }
        let last_matches = listener_candidates(&last_fds, endpoint)?;
        verify_identity(expected)?;
        if first_matches != last_matches {
            continue;
        }
        if Instant::now() >= deadline {
            return Err(TcpListenerError::Unavailable);
        }
        let inode = select_single_inode(&first_matches)?;
        return Ok(TcpListenerObservation {
            process: expected.clone(),
            endpoint,
            generation: inode,
            socket_handle: inode,
        });
    }
    Err(TcpListenerError::IncompleteDescriptorList)
}

#[cfg(target_os = "linux")]
pub(super) fn observe_loopback_owner(
    endpoint: SocketAddr,
) -> Result<OsProcessIdentity, TcpListenerError> {
    let entries = read_tcp_table(endpoint.is_ipv6())?;
    let mut listeners = entries
        .into_iter()
        .filter(|entry| entry.state == TCP_LISTEN && entry.local == endpoint && entry.inode != 0);
    let Some(first) = listeners.next() else {
        return Err(TcpListenerError::ListenerNotFound);
    };
    if listeners.any(|entry| entry.inode != first.inode) {
        return Err(TcpListenerError::AmbiguousListener);
    }
    let my_uid = effective_uid();
    if first.uid != my_uid {
        return Err(TcpListenerError::AccessDenied);
    }

    let deadline = Instant::now() + INSPECTION_BUDGET;
    let proc_entries = fs::read_dir("/proc").map_err(|err| map_proc_io_error(&err))?;
    let mut matching_pids = Vec::new();
    for dir_entry in proc_entries {
        if Instant::now() >= deadline {
            return Err(TcpListenerError::Unavailable);
        }
        let Ok(entry) = dir_entry else {
            continue;
        };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
            .filter(|pid| *pid > 0)
        else {
            continue;
        };
        let Ok(meta) = fs::metadata(entry.path()) else {
            continue;
        };
        if meta.uid() != my_uid {
            continue;
        }
        let mut matched_fds = None;
        for _ in 0..MAX_ATTEMPTS {
            match socket_fds(pid, deadline) {
                Ok(fds) => {
                    matched_fds = Some(fds);
                    break;
                }
                Err(TcpListenerError::IncompleteDescriptorList) => {}
                Err(TcpListenerError::IdentityChanged | TcpListenerError::AccessDenied) => {
                    // Process exited or non-dumpable same-UID sibling PID
                    // (e.g. ssh-agent) denied /proc/<pid>/fd; keep fail-closed check on matched PID.
                    break;
                }
                Err(err) => return Err(err),
            }
        }
        if let Some(fds) = matched_fds
            && fds.iter().any(|(_, inode)| *inode == first.inode)
        {
            matching_pids.push(pid);
        }
    }

    let mut pid_iter = matching_pids.into_iter();
    let Some(pid) = pid_iter.next() else {
        return Err(TcpListenerError::ListenerNotFound);
    };
    if pid_iter.next().is_some() {
        return Err(TcpListenerError::AmbiguousListener);
    }

    let identity = match inspect_process_identity(pid) {
        Ok(id) if id.owner_uid == my_uid => id,
        Ok(_) | Err(PlatformError::PermissionDenied { .. }) => {
            return Err(TcpListenerError::AccessDenied);
        }
        Err(PlatformError::ProcessNotFound { .. }) => {
            return Err(TcpListenerError::ListenerNotFound);
        }
        Err(_) => return Err(TcpListenerError::Unavailable),
    };
    let observation = observe(&identity, endpoint)?;
    Ok(observation.process_identity().clone())
}

#[cfg(target_os = "linux")]
pub(super) fn observe_connection(
    expected: &OsProcessIdentity,
    listener: &TcpListenerObservation,
    client: BorrowedFd<'_>,
) -> Result<TcpConnectionObservation, TcpListenerError> {
    if expected != &listener.process {
        return Err(TcpListenerError::IdentityChanged);
    }
    let deadline = Instant::now() + INSPECTION_BUDGET;
    verify_owned_tcp_listener(listener)?;
    let client_socket = inspect_client_socket(client, listener.endpoint)?;
    let accepted_inode =
        stable_accepted_connection(expected, client_socket.local, client_socket.peer, deadline)?;
    verify_owned_tcp_listener(listener)?;
    if inspect_client_socket(client, listener.endpoint)? != client_socket {
        return Err(TcpListenerError::ConnectionChanged);
    }
    verify_identity(expected)?;
    if Instant::now() >= deadline {
        return Err(TcpListenerError::Unavailable);
    }
    Ok(TcpConnectionObservation {
        listener: listener.clone(),
        client_local: client_socket.local,
        client_peer: client_socket.peer,
        client_generation: client_socket.inode,
        client_handle: client_socket.inode,
        server_generation: accepted_inode,
        server_handle: accepted_inode,
    })
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClientSocketInfo {
    local: SocketAddr,
    peer: SocketAddr,
    inode: u64,
}

#[cfg(target_os = "linux")]
fn inspect_client_socket(
    client: BorrowedFd<'_>,
    expected_peer: SocketAddr,
) -> Result<ClientSocketInfo, TcpListenerError> {
    let local = rustix::net::getsockname(client).map_err(|err| map_errno(err.raw_os_error()))?;
    let local = SocketAddr::try_from(local).map_err(|_| TcpListenerError::ConnectionMismatch)?;
    let peer = rustix::net::getpeername(client)
        .map_err(|err| map_errno(err.raw_os_error()))?
        .ok_or(TcpListenerError::ConnectionMismatch)?;
    let peer = SocketAddr::try_from(peer).map_err(|_| TcpListenerError::ConnectionMismatch)?;
    if !loopback_endpoint(local)
        || !loopback_endpoint(peer)
        || local.is_ipv4() != peer.is_ipv4()
        || peer != expected_peer
    {
        return Err(TcpListenerError::ConnectionMismatch);
    }

    let raw_fd = client.as_raw_fd();
    let link = fs::read_link(format!("/proc/self/fd/{raw_fd}"))
        .map_err(|_| TcpListenerError::ConnectionMismatch)?;
    let inode = parse_socket_inode(&link).ok_or(TcpListenerError::ConnectionMismatch)?;
    let table = read_tcp_table(local.is_ipv6())?;
    let matched = table.into_iter().any(|entry| {
        entry.state == TCP_ESTABLISHED
            && entry.inode == inode
            && entry.local == local
            && entry.remote == peer
    });
    if !matched {
        return Err(TcpListenerError::ConnectionMismatch);
    }
    Ok(ClientSocketInfo { local, peer, inode })
}

#[cfg(target_os = "linux")]
fn stable_accepted_connection(
    expected: &OsProcessIdentity,
    client_local: SocketAddr,
    client_peer: SocketAddr,
    deadline: Instant,
) -> Result<u64, TcpListenerError> {
    for _ in 0..MAX_ATTEMPTS {
        verify_identity(expected)?;
        let first_fds = match socket_fds(expected.pid, deadline) {
            Ok(fds) => fds,
            Err(TcpListenerError::IncompleteDescriptorList) => continue,
            Err(err) => return Err(err),
        };
        let first = accepted_connection_inodes(&first_fds, client_local, client_peer)?;
        let last_fds = match socket_fds(expected.pid, deadline) {
            Ok(fds) => fds,
            Err(TcpListenerError::IncompleteDescriptorList) => continue,
            Err(err) => return Err(err),
        };
        if first_fds != last_fds {
            continue;
        }
        let last = accepted_connection_inodes(&last_fds, client_local, client_peer)?;
        verify_identity(expected)?;
        if first != last {
            continue;
        }
        let Some(&selected) = first.first() else {
            return Err(TcpListenerError::ConnectionNotFound);
        };
        if first.iter().any(|inode| *inode != selected) {
            return Err(TcpListenerError::AmbiguousConnection);
        }
        return Ok(selected);
    }
    Err(TcpListenerError::IncompleteDescriptorList)
}

#[cfg(target_os = "linux")]
fn accepted_connection_inodes(
    process_fds: &[(i32, u64)],
    client_local: SocketAddr,
    client_peer: SocketAddr,
) -> Result<Vec<u64>, TcpListenerError> {
    let entries = read_tcp_table(client_peer.is_ipv6())?;
    let mut matching_table_inodes = Vec::new();
    for entry in entries {
        if entry.state == TCP_ESTABLISHED
            && entry.inode != 0
            && entry.local == client_peer
            && entry.remote == client_local
            && !matching_table_inodes.contains(&entry.inode)
        {
            matching_table_inodes.push(entry.inode);
        }
    }
    if matching_table_inodes.len() > 1 {
        return Err(TcpListenerError::AmbiguousConnection);
    }
    let Some(&server_inode) = matching_table_inodes.first() else {
        return Ok(Vec::new());
    };
    Ok(process_fds
        .iter()
        .filter_map(|&(_, inode)| (inode == server_inode).then_some(inode))
        .collect())
}

#[cfg(target_os = "linux")]
fn listener_candidates(
    process_fds: &[(i32, u64)],
    endpoint: SocketAddr,
) -> Result<Vec<u64>, TcpListenerError> {
    let entries = read_tcp_table(endpoint.is_ipv6())?;
    let mut table_inodes = Vec::new();
    for entry in entries {
        if entry.state == TCP_LISTEN
            && entry.inode != 0
            && entry.local == endpoint
            && !table_inodes.contains(&entry.inode)
        {
            table_inodes.push(entry.inode);
        }
    }
    if table_inodes.len() > 1 {
        return Err(TcpListenerError::AmbiguousListener);
    }
    let Some(&listener_inode) = table_inodes.first() else {
        return Ok(Vec::new());
    };
    Ok(process_fds
        .iter()
        .filter_map(|&(_, inode)| (inode == listener_inode).then_some(inode))
        .collect())
}

#[cfg(target_os = "linux")]
fn select_single_inode(candidates: &[u64]) -> Result<u64, TcpListenerError> {
    let Some(&selected) = candidates.first() else {
        return Err(TcpListenerError::ListenerNotFound);
    };
    if candidates.iter().any(|inode| *inode != selected) {
        return Err(TcpListenerError::AmbiguousListener);
    }
    Ok(selected)
}

#[cfg(target_os = "linux")]
fn verify_identity(expected: &OsProcessIdentity) -> Result<(), TcpListenerError> {
    match inspect_process_identity(expected.pid) {
        Ok(actual) if actual == *expected => Ok(()),
        Ok(_) | Err(PlatformError::ProcessNotFound { .. }) => {
            Err(TcpListenerError::IdentityChanged)
        }
        Err(PlatformError::PermissionDenied { .. }) => Err(TcpListenerError::AccessDenied),
        Err(_) => Err(TcpListenerError::Unavailable),
    }
}

#[cfg(target_os = "linux")]
fn socket_fds(pid: u32, deadline: Instant) -> Result<Vec<(i32, u64)>, TcpListenerError> {
    let fd_dir = format!("/proc/{pid}/fd");
    let entries = fs::read_dir(&fd_dir).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => TcpListenerError::IdentityChanged,
        std::io::ErrorKind::PermissionDenied => TcpListenerError::AccessDenied,
        _ => TcpListenerError::Unavailable,
    })?;
    let mut map = BTreeMap::new();
    for entry in entries {
        if Instant::now() >= deadline {
            return Err(TcpListenerError::Unavailable);
        }
        let Ok(entry) = entry else {
            return Err(TcpListenerError::IncompleteDescriptorList);
        };
        if map.len() >= MAX_FD_COUNT {
            return Err(TcpListenerError::IncompleteDescriptorList);
        }
        let Some(fd_num) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|fd| *fd >= 0)
        else {
            continue;
        };
        let link = match fs::read_link(entry.path()) {
            Ok(target) => target,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(TcpListenerError::IncompleteDescriptorList);
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(TcpListenerError::AccessDenied);
            }
            Err(_) => return Err(TcpListenerError::Unavailable),
        };
        if let Some(inode) = parse_socket_inode(&link) {
            map.insert(fd_num, inode);
        }
    }
    Ok(map.into_iter().collect())
}

#[cfg(target_os = "linux")]
fn parse_socket_inode(path: &std::path::Path) -> Option<u64> {
    let text = path.to_str()?;
    let rest = text.strip_prefix("socket:[")?.strip_suffix(']')?;
    rest.parse::<u64>().ok().filter(|ino| *ino > 0)
}

#[cfg(target_os = "linux")]
fn read_tcp_table(is_v6: bool) -> Result<Vec<ProcNetTcpEntry>, TcpListenerError> {
    let path = if is_v6 {
        "/proc/net/tcp6"
    } else {
        "/proc/net/tcp"
    };
    let content = fs::read_to_string(path).map_err(|err| map_proc_io_error(&err))?;
    parse_proc_net_tcp(&content, is_v6)
}

pub(super) fn parse_proc_net_tcp(
    content: &str,
    is_v6: bool,
) -> Result<Vec<ProcNetTcpEntry>, TcpListenerError> {
    let mut entries = Vec::new();
    for (line_idx, raw_line) in content.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || (line_idx == 0 && trimmed.contains("local_address")) {
            continue;
        }
        let mut cols = trimmed.split_ascii_whitespace();
        let _slot = cols.next();
        let Some(local_hex) = cols.next() else {
            continue;
        };
        let Some(remote_hex) = cols.next() else {
            continue;
        };
        let Some(state_hex) = cols.next() else {
            continue;
        };
        let _tx_rx = cols.next();
        let _tr_tm = cols.next();
        let _retrnsmt = cols.next();
        let Some(uid_str) = cols.next() else {
            continue;
        };
        let _timeout = cols.next();
        let Some(inode_str) = cols.next() else {
            continue;
        };
        let local = parse_proc_socket_addr(local_hex, is_v6)?;
        let remote = parse_proc_socket_addr(remote_hex, is_v6)?;
        let state = u8::from_str_radix(state_hex, 16).map_err(|_| TcpListenerError::AbiMismatch)?;
        let uid = uid_str
            .parse::<u32>()
            .map_err(|_| TcpListenerError::AbiMismatch)?;
        let inode = inode_str
            .parse::<u64>()
            .map_err(|_| TcpListenerError::AbiMismatch)?;
        entries.push(ProcNetTcpEntry {
            local,
            remote,
            state,
            uid,
            inode,
        });
    }
    Ok(entries)
}

fn parse_proc_socket_addr(
    hex_addr_port: &str,
    is_v6: bool,
) -> Result<SocketAddr, TcpListenerError> {
    let (addr_hex, port_hex) = hex_addr_port
        .split_once(':')
        .ok_or(TcpListenerError::AbiMismatch)?;
    let port = u16::from_str_radix(port_hex, 16).map_err(|_| TcpListenerError::AbiMismatch)?;
    if !is_v6 {
        if addr_hex.len() != 8 {
            return Err(TcpListenerError::AbiMismatch);
        }
        let word = u32::from_str_radix(addr_hex, 16).map_err(|_| TcpListenerError::AbiMismatch)?;
        return Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::from(word.to_ne_bytes())),
            port,
        ));
    }
    if addr_hex.len() != 32 {
        return Err(TcpListenerError::AbiMismatch);
    }
    let mut octets = [0_u8; 16];
    for (idx, chunk_dest) in octets.chunks_exact_mut(4).enumerate() {
        let start = idx * 8;
        let hex_word = addr_hex
            .get(start..start + 8)
            .ok_or(TcpListenerError::AbiMismatch)?;
        let word = u32::from_str_radix(hex_word, 16).map_err(|_| TcpListenerError::AbiMismatch)?;
        chunk_dest.copy_from_slice(&word.to_ne_bytes());
    }
    Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
}

#[cfg(target_os = "linux")]
fn loopback_endpoint(endpoint: SocketAddr) -> bool {
    endpoint.ip().is_loopback()
        && endpoint.port() != 0
        && !matches!(endpoint, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
}

#[cfg(target_os = "linux")]
fn map_proc_io_error(err: &std::io::Error) -> TcpListenerError {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => TcpListenerError::AccessDenied,
        _ => TcpListenerError::Unavailable,
    }
}

#[cfg(target_os = "linux")]
fn map_errno(errno: i32) -> TcpListenerError {
    match errno {
        libc::EPERM | libc::EACCES => TcpListenerError::AccessDenied,
        libc::ESRCH => TcpListenerError::IdentityChanged,
        libc::EBADF | libc::ENOTSOCK => TcpListenerError::ConnectionMismatch,
        _ => TcpListenerError::Unavailable,
    }
}
