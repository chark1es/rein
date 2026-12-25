//! Listening ports and the process table on Windows (ADR-158).
//!
//! `GetExtendedTcpTable` lists every listening socket with its owning pid,
//! for IPv4 and IPv6; a Toolhelp snapshot gives each process's parent.
//! Neither starts a process, so a scan costs a few milliseconds.

#![cfg_attr(not(windows), allow(dead_code))]

use super::scan::{Bind, Listening};

/// What an IPv4 address (in network order) is bound to, when a tunnel can
/// reach it on loopback: only `127.0.0.1` counts, because another
/// `127.x.x.x` is not where the tunnel dials.
pub(crate) fn classify_v4(address: [u8; 4]) -> Option<Bind> {
    match address {
        [0, 0, 0, 0] => Some(Bind::Any4),
        [127, 0, 0, 1] => Some(Bind::Loopback4),
        _ => None,
    }
}

/// The same for an IPv6 address, including IPv4-mapped ones.
pub(crate) fn classify_v6(address: [u8; 16]) -> Option<Bind> {
    if address == [0; 16] {
        return Some(Bind::Any6);
    }
    let mut loopback = [0u8; 16];
    loopback[15] = 1;
    if address == loopback {
        return Some(Bind::Loopback6);
    }
    if address[..10] == [0; 10] && address[10..12] == [0xff, 0xff] {
        return classify_v4([address[12], address[13], address[14], address[15]]);
    }
    None
}

/// A table row's port: the low 16 bits of the field, in network order.
pub(crate) fn port_of(field: u32) -> u16 {
    u16::from_be((field & 0xffff) as u16)
}

/// A process image name without its `.exe`.
pub(crate) fn exe_name(wide: &[u16]) -> Option<String> {
    let end = wide
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(wide.len());
    let name = String::from_utf16_lossy(&wide[..end]);
    let name = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(&name);
    (!name.is_empty()).then(|| name.to_owned())
}

/// One listening row, when its address is reachable as `localhost`.
pub(crate) fn listening_row(pid: u32, port_field: u32, bind: Option<Bind>) -> Option<Listening> {
    let port = port_of(port_field);
    (port != 0).then_some(())?;
    Some(Listening {
        pid,
        port,
        bind: bind?,
    })
}

#[cfg(windows)]
pub(crate) struct IpHelper;

#[cfg(windows)]
mod imp {
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::io;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE, NO_ERROR,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    use super::super::scan::{Listening, ProcessRow};
    use super::{classify_v4, classify_v6, exe_name, listening_row};

    /// Reads one listener table into an aligned buffer, growing it while the
    /// table grows between the size query and the read.
    fn table(family: u32) -> io::Result<Vec<u64>> {
        let mut size: u32 = 0;
        for _ in 0..8 {
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
            // SAFETY: the buffer is `size` bytes or more and 8-byte aligned,
            // which covers the table's alignment; `size` is in and out.
            let status = unsafe {
                GetExtendedTcpTable(
                    buffer.as_mut_ptr().cast::<c_void>(),
                    &mut size,
                    0,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            match status {
                NO_ERROR => return Ok(buffer),
                ERROR_INSUFFICIENT_BUFFER => continue,
                other => return Err(io::Error::from_raw_os_error(other as i32)),
            }
        }
        Err(io::Error::other("the listener table kept growing"))
    }

    pub(super) fn listening(pids: &HashSet<u32>) -> io::Result<Vec<Listening>> {
        let mut found = Vec::new();
        let v4 = table(u32::from(AF_INET))?;
        // SAFETY: a successful call wrote a MIB_TCPTABLE_OWNER_PID header
        // followed by `dwNumEntries` rows into this buffer.
        unsafe {
            let header = v4.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
            let count = (*header).dwNumEntries as usize;
            let rows = std::ptr::addr_of!((*header).table).cast::<MIB_TCPROW_OWNER_PID>();
            for index in 0..count {
                let row = &*rows.add(index);
                if !pids.contains(&row.dwOwningPid) {
                    continue;
                }
                let address = row.dwLocalAddr.to_ne_bytes();
                if let Some(socket) =
                    listening_row(row.dwOwningPid, row.dwLocalPort, classify_v4(address))
                {
                    found.push(socket);
                }
            }
        }
        // A machine without IPv6 answers with an error; IPv4 is still read.
        if let Ok(v6) = table(u32::from(AF_INET6)) {
            // SAFETY: as above, for the IPv6 table.
            unsafe {
                let header = v6.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
                let count = (*header).dwNumEntries as usize;
                let rows = std::ptr::addr_of!((*header).table).cast::<MIB_TCP6ROW_OWNER_PID>();
                for index in 0..count {
                    let row = &*rows.add(index);
                    if !pids.contains(&row.dwOwningPid) {
                        continue;
                    }
                    if let Some(socket) = listening_row(
                        row.dwOwningPid,
                        row.dwLocalPort,
                        classify_v6(row.ucLocalAddr),
                    ) {
                        found.push(socket);
                    }
                }
            }
        }
        Ok(found)
    }

    pub(super) fn processes() -> io::Result<Vec<ProcessRow>> {
        // SAFETY: plain Toolhelp calls; the handle is closed below and the
        // entry's `dwSize` is set before the first read.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut rows = Vec::new();
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more {
                rows.push(ProcessRow {
                    pid: entry.th32ProcessID,
                    ppid: entry.th32ParentProcessID,
                    name: exe_name(&entry.szExeFile),
                    // Windows has no process groups, and a job lists what
                    // left the tree.
                    pgid: None,
                    started: None,
                    identity: None,
                });
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            Ok(rows)
        }
    }

    /// `pid`'s command line, when this user may read it.
    pub(super) fn command_line(pid: u32) -> Option<String> {
        use windows_sys::Wdk::System::Threading::{
            NtQueryInformationProcess, ProcessCommandLineInformation,
        };
        use windows_sys::Win32::Foundation::UNICODE_STRING;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: plain calls on a handle this function owns and closes; the
        // string is read only inside the buffer the kernel filled.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut needed: u32 = 0;
            // The size query fails with STATUS_INFO_LENGTH_MISMATCH and says
            // how much room the answer needs.
            NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            let result = (needed as usize >= std::mem::size_of::<UNICODE_STRING>()
                && needed <= 1 << 20)
                .then(|| {
                    let mut buffer = vec![0u64; (needed as usize).div_ceil(8)];
                    let size = needed;
                    let status = NtQueryInformationProcess(
                        handle,
                        ProcessCommandLineInformation,
                        buffer.as_mut_ptr().cast(),
                        size,
                        &mut needed,
                    );
                    if status < 0 {
                        return None;
                    }
                    let base = buffer.as_ptr() as usize;
                    let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
                    let start = text.Buffer as usize;
                    let bytes = usize::from(text.Length);
                    if text.Buffer.is_null()
                        || start < base
                        || start + bytes > base + size as usize
                        || start % 2 != 0
                    {
                        return None;
                    }
                    let units = std::slice::from_raw_parts(text.Buffer, bytes / 2);
                    Some(String::from_utf16_lossy(units))
                })
                .flatten();
            CloseHandle(handle);
            result.filter(|line| !line.trim().is_empty())
        }
    }
}

#[cfg(windows)]
impl super::Probe for IpHelper {
    fn processes(&self) -> std::io::Result<Vec<super::scan::ProcessRow>> {
        imp::processes()
    }

