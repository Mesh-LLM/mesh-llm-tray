//! "Start with Windows": a value under the user's Run key, the same place
//! Windows' own startup apps settings list and can switch off.
//!
//! The value points at a copy of the executable under
//! `%LOCALAPPDATA%\Programs\MeshLLM Tray`, where per-user apps live, so the
//! icon still starts after the downloaded file is moved or deleted.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Windows' startup apps list keeps what the user switched off.
const CHOICES_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const VALUE: &str = "MeshLLM tray";
const INSTALL_DIR: &str = r"Programs\MeshLLM Tray";
const EXE_NAME: &str = "mesh-llm-tray.exe";
/// Beside the copy: the version it was made from, and its size.
const VERSION_FILE: &str = "version.txt";
const VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Ticked only when Windows will start the icon: its own startup list can
/// switch it off and leave the value where it is.
pub fn is_enabled() -> bool {
    is_registered() && !switched_off(startup_choice().as_deref())
}

/// Whether the value starts the stable copy: one left by an older version, or
/// pointing at a build folder or a download, is not the setup this menu item
/// promises, and ticking it again repairs it.
fn is_registered() -> bool {
    match (registered_command(), stable_exe()) {
        (Some(command), Some(stable)) => starts(&command, &stable),
        _ => false,
    }
}

/// Windows' startup list leaves the Run value in place and notes the user's
/// choice beside it: the first byte is odd for off.
fn switched_off(choice: Option<&[u8]>) -> bool {
    choice
        .and_then(|bytes| bytes.first())
        .is_some_and(|first| first % 2 == 1)
}

/// Whether a Run command line starts `exe`, quoted or not.
fn starts(command: &str, exe: &Path) -> bool {
    same_path(Path::new(command.trim().trim_matches('"')), exe)
}

