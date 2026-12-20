//! Whether a game runs for sure: a program installed by a game store, or a
//! game in exclusive full screen. Unlike the GPU reading, this sees a game
//! as soon as it starts, before it fills the GPU memory, and while it sits
//! quiet in a menu.

/// Folders game stores install games into, compared without case. A program
/// under one of them is a game; the stores' own launchers and tools live
/// elsewhere or are left out below.
const LIBRARIES: [&str; 8] = [
    r"\steamapps\common\",
    r"\epic games\",
    r"\gog galaxy\games\",
    r"\gog games\",
    r"\xboxgames\",
    r"\ea games\",
    r"\ubisoft game launcher\games\",
    r"\riot games\",
];

/// Programs under a library folder that are not games: Steam's shared
/// redistributables and VR runtime, Wallpaper Engine, the Epic launcher,
/// the Riot client.
const NOT_GAMES: [&str; 6] = [
    r"\steamapps\common\steamworks shared\",
    r"\steamapps\common\steamvr\",
    r"\steamapps\common\wallpaper_engine\",
    r"\epic games\launcher\",
    r"\epic games\epic online services\",
    r"\riot games\riot client\",
];

/// Whether the program at `path` was installed by a game store.
pub fn is_game_path(path: &str) -> bool {
    let path = path.replace('/', r"\").to_ascii_lowercase();
    LIBRARIES.iter().any(|library| path.contains(library))
        && !NOT_GAMES.iter().any(|tool| path.contains(tool))
}

/// The file name of the first running game, if any: a program from a game
/// library, else "a full-screen game" when one holds exclusive full screen.
pub fn running_game() -> Option<String> {
    imp::library_game()
        .or_else(|| imp::exclusive_full_screen().then(|| "a full-screen game".into()))
}

#[cfg(windows)]
mod imp {
    use super::is_game_path;
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::Shell::{
        QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
    };

    /// The full path of a process, `None` when it cannot be opened (another
    /// user's or a protected process, which is no game of ours).
    fn image_path(pid: u32) -> Option<String> {
        // SAFETY: plain call; the handle is checked and closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        // SAFETY: `process` is open and `buffer` holds `len` units.
        let ok = unsafe {
            QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len)
        } != 0;
        // SAFETY: `process` is open and closed only here.
        unsafe { CloseHandle(process) };
        ok.then(|| String::from_utf16_lossy(&buffer[..len as usize]))
    }

    pub fn library_game() -> Option<String> {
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
            if let Some(path) = image_path(entry.th32ProcessID)
                && is_game_path(&path)
            {
                found = Some(path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string());
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: `snapshot` is open and closed only here.
        unsafe { CloseHandle(snapshot) };
        found
    }

    /// A Direct3D program holds exclusive full screen. Borderless full
    /// screen and videos do not count: those leave the GPU reading to decide.
    pub fn exclusive_full_screen() -> bool {
        let mut state = 0;
        // SAFETY: `state` is a valid out pointer.
        let ok = unsafe { SHQueryUserNotificationState(&mut state) } == 0;
        ok && state == QUNS_RUNNING_D3D_FULL_SCREEN
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn library_game() -> Option<String> {
        None
    }

    pub fn exclusive_full_screen() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_from_every_store_count() {
        for path in [
            r"C:\Program Files (x86)\Steam\steamapps\common\MoonSweepers\MoonSweepers.exe",
            r"D:\SteamLibrary\steamapps\common\Elden Ring\Game\eldenring.exe",
            r"C:\Program Files\Epic Games\Fortnite\FortniteGame\Binaries\Win64\FortniteClient-Win64-Shipping.exe",
            r"C:\Program Files (x86)\GOG Galaxy\Games\Witcher 3\bin\x64\witcher3.exe",
            r"E:\XboxGames\Forza Horizon 5\Content\ForzaHorizon5.exe",
            r"C:\Program Files\EA Games\Battlefield 2042\BF2042.exe",
            r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher\games\Far Cry 6\bin\FarCry6.exe",
            r"C:\Riot Games\VALORANT\live\VALORANT.exe",
            "c:/program files (x86)/steam/steamapps/common/game/game.exe",
        ] {
            assert!(is_game_path(path), "{path}");
        }
    }

    #[test]
    fn launchers_tools_and_other_programs_do_not() {
        for path in [
            r"C:\Program Files (x86)\Steam\steam.exe",
            r"C:\Program Files (x86)\Steam\steamapps\common\wallpaper_engine\wallpaper64.exe",
            r"C:\Program Files (x86)\Steam\steamapps\common\Steamworks Shared\_CommonRedist\vcredist.exe",
            r"C:\Program Files (x86)\Steam\steamapps\common\SteamVR\bin\win64\vrserver.exe",
            r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe",
            r"C:\Riot Games\Riot Client\RiotClientServices.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Users\me\AppData\Local\Programs\MeshLLM\mesh-llm.exe",
        ] {
            assert!(!is_game_path(path), "{path}");
        }
    }

    #[test]
    fn this_machine_answers_without_failing() {
        // Whatever runs here, the probe returns instead of failing.
        let _ = running_game();
    }
}
