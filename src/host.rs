//! What the tray reads about this PC: how long since the user last touched
//! the keyboard or mouse, and whether it runs on battery.
//!
//! The tray runs in the user's session, so `GetLastInputInfo` sees that
//! session's input, which a node started as a background task may not.

use std::time::Duration;

/// Time since the last keyboard or mouse input in this session.
#[cfg(windows)]
pub fn idle() -> Duration {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid LASTINPUTINFO with its size set.
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        // Unknown counts as present: never resume on a failed read.
        return Duration::ZERO;
    }
    // SAFETY: no arguments.
    let now = unsafe { GetTickCount() };
    idle_between(info.dwTime, now)
}

#[cfg(not(windows))]
pub fn idle() -> Duration {
    Duration::ZERO
}

/// Both are 32-bit millisecond tick counts, which wrap every 49.7 days.
fn idle_between(last_input: u32, now: u32) -> Duration {
    Duration::from_millis(u64::from(now.wrapping_sub(last_input)))
}

/// Whether the PC runs on battery right now. A desktop, or a status Windows
/// cannot read, counts as plugged in.
#[cfg(windows)]
pub fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    // SAFETY: SYSTEM_POWER_STATUS is plain data; all zeroes is a valid value.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: `status` is a valid, writable SYSTEM_POWER_STATUS.
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return false;
    }
    unplugged(status.ACLineStatus)
}

#[cfg(not(windows))]
pub fn on_battery() -> bool {
    false
}

/// `ACLineStatus`: 0 offline, 1 online, 255 unknown.
fn unplugged(ac_line_status: u8) -> bool {
    ac_line_status == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_time_survives_the_tick_count_wrapping() {
        assert_eq!(idle_between(1_000, 61_000), Duration::from_secs(60));
        assert_eq!(idle_between(u32::MAX - 999, 1_000), Duration::from_secs(2));
    }

    #[test]
    fn only_an_offline_ac_line_means_battery() {
        assert!(unplugged(0));
        assert!(!unplugged(1));
        assert!(!unplugged(255));
    }

    #[test]
    fn this_session_reads_without_failing() {
        // No assertion on the values: CI runners have no user at the keyboard.
        let _ = idle();
        let _ = on_battery();
    }
}
