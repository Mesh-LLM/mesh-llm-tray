//! The process behind the console port. Stop ends that one and no other, so it
//! is found by who listens on the port, and held open from the click to the
//! end: an id still held open never passes to another process.

use std::net::Ipv4Addr;

pub use imp::{Process, listener};

/// Whether a program is a node of its own. An application that runs a node
/// inside itself, as the MeshLLM app does, is not the tray's to end.
pub fn is_node(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.to_ascii_lowercase().starts_with("mesh-llm")
}

/// The process that gets the connections to `127.0.0.1:port`, in a
/// `MIB_TCPTABLE_OWNER_PID` of listeners read as 32-bit words: the row count,
/// then six words a row, addresses and ports in network order.
#[cfg_attr(not(windows), allow(dead_code))]
fn listener_in(table: &[u32], port: u16) -> Option<u32> {
    let (rows, words) = table.split_first()?;
    words
        .as_chunks::<6>()
        .0
        .iter()
        .take(*rows as usize)
        .filter(|row| u16::from_be(row[2] as u16) == port)
        .filter_map(|row| {
            // Windows prefers the listener on that very address.
            let rank = match Ipv4Addr::from(u32::from_be(row[1])) {
                Ipv4Addr::LOCALHOST => 0,
                Ipv4Addr::UNSPECIFIED => 1,
                _ => return None,
            };
            Some((rank, row[5]))
        })
        .min()
        .map(|(_, pid)| pid)
}