/// The Run value's command line.
fn registered_command() -> Option<String> {
    let units: Vec<u16> = query(RUN_KEY, VALUE)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn startup_choice() -> Option<Vec<u8>> {
    query(CHOICES_KEY, VALUE)
}

/// A text or binary value under a key of the user's, read through the registry
/// API rather than `reg query`, whose output follows the console code page.
#[cfg(windows)]
fn query(key: &str, value: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegGetValueW,
    };

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let subkey = wide(key.strip_prefix(r"HKCU\")?);
    let value = wide(value);
    let mut buffer = vec![0u8; 2048];
    let mut bytes = buffer.len() as u32;
    // SAFETY: both names are NUL-terminated UTF-16, `buffer` holds `bytes`
    // bytes, and the call writes at most that many.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_BINARY,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    buffer.truncate(bytes as usize);
    (status == 0).then_some(buffer)
}

#[cfg(not(windows))]
fn query(_key: &str, _value: &str) -> Option<Vec<u8>> {
    None
}

/// Register or remove the stable copy; true when the change took.
pub fn set(enabled: bool) -> bool {
    if !enabled {
        return reg(&["delete", RUN_KEY, "/v", VALUE, "/f"]);
    }
    let Some(target) = stable_exe() else {
        return false;
    };
    if !install_copy(&target) {
        return false;
    }
    let quoted = format!("\"{}\"", target.display());
    if !reg(&[
        "add", RUN_KEY, "/v", VALUE, "/t", "REG_SZ", "/d", &quoted, "/f",
    ]) {
        return false;
    }
    // Asked for here, after an "off" in Windows' list: the last one counts.
    // There is usually nothing to remove, so its own result says little.
    reg(&["delete", CHOICES_KEY, "/v", VALUE, "/f"]);
    !switched_off(startup_choice().as_deref())
}

/// Where Windows starts the icon from.
pub fn stable_exe() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(Path::new(&local).join(INSTALL_DIR).join(EXE_NAME))
}

/// When Windows starts an older copy, replace it with this executable, so
/// running a new version once is enough to update. `None` when there is
/// nothing to do, else whether the copy was replaced.
pub fn update_copy() -> Option<bool> {
    let target = stable_exe().filter(|_| is_registered())?;
    let current = std::env::current_exe().ok()?;
    if same_file(&current, &target) || !is_older(&target) {
        return None;
    }
    Some(install_copy(&target))
}

/// Whether the copy at `target` is missing or older than this version. One
/// without a matching version file was made by 0.3.0 or earlier.
fn is_older(target: &Path) -> bool {
    let Ok(size) = std::fs::metadata(target).map(|meta| meta.len()) else {
        return true;
    };
    let note = std::fs::read_to_string(target.with_file_name(VERSION_FILE)).unwrap_or_default();
    match note.split_once(' ') {
        Some((version, noted)) if noted.trim() == size.to_string() => {
            parts(version) < parts(VERSION)
        }
        _ => true,
    }
}

/// `1.2.3` as numbers, so 0.10.0 sorts after 0.9.0.
fn parts(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// Put this executable at `target`, unless it is already running from there.
/// A copy that is running (and so locked) will do if it is not older.
fn install_copy(target: &Path) -> bool {
    let Ok(current) = std::env::current_exe() else {
        return false;
    };
    if same_file(&current, target) {
        return true;
    }
    let Some(dir) = target.parent() else {
        return false;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    // Copied beside it first, so a copy cut short never replaces a good one.
    let fresh = target.with_extension("exe.new");
    match std::fs::copy(&current, &fresh).and_then(|size| {
        std::fs::rename(&fresh, target)?;
        Ok(size)
    }) {
        Ok(size) => {
            let _ = std::fs::write(
                target.with_file_name(VERSION_FILE),
                format!("{VERSION} {size}"),
            );
            true
        }
        Err(_) => {
            let _ = std::fs::remove_file(&fresh);
            !is_older(target)
        }
    }
}

/// Windows paths compare without regard to case, and `current_exe` may come
/// back in a different form than the one built here.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => same_path(&a, &b),
        _ => same_path(a, b),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

fn reg(args: &[&str]) -> bool {
    let mut command = Command::new("reg");
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.status().is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stable_copy_lives_under_local_programs() {
        let exe = stable_exe().expect("LOCALAPPDATA is set on Windows");
        assert!(
            exe.ends_with(r"Programs\MeshLLM Tray\mesh-llm-tray.exe"),
            "{exe:?}"
        );
    }

    #[test]
    fn only_a_command_that_starts_the_stable_copy_counts() {
        let stable =
            Path::new(r"C:\Users\Jane\AppData\Local\Programs\MeshLLM Tray\mesh-llm-tray.exe");
        assert!(starts(
            r#""C:\Users\Jane\AppData\Local\Programs\MeshLLM Tray\mesh-llm-tray.exe""#,
            stable
        ));
        assert!(starts(
            r"C:\Users\Jane\AppData\Local\Programs\MeshLLM Tray\mesh-llm-tray.exe",
            stable
        ));
        assert!(!starts(
            r#""C:\Users\Jane\dev\mesh-llm-tray\target\debug\mesh-llm-tray.exe""#,
            stable
        ));
    }

    #[test]
    fn windows_own_startup_list_can_switch_it_off() {
        // What Windows writes: 2 for on, 3 for off and then when.
        assert!(!switched_off(None));
        assert!(!switched_off(Some(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(switched_off(Some(&[
            3, 0, 0, 0, 0x5a, 0x1c, 0x8e, 0x33, 0x9f, 0x42, 0xdc, 0x01
        ])));
    }

    #[cfg(windows)]
    #[test]
    fn registry_values_read_back() {
        let key = format!(r"HKCU\Software\mesh-llm-tray-test-{}", std::process::id());
        assert_eq!(query(&key, "off"), None);
        assert!(reg(&[
            "add",
            &key,
            "/v",
            "off",
            "/t",
            "REG_BINARY",
            "/d",
            "0300",
            "/f"
        ]));
        assert!(reg(&[
            "add", &key, "/v", "run", "/t", "REG_SZ", "/d", "é", "/f"
        ]));
        let (off, run) = (query(&key, "off"), query(&key, "run"));
        assert!(reg(&["delete", &key, "/f"]));
        assert_eq!(off, Some(vec![3, 0]));
        assert_eq!(run, Some(vec![0xe9, 0, 0, 0]));
    }

    #[test]
    fn paths_compare_without_case() {
        assert!(same_path(
            Path::new(r"C:\Users\Jane\AppData\Local\Programs\MeshLLM Tray\mesh-llm-tray.exe"),
            Path::new(r"c:\users\jane\appdata\local\programs\meshllm tray\MESH-LLM-TRAY.EXE"),
        ));
        assert!(!same_path(
            Path::new(r"C:\Users\Jane\Downloads\mesh-llm-tray.exe"),
            Path::new(r"C:\Users\Jane\AppData\Local\Programs\MeshLLM Tray\mesh-llm-tray.exe"),
        ));
    }

    #[test]
    fn installing_copies_the_running_exe_and_keeps_a_copy_already_there() {
        let dir = std::env::temp_dir().join(format!("mesh-llm-tray-test-{}", std::process::id()));
        let target = dir.join("nested").join(EXE_NAME);
        assert!(install_copy(&target));
        let current = std::env::current_exe().unwrap();
        assert_eq!(
            std::fs::metadata(&target).unwrap().len(),
            std::fs::metadata(&current).unwrap().len()
        );
        // Running from the copy itself installs nothing more.
        assert!(same_file(&target, &target));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn only_a_copy_from_an_older_version_is_replaced() {
        let dir = std::env::temp_dir().join(format!("mesh-llm-tray-old-{}", std::process::id()));
        let target = dir.join(EXE_NAME);
        let note = dir.join(VERSION_FILE);
        assert!(is_older(&target), "no copy yet");
        assert!(install_copy(&target));
        assert!(!is_older(&target), "just installed");
        let size = std::fs::metadata(&target).unwrap().len();
        std::fs::write(&note, format!("0.0.1 {size}")).unwrap();
        assert!(is_older(&target));
        std::fs::write(&note, format!("999.0.0 {size}")).unwrap();
        assert!(!is_older(&target), "a newer copy stays");
        // An older tray that copied itself over leaves the note of the last one.
        std::fs::write(&target, "another build").unwrap();
        assert!(is_older(&target));
        std::fs::remove_file(&note).unwrap();
        assert!(is_older(&target), "0.3.0 wrote no note");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(parts("0.9.0") < parts("0.10.0"));
        assert!(parts("0.3.0") < parts("0.4.0"));
        assert!(parts("0.4.0") >= parts("0.4.0"));
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_older_copy_is_not_reported_as_installed() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("mesh-llm-tray-lock-{}", std::process::id()));
        let target = dir.join(EXE_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&target, "old").unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ: no replacing, like a running exe
            .open(&target)
            .unwrap();
        assert!(!install_copy(&target));
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(!dir.join("mesh-llm-tray.exe.new").exists());
        drop(lock);
        assert!(install_copy(&target));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
