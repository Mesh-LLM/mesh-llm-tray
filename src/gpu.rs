//! Whether another program keeps the GPU busy, from the `GPU Engine`
//! performance counters Task Manager reads. Automatic game mode starts on it.
//!
//! The node itself is left out by process name, so its own inference never
//! looks like a game, and so is the desktop compositor.

use crate::games::is_left_out;
use crate::policy::Card;
use std::collections::HashMap;
use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// How long `nvidia-smi` gets to answer.
const CARDS_WAIT: Duration = Duration::from_secs(5);

/// The NVIDIA cards, as `nvidia-smi` lists them. Empty without one, and with a
/// driver that does not say how long the card has been up.
pub fn cards() -> Vec<Card> {
    let Ok(mut child) = crate::node::hidden("nvidia-smi")
        .args([
            "--query-gpu=gpu_uptime,memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ])
        .stdout(Stdio::piped())
        .spawn()
    else {
        return Vec::new();
    };
    // The answer fits in the pipe, so it never waits for a reader.
    let asked = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if asked.elapsed() >= CARDS_WAIT {
            let _ = child.kill();
            let _ = child.wait();
            return Vec::new();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut listed = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut listed);
    }
    cards_in(&listed)
}

/// One card a line: seconds up, then MiB in all and free.
fn cards_in(listed: &str) -> Vec<Card> {
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(',').map(|field| field.trim().parse().ok());
            Some(Card {
                up_for: Duration::from_secs(fields.next()??),
                total_mib: fields.next()??,
                free_mib: fields.next()??,
            })
        })
        .collect()
}

/// Utilisation, in percent of one engine, that a program must reach for the
/// GPU to count as busy. The compositor stays under 2 %; a game measured on an
/// RTX 4070 Ti held 42-70 % of its 3D engine.
const BUSY_PERCENT: f64 = 15.0;

/// Engine types that carry real work: games draw on 3D, compute work runs on
/// Compute or Cuda. Copy and video engines are left out, so a video playing in
/// a browser is not a game.
const BUSY_ENGINES: [&str; 4] = ["3D", "Compute", "Cuda", "Graphics"];

/// The busiest program other than the node on one reading.
#[derive(Clone, Debug, PartialEq)]
pub struct Busy {
    pub program: String,
    pub percent: f64,
}

/// Programs that draw on the GPU all day without being games: browsers, which
/// play video and WebGL pages, and animated wallpapers, which render behind
/// the desktop. On a 4070 Ti, Wallpaper Engine and Chrome each crossed the
/// threshold and unloaded the models with no game running. A game in a
/// browser or a store folder is still seen by its full screen or its folder.
const NOT_GAMES: [&str; 9] = [
    "chrome.exe",
    "msedge.exe",
    "msedgewebview2.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "lively.exe",
];

/// Programs whose GPU work is the node's own, the desktop's, or not a game's:
/// the node, its runtimes, this tray, the compositor, browsers and animated
/// wallpapers. Compared without case.
fn is_no_game(program: &str) -> bool {
    let program = program.to_ascii_lowercase();
    program == "dwm.exe"
        || NOT_GAMES.contains(&program.as_str())
        || ["mesh-llm", "skippy", "llama"]
            .iter()
            .any(|prefix| program.starts_with(prefix))
}

/// A running process, as the system lists it.
#[derive(Clone, Debug)]
pub struct Process {
    pub name: String,
    pub parent: u32,
}

/// Children of its own name from which a program counts as a web-based desktop
/// app: at least one draws, one reaches the network and one holds a window.
const WEB_APP_CHILDREN: usize = 3;

/// Whether the program behind `pid` draws for a desktop app built on a browser,
/// such as Claude, Discord, Teams or VS Code: their windows cross the threshold
/// with no game running. The process that draws is one of several children of a
/// process of the same name. Only the process list is read: opening a game's
/// process can upset its anti-cheat.
fn draws_for_a_web_app(pid: u32, processes: &HashMap<u32, Process>) -> bool {
    let Some(process) = processes.get(&pid) else {
        return false;
    };
    let same_name = |other: &Process| other.name.eq_ignore_ascii_case(&process.name);
    processes.get(&process.parent).is_some_and(same_name)
        && processes
            .values()
            .filter(|other| other.parent == process.parent && same_name(other))
            .count()
            >= WEB_APP_CHILDREN
}