    fn listening(&self, pids: &std::collections::HashSet<u32>) -> std::io::Result<Vec<Listening>> {
        if pids.is_empty() {
            return Ok(Vec::new());
        }
        imp::listening(pids)
    }

    fn commands(
        &self,
        pids: &std::collections::HashSet<u32>,
    ) -> std::io::Result<std::collections::HashMap<u32, String>> {
        Ok(pids
            .iter()
            .filter_map(|&pid| Some((pid, imp::command_line(pid)?)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_loopback_and_any_are_reachable_and_a_lan_address_is_not() {
        assert_eq!(classify_v4([0, 0, 0, 0]), Some(Bind::Any4));
        assert_eq!(classify_v4([127, 0, 0, 1]), Some(Bind::Loopback4));
        // Loopback, but not where a tunnel dials.
        assert_eq!(classify_v4([127, 1, 2, 3]), None);
        assert_eq!(classify_v4([192, 168, 1, 5]), None);
    }

    #[test]
    fn ipv6_loopback_any_and_mapped_addresses_are_classified() {
        let mut loopback = [0u8; 16];
        loopback[15] = 1;
        assert_eq!(classify_v6([0; 16]), Some(Bind::Any6));
        assert_eq!(classify_v6(loopback), Some(Bind::Loopback6));
        let mapped = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1];
        assert_eq!(classify_v6(mapped), Some(Bind::Loopback4));
        let lan = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 0, 0, 2];
        assert_eq!(classify_v6(lan), None);
        let global = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        assert_eq!(classify_v6(global), None);
    }

    #[test]
    fn the_port_field_is_network_order_in_its_low_bits() {
        // 5173 = 0x1435, stored as the bytes 0x14 0x35 in memory: read as a
        // little-endian u32 that is 0x3514.
        let field = u32::from(u16::from_be_bytes([0x14, 0x35]).to_be());
        assert_eq!(port_of(field), 5173);
        // Garbage in the high bits is ignored.
        assert_eq!(port_of(field | 0xabcd_0000), 5173);
    }

    #[test]
    fn a_row_on_a_lan_address_or_port_zero_is_dropped() {
        let field = u32::from(5173u16.to_be());
        assert_eq!(
            listening_row(7, field, Some(Bind::Loopback4)),
            Some(Listening {
                pid: 7,
                port: 5173,
                bind: Bind::Loopback4
            })
        );
        assert_eq!(listening_row(7, field, None), None);
        assert_eq!(listening_row(7, 0, Some(Bind::Any4)), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_real_listener_of_this_process_is_found() {
        use super::super::Probe;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id();
        let found = IpHelper.listening(&[pid].into_iter().collect()).unwrap();
        assert!(
            found.iter().any(|socket| socket.pid == pid
                && socket.port == port
                && socket.bind == Bind::Loopback4),
            "{found:?}"
        );
        let me = IpHelper
            .processes()
            .unwrap()
            .into_iter()
            .find(|row| row.pid == pid)
            .unwrap();
        assert!(me.ppid > 0);
        assert!(me.name.is_some());
    }

    #[test]
    fn an_image_name_loses_its_exe() {
        let wide: Vec<u16> = "node.exe\0garbage".encode_utf16().collect();
        assert_eq!(exe_name(&wide).as_deref(), Some("node"));
        let bare: Vec<u16> = "python".encode_utf16().collect();
        assert_eq!(exe_name(&bare).as_deref(), Some("python"));
        assert_eq!(exe_name(&[0]), None);
    }
}
