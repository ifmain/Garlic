use std::{
    io, mem,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};

pub(super) fn path_key(path: &str) -> String {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    path.replace('/', "\\").to_lowercase()
}

fn rows<T: Copy>(read: impl Fn(*mut core::ffi::c_void, &mut u32) -> u32) -> io::Result<Vec<T>> {
    let mut size = 0;
    let first = read(core::ptr::null_mut(), &mut size);
    if first != ERROR_INSUFFICIENT_BUFFER && first != 0 {
        return Err(io::Error::from_raw_os_error(first as i32));
    }
    for _ in 0..4 {
        if size > 16 * 1024 * 1024 {
            return Err(io::Error::other("Windows socket owner table exceeds limit"));
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4).max(1)];
        let result = read(data.as_mut_ptr().cast(), &mut size);
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        let count = data[0] as usize;
        if count > (data.len() * 4 - 4) / mem::size_of::<T>() {
            return Err(io::Error::other(
                "Windows returned an invalid socket owner table",
            ));
        }
        // The API returns a DWORD count followed by fixed-size C-layout rows.
        let ptr = data.as_ptr().wrapping_add(1).cast::<T>();
        return Ok((0..count)
            .map(|i| unsafe { ptr.add(i).read_unaligned() })
            .collect());
    }
    Err(io::Error::other(
        "Windows socket owner table changed repeatedly",
    ))
}

fn port(network: u32) -> u16 {
    u16::from_be(network as u16)
}

fn v4(address: u32, network_port: u32) -> SocketAddr {
    (Ipv4Addr::from(address.to_ne_bytes()), port(network_port)).into()
}

fn v6(address: [u8; 16], network_port: u32) -> SocketAddr {
    (Ipv6Addr::from(address), port(network_port)).into()
}

fn unique_pid(candidates: impl Iterator<Item = u32>) -> Option<u32> {
    let mut candidates = candidates.filter(|&pid| pid != 0);
    let pid = candidates.next()?;
    candidates.all(|other| other == pid).then_some(pid)
}

fn fits_udp(socket: SocketAddr, local: SocketAddr) -> bool {
    socket.port() == local.port() && (socket.ip().is_unspecified() || socket.ip() == local.ip())
}

pub(super) fn owner(local: SocketAddr, remote: SocketAddr, udp: bool) -> io::Result<Option<u32>> {
    let local = SocketAddr::new(local.ip().to_canonical(), local.port());
    let remote = SocketAddr::new(remote.ip().to_canonical(), remote.port());
    let family = if local.is_ipv4() { AF_INET } else { AF_INET6 } as u32;
    let tcp = |p, n: &mut u32| unsafe {
        GetExtendedTcpTable(p, n, 0, family, TCP_TABLE_OWNER_PID_ALL, 0)
    };
    let datagram =
        |p, n: &mut u32| unsafe { GetExtendedUdpTable(p, n, 0, family, UDP_TABLE_OWNER_PID, 0) };
    Ok(match (local.ip(), udp) {
        (IpAddr::V4(_), false) => unique_pid(
            rows::<MIB_TCPROW_OWNER_PID>(tcp)?
                .into_iter()
                .filter(|r| {
                    v4(r.dwLocalAddr, r.dwLocalPort) == local
                        && v4(r.dwRemoteAddr, r.dwRemotePort) == remote
                })
                .map(|r| r.dwOwningPid),
        ),
        (IpAddr::V6(_), false) => unique_pid(
            rows::<MIB_TCP6ROW_OWNER_PID>(tcp)?
                .into_iter()
                .filter(|r| {
                    v6(r.ucLocalAddr, r.dwLocalPort) == local
                        && v6(r.ucRemoteAddr, r.dwRemotePort) == remote
                })
                .map(|r| r.dwOwningPid),
        ),
        (IpAddr::V4(_), true) => unique_pid(
            rows::<MIB_UDPROW_OWNER_PID>(datagram)?
                .into_iter()
                .filter(|r| fits_udp(v4(r.dwLocalAddr, r.dwLocalPort), local))
                .map(|r| r.dwOwningPid),
        ),
        (IpAddr::V6(_), true) => unique_pid(
            rows::<MIB_UDP6ROW_OWNER_PID>(datagram)?
                .into_iter()
                .filter(|r| fits_udp(v6(r.ucLocalAddr, r.dwLocalPort), local))
                .map(|r| r.dwOwningPid),
        ),
    })
}

pub(super) fn probe() -> io::Result<()> {
    for addr in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let local = SocketAddr::new(addr, 0);
        owner(local, local, false)?;
        owner(local, local, true)?;
    }
    Ok(())
}

pub(super) fn executable(pid: u32) -> io::Result<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut path = vec![0u16; 32_768];
    let mut size = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut size) };
    let error = io::Error::last_os_error();
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return Err(error);
    }
    Ok(String::from_utf16_lossy(&path[..size as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_local_tcp_and_udp_to_the_real_process() {
        use std::net::{TcpListener, TcpStream, UdpSocket};
        let listening = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = listening.local_addr().unwrap();
        let client = TcpStream::connect(server).unwrap();
        let (_other, _) = listening.accept().unwrap();
        assert_eq!(
            owner(client.local_addr().unwrap(), server, false).unwrap(),
            Some(std::process::id())
        );
        let udp = UdpSocket::bind("0.0.0.0:0").unwrap();
        let local = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), udp.local_addr().unwrap().port());
        assert_eq!(
            owner(local, server, true).unwrap(),
            Some(std::process::id())
        );
        assert_eq!(
            path_key(&executable(std::process::id()).unwrap()),
            path_key(std::env::current_exe().unwrap().to_str().unwrap())
        );
    }
}