/// Parses a `GPU Engine` instance name such as
/// `pid_1234_luid_0x00000000_0x0000D1E5_phys_0_eng_0_engtype_3D` into the pid
/// and the engine type.
fn parse_instance(name: &str) -> Option<(u32, &str)> {
    let rest = name.strip_prefix("pid_")?;
    let (pid, rest) = rest.split_once('_')?;
    let engine = rest.rsplit_once("_engtype_")?.1;
    Some((pid.parse().ok()?, engine))
}

/// The busiest program at or above the threshold, the node, the desktop and
/// the user's own `not_games` left out. A pid missing from `processes` still
/// counts, as its pid, since a game that exits mid-read is still a game.
fn busiest(
    samples: &[(String, f64)],
    not_games: &[String],
    processes: &HashMap<u32, Process>,
) -> Option<Busy> {
    let mut best: Option<Busy> = None;
    for (instance, percent) in samples {
        let Some((pid, engine)) = parse_instance(instance) else {
            continue;
        };
        if *percent < BUSY_PERCENT || !BUSY_ENGINES.iter().any(|kind| engine.starts_with(kind)) {
            continue;
        }
        let program = processes
            .get(&pid)
            .map_or_else(|| format!("pid {pid}"), |process| process.name.clone());
        if is_no_game(&program)
            || is_left_out(&program, not_games)
            || draws_for_a_web_app(pid, processes)
        {
            continue;
        }
        if best.as_ref().is_none_or(|busy| *percent > busy.percent) {
            best = Some(Busy {
                program,
                percent: *percent,
            });
        }
    }
    best
}

#[cfg(windows)]
mod imp {
    use super::Process;
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Performance::{
        PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER,
        PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
        PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };

    /// A PDH query on `\GPU Engine(*)\Utilization Percentage`.
    pub struct Query {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    impl Query {
        pub fn open() -> Option<Self> {
            let path: Vec<u16> = r"\GPU Engine(*)\Utilization Percentage"
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let mut query: PDH_HQUERY = std::ptr::null_mut();
            // SAFETY: out-parameter call; a null data source means live data.
            if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
                return None;
            }
            let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
            // SAFETY: `query` is open and `path` is NUL-terminated.
            let added = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) };
            let this = Self { query, counter };
            // A rate counter needs a first collection before it has a value.
            // SAFETY: `query` is open.
            if added != 0 || unsafe { PdhCollectQueryData(this.query) } != 0 {
                return None; // `this` closes the query on drop
            }
            Some(this)
        }

        /// Every engine instance with its utilisation since the previous
        /// call, or `None` when the counters could not be read.
        pub fn read(&mut self) -> Option<Vec<(String, f64)>> {
            // SAFETY: `self.query` is open.
            if unsafe { PdhCollectQueryData(self.query) } != 0 {
                return None;
            }
            let mut size = 0u32;
            let mut count = 0u32;
            // SAFETY: a null buffer with size 0 asks for the size needed.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    std::ptr::null_mut(),
                )
            };
            if status != PDH_MORE_DATA {
                // No GPU engine instance at all reads as an empty list.
                return (status == 0).then(Vec::new);
            }
            // u64 elements keep the buffer aligned for the items it receives.
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            // SAFETY: `buffer` holds at least `size` bytes, aligned for the items.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    items,
                )
            };
            if status != 0 {
                return None;
            }
            let mut samples = Vec::with_capacity(count as usize);
            for index in 0..count as usize {
                // SAFETY: PDH wrote `count` items at the start of `buffer`, and
                // their names point into the same buffer, which is still alive.
                let item = unsafe { &*items.add(index) };
                if item.FmtValue.CStatus != PDH_CSTATUS_VALID_DATA || item.szName.is_null() {
                    continue;
                }
                // SAFETY: a valid item has a NUL-terminated name.
                let name = unsafe { wide_to_string(item.szName) };
                // SAFETY: PDH_FMT_DOUBLE fills the double member.
                let percent = unsafe { item.FmtValue.Anonymous.doubleValue };
                samples.push((name, percent));
            }
            Some(samples)
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            // SAFETY: the query is open and closed only here.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// Every running process, by pid.
    pub fn processes() -> HashMap<u32, Process> {
        let mut processes = HashMap::new();
        // SAFETY: plain call; the handle is checked and closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return processes;
        }
        // SAFETY: an all-zero PROCESSENTRY32W is valid; its size is set next.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: `snapshot` is open and `entry` has its size set.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExeFile.len());
            processes.insert(
                entry.th32ProcessID,
                Process {
                    name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                    parent: entry.th32ParentProcessID,
                },
            );
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: `snapshot` is open and closed only here.
        unsafe { CloseHandle(snapshot) };
        processes
    }

    /// # Safety
    /// `text` must point to a NUL-terminated UTF-16 string.
    unsafe fn wide_to_string(text: *const u16) -> String {
        let mut len = 0;
        // SAFETY: the caller guarantees a terminating NUL.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` units before the NUL are readable.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
    }
}