#[cfg(windows)]
mod imp {
    use std::mem::size_of;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, WaitForSingleObject,
    };

    const AF_INET: u32 = 2;

    /// The id of the process that gets the connections to `127.0.0.1:port`.
    pub fn listener(port: u16) -> Option<u32> {
        let mut table: Vec<u32> = vec![0; 1024];
        // The table can grow between two calls.
        for _ in 0..4 {
            let mut bytes = (table.len() * size_of::<u32>()) as u32;
            // SAFETY: `table` holds `bytes` bytes, aligned as the table needs.
            let status = unsafe {
                GetExtendedTcpTable(
                    table.as_mut_ptr().cast(),
                    &mut bytes,
                    0,
                    AF_INET,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            if status == NO_ERROR {
                return super::listener_in(&table, port);
            }
            table.resize(bytes as usize / size_of::<u32>() + 64, 0);
        }
        None
    }

    /// A running process this user may end.
    pub struct Process {
        pid: u32,
        handle: HANDLE,
    }

    impl Process {
        /// `None` when it has exited, or may not be ended from here, as a
        /// process started as administrator.
        pub fn open(pid: u32) -> Option<Self> {
            let access =
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
            // SAFETY: plain call; the handle is checked here and closed on drop.
            let handle = unsafe { OpenProcess(access, 0, pid) };
            if handle.is_null() {
                return None;
            }
            // One that has exited still opens while anyone holds it.
            Some(Self { pid, handle }).filter(|process| !process.gone_within(Duration::ZERO))
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        /// Wait up to `timeout`; true once it has exited.
        pub fn gone_within(&self, timeout: Duration) -> bool {
            // SAFETY: the handle is open until drop.
            unsafe { WaitForSingleObject(self.handle, timeout.as_millis() as u32) == WAIT_OBJECT_0 }
        }

        /// The full path of its program.
        pub fn program(&self) -> Option<String> {
            let mut buffer = [0u16; 1024];
            let mut len = buffer.len() as u32;
            // SAFETY: the handle is open and `buffer` holds `len` units.
            let ok = unsafe {
                QueryFullProcessImageNameW(
                    self.handle,
                    PROCESS_NAME_WIN32,
                    buffer.as_mut_ptr(),
                    &mut len,
                )
            } != 0;
            ok.then(|| String::from_utf16_lossy(&buffer[..len as usize]))
        }

        /// When it started, in seconds since 1970.
        pub fn started_at_unix(&self) -> Option<i64> {
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: the handle is open and the four out pointers are valid.
            let ok = unsafe {
                GetProcessTimes(
                    self.handle,
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
            } != 0;
            // 100 ns steps since 1601.
            let steps =
                (i64::from(created.dwHighDateTime) << 32) | i64::from(created.dwLowDateTime);
            ok.then(|| steps / 10_000_000 - 11_644_473_600)
        }

        /// The id of the process that started it.
        pub fn parent(&self) -> Option<u32> {
            // SAFETY: plain call; the handle is checked and closed below.
            let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
            if snapshot == INVALID_HANDLE_VALUE {
                return None;
            }
            // SAFETY: an all-zero PROCESSENTRY32W is valid; its size is set next.
            let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut found = None;
            // SAFETY: `snapshot` is open and `entry` has its size set.
            let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
            while more && found.is_none() {
                found = (entry.th32ProcessID == self.pid).then_some(entry.th32ParentProcessID);
                // SAFETY: as above.
                more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
            }
            // SAFETY: `snapshot` is open and closed only here.
            unsafe { CloseHandle(snapshot) };
            found
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: the handle is open and closed only here.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::time::Duration;

    pub fn listener(_port: u16) -> Option<u32> {
        None
    }

    pub struct Process {
        pid: u32,
    }

    impl Process {
        pub fn open(_pid: u32) -> Option<Self> {
            None
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        pub fn gone_within(&self, _timeout: Duration) -> bool {
            false
        }

        pub fn program(&self) -> Option<String> {
            None
        }

        pub fn started_at_unix(&self) -> Option<i64> {
            None
        }

        pub fn parent(&self) -> Option<u32> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_node_of_its_own_is_one_to_stop() {
        for path in [
            r"C:\Users\a\AppData\Local\mesh-llm\bin\mesh-llm.exe",
            r"D:\Tools\Mesh-LLM.EXE",
            "mesh-llm-0.81.0.exe",
        ] {
            assert!(is_node(path), "{path}");
        }
        for path in [
            // The MeshLLM app, with its node inside.
            r"C:\Program Files\MeshLLM\mesh-tray.exe",
            r"C:\mesh-llm\python.exe",
            r"C:\Windows\System32\svchost.exe",
        ] {
            assert!(!is_node(path), "{path}");
        }
    }

    #[test]
    fn the_listener_is_the_one_on_that_port_of_this_pc() {
        let row = |address: [u8; 4], port: u16, pid| {
            let address = u32::from(Ipv4Addr::from(address)).to_be();
            [2, address, u32::from(port.to_be()), 0, 0, pid]
        };
        let table = |rows: &[[u32; 6]]| {
            let mut words = vec![rows.len() as u32];
            words.extend(rows.iter().flatten());
            // What the buffer holds past the table is no listener.
            words.extend(row([127, 0, 0, 1], 9, 99));
            words
        };
        let two_nodes = table(&[
            row([127, 0, 0, 1], 3141, 20),
            row([192, 168, 1, 2], 3131, 30),
            row([0, 0, 0, 0], 3131, 40),
            row([127, 0, 0, 1], 3131, 10),
        ]);
        assert_eq!(listener_in(&two_nodes, 3131), Some(10));
        assert_eq!(listener_in(&two_nodes, 3141), Some(20));
        assert_eq!(listener_in(&two_nodes, 9), None);
        // A node started with --listen-all.
        let everywhere = table(&[row([0, 0, 0, 0], 3131, 40)]);
        assert_eq!(listener_in(&everywhere, 3131), Some(40));
        // One on another address does not get what is sent to 127.0.0.1.
        let elsewhere = table(&[row([192, 168, 1, 2], 3131, 30)]);
        assert_eq!(listener_in(&elsewhere, 3131), None);
        assert_eq!(listener_in(&[], 3131), None);
    }

    #[cfg(windows)]
    #[test]
    fn this_machine_names_the_listener_and_its_process() {
        use std::time::Duration;
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        assert_eq!(listener(port), Some(std::process::id()));
        drop(socket);
        assert_eq!(listener(port), None);

        let mut child = std::process::Command::new("cmd")
            .args(["/d", "/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = Process::open(child.id()).unwrap();
        assert_eq!(process.pid(), child.id());
        assert_eq!(process.parent(), Some(std::process::id()));
        assert!(process.program().unwrap().ends_with("cmd.exe"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!((process.started_at_unix().unwrap() - now).abs() <= 5);
        assert!(!process.gone_within(Duration::ZERO));
        child.kill().unwrap();
        assert!(process.gone_within(Duration::from_secs(5)));
        // Still held open, and no longer one to stop.
        assert!(Process::open(child.id()).is_none());
        child.wait().unwrap();
    }
}