/// Reads the GPU engines poll after poll. The query is opened on first use and
/// opened again after a failed read.
#[derive(Default)]
pub struct Monitor {
    #[cfg(windows)]
    query: Option<imp::Query>,
}

impl Monitor {
    /// The busiest program other than the node and `not_games`, `Ok(None)`
    /// when none is busy, `Err(())` when the GPU could not be read.
    #[cfg(windows)]
    pub fn busiest(&mut self, not_games: &[String]) -> Result<Option<Busy>, ()> {
        if self.query.is_none() {
            // The first reading of a fresh query has no rate yet.
            self.query = imp::Query::open();
            return if self.query.is_some() {
                Ok(None)
            } else {
                Err(())
            };
        }
        let Some(samples) = self.query.as_mut().and_then(imp::Query::read) else {
            self.query = None;
            return Err(());
        };
        Ok(busiest(&samples, not_games, &imp::processes()))
    }

    #[cfg(not(windows))]
    pub fn busiest(&mut self, _not_games: &[String]) -> Result<Option<Busy>, ()> {
        Err(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn busiest(
        samples: &[(String, f64)],
        program_of: impl Fn(u32) -> Option<String>,
    ) -> Option<Busy> {
        super::busiest(samples, &[], &processes(program_of))
    }

    /// Processes that no other one of the list started.
    fn processes(program_of: impl Fn(u32) -> Option<String>) -> HashMap<u32, Process> {
        (1..100)
            .filter_map(|pid| Some((pid, process(&program_of(pid)?, 0))))
            .collect()
    }

    fn process(name: &str, parent: u32) -> Process {
        Process {
            name: name.into(),
            parent,
        }
    }

    fn sample(pid: u32, engine: &str, percent: f64) -> (String, f64) {
        (
            format!("pid_{pid}_luid_0x00000000_0x0000D1E5_phys_0_eng_0_engtype_{engine}"),
            percent,
        )
    }

    fn named(pid: u32) -> Option<String> {
        match pid {
            1 => Some("MoonSweepers.exe".into()),
            2 => Some("mesh-llm.exe".into()),
            3 => Some("dwm.exe".into()),
            4 => Some("chrome.exe".into()),
            5 => Some("Mesh-LLM-Tray.exe".into()),
            6 => Some("wallpaper64.exe".into()),
            7 => Some("crosvm.exe".into()),
            _ => None,
        }
    }

    #[test]
    fn instance_names_parse() {
        assert_eq!(
            parse_instance("pid_1234_luid_0x00000000_0x0000D1E5_phys_0_eng_0_engtype_3D"),
            Some((1234, "3D"))
        );
        assert_eq!(parse_instance("_Total"), None);
        assert_eq!(parse_instance("pid_x_luid_engtype_3D"), None);
    }

    #[test]
    fn a_game_on_the_gpu_is_busy_and_the_node_is_not() {
        // Measured on an RTX 4070 Ti: the game at 42-70 %, the node serving.
        let samples = [
            sample(2, "Compute", 95.0),
            sample(1, "3D", 42.0),
            sample(3, "3D", 1.5),
        ];
        assert_eq!(
            busiest(&samples, named),
            Some(Busy {
                program: "MoonSweepers.exe".into(),
                percent: 42.0
            })
        );
        // The node alone, however busy, is not a game; nor is this tray.
        assert_eq!(
            busiest(&[sample(2, "Cuda", 99.0), sample(5, "3D", 30.0)], named),
            None
        );
    }

    #[test]
    fn video_and_light_work_are_not_busy() {
        assert_eq!(busiest(&[sample(4, "VideoDecode", 60.0)], named), None);
        assert_eq!(busiest(&[sample(1, "3D", BUSY_PERCENT - 0.1)], named), None);
        assert!(busiest(&[sample(1, "3D", BUSY_PERCENT)], named).is_some());
        // The compositor can spike on a busy desktop.
        assert_eq!(busiest(&[sample(3, "3D", 40.0)], named), None);
    }

    #[test]
    fn browsers_and_wallpapers_are_not_games() {
        // Seen on the fixe on 21/12: both unloaded the models with no game.
        assert_eq!(busiest(&[sample(6, "3D", 35.0)], named), None);
        assert_eq!(busiest(&[sample(4, "3D", 60.0)], named), None);
        // An Android game in Google Play Games runs in crosvm: still a game.
        assert_eq!(
            busiest(&[sample(6, "3D", 35.0), sample(7, "3D", 40.0)], named),
            Some(Busy {
                program: "crosvm.exe".into(),
                percent: 40.0
            })
        );
    }

    #[test]
    fn a_desktop_app_built_on_a_browser_is_not_a_game() {
        // Seen on 28/12: the Claude app held 25 % of the 3D engine.
        let mut processes = HashMap::from([
            (10, process("Claude.exe", 1)),
            (11, process("claude.exe", 10)),
            (12, process("claude.exe", 10)),
            (13, process("claude.exe", 10)),
            // A game started by its own launcher, or that starts itself again.
            (20, process("Game.exe", 1)),
            (21, process("Game.exe", 20)),
            (22, process("Game.exe", 20)),
            (23, process("CrashReport.exe", 20)),
        ]);
        let busiest = |processes: &HashMap<u32, Process>| {
            let samples = [sample(11, "3D", 60.0), sample(21, "3D", 25.0)];
            super::busiest(&samples, &[], processes).map(|busy| busy.program)
        };
        assert_eq!(busiest(&processes).as_deref(), Some("Game.exe"));
        // Once the app is gone, what is left of it proves nothing.
        processes.remove(&10);
        assert_eq!(busiest(&processes).as_deref(), Some("claude.exe"));
    }

    #[test]
    fn a_program_the_user_left_out_does_not_hide_a_game() {
        let samples = [sample(7, "3D", 60.0), sample(1, "3D", 40.0)];
        let not_games = ["CrosVM.exe".to_string()];
        let busy = super::busiest(&samples, &not_games, &processes(named)).unwrap();
        assert_eq!(busy.program, "MoonSweepers.exe");
    }

    #[test]
    fn a_program_that_left_still_counts_by_its_pid() {
        assert_eq!(
            busiest(&[sample(99, "3D", 50.0)], named),
            Some(Busy {
                program: "pid 99".into(),
                percent: 50.0
            })
        );
    }

    #[cfg(windows)]
    #[test]
    fn this_machine_reads_without_failing() {
        let mut monitor = Monitor::default();
        // A runner without a GPU driver may have no GPU Engine counters.
        if monitor.busiest(&[]).is_err() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(monitor.busiest(&[]).is_ok());
    }

    #[test]
    fn the_cards_read_from_nvidia_smi() {
        let card = |up_for, total_mib, free_mib| Card {
            up_for: Duration::from_secs(up_for),
            total_mib,
            free_mib,
        };
        let listed = "22644, 12282, 7687\r\n57, 24564, 24000\r\n";
        assert_eq!(
            cards_in(listed),
            [card(22_644, 12_282, 7_687), card(57, 24_564, 24_000)]
        );
        // A driver that does not say how long it has been up.
        assert!(cards_in("[N/A], 12282, 7687\n").is_empty());
        let unknown = "Field \"gpu_uptime\" is not a valid field to query.\n";
        assert!(cards_in(unknown).is_empty());
    }
}
