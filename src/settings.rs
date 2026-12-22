//! The tray's own settings, kept in `%APPDATA%\MeshLLM Tray\settings.json`
//! so a pause survives a restart of the tray or of Windows.

use crate::policy::Pause;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Choices offered for "away after", in minutes.
pub const AWAY_CHOICES: [u64; 3] = [5, 10, 30];
const DEFAULT_AWAY_MINS: u64 = 10;
/// Bounds for `game_quiet_secs`, the quiet time before an automatic game
/// mode ends; a value outside them keeps the default.
const GAME_QUIET_SECS: std::ops::RangeInclusive<u64> = 10..=3600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub pause: Pause,
    pub game_mode: bool,
    /// Start game mode when another program keeps the GPU busy.
    pub auto_game_mode: bool,
    /// The tray started the current game mode, so it ends it too.
    pub game_mode_by_tray: bool,
    /// Models game mode unloaded, to load back when it ends.
    pub game_models: Vec<String>,
    /// Seconds the GPU must stay quiet, with no game running, before an
    /// automatic game mode ends. Only set by editing the file.
    pub game_quiet_secs: u64,
    /// Programs the user said are no games, by file name.
    pub not_games: Vec<String>,
    pub pause_on_battery: bool,
    pub away_after_mins: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            pause: Pause::Off,
            game_mode: false,
            auto_game_mode: false,
            game_mode_by_tray: false,
            game_models: Vec::new(),
            game_quiet_secs: crate::policy::AUTO_GAME_QUIET.as_secs(),
            not_games: Vec::new(),
            pause_on_battery: true,
            away_after_mins: DEFAULT_AWAY_MINS,
        }
    }
}

impl Settings {
    pub fn away_after(&self) -> Duration {
        Duration::from_secs(self.away_after_mins * 60)
    }

    pub fn game_quiet(&self) -> Duration {
        Duration::from_secs(self.game_quiet_secs)
    }

    pub fn load() -> Self {
        path().map(|path| Self::read(&path)).unwrap_or_default()
    }

    /// The settings in the file at `path`. One that is there but does not read,
    /// after an edit by hand for instance, is kept aside: the next save would
    /// write the defaults over it, with the models still to load back.
    fn read(path: &Path) -> Self {
        let read = match std::fs::read(path) {
            // A name in another encoding costs that name, not the whole file.
            Ok(bytes) => Self::parse(&String::from_utf8_lossy(&bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(_) => None,
        };
        read.unwrap_or_else(|| {
            let aside = path.with_extension("broken.json");
            crate::log(if std::fs::copy(path, aside).is_ok() {
                "settings: settings.json does not read, kept as settings.broken.json: \
                 starting from the defaults"
            } else {
                "settings: settings.json does not read: starting from the defaults"
            });
            Self::default()
        })
    }

    /// True when the file was written.
    pub fn save(&self) -> bool {
        let Some(path) = path() else {
            return false;
        };
        write(&path, &self.to_json())
    }

    /// `None` when the text is no JSON. Unknown or missing fields keep their
    /// defaults, so an older or newer tray never fails on the file.
    fn parse(text: &str) -> Option<Self> {
        let mut settings = Self::default();
        // Notepad and PowerShell may save the file with a byte order mark.
        let text = text.trim_start_matches('\u{feff}');
        let value = serde_json::from_str::<Value>(text).ok()?;
        let names = |key| -> Option<Vec<String>> {
            let names = value.get(key)?.as_array()?.iter();
            Some(
                names
                    .filter_map(|name| Some(name.as_str()?.to_string()))
                    .collect(),
            )
        };
        settings.pause = match value.get("pause").and_then(Value::as_str) {
            Some("indefinite") => Pause::Indefinite,
            Some("until_away") => Pause::UntilAway,
            _ => Pause::Off,
        };
        settings.game_mode = value.get("game_mode").and_then(Value::as_bool) == Some(true);
        settings.auto_game_mode =
            value.get("auto_game_mode").and_then(Value::as_bool) == Some(true);
        settings.game_mode_by_tray = settings.game_mode
            && value.get("game_mode_by_tray").and_then(Value::as_bool) == Some(true);
        settings.game_models = names("game_models").unwrap_or_default();
        settings.not_games = names("not_games").unwrap_or_default();
        if let Some(secs) = value.get("game_quiet_secs").and_then(Value::as_u64)
            && GAME_QUIET_SECS.contains(&secs)
        {
            settings.game_quiet_secs = secs;
        }
        if let Some(on) = value.get("pause_on_battery").and_then(Value::as_bool) {
            settings.pause_on_battery = on;
        }
        if let Some(mins) = value.get("away_after_mins").and_then(Value::as_u64)
            && AWAY_CHOICES.contains(&mins)
        {
            settings.away_after_mins = mins;
        }
        Some(settings)
    }

    fn to_json(&self) -> String {
        let pause = match self.pause {
            Pause::Off => "off",
            Pause::Indefinite => "indefinite",
            Pause::UntilAway => "until_away",
        };
        let value = json!({
            "pause": pause,
            "game_mode": self.game_mode,
            "auto_game_mode": self.auto_game_mode,
            "game_mode_by_tray": self.game_mode_by_tray,
            "game_models": self.game_models,
            "game_quiet_secs": self.game_quiet_secs,
            "not_games": self.not_games,
            "pause_on_battery": self.pause_on_battery,
            "away_after_mins": self.away_after_mins,
        });
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }
}

fn path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        Path::new(&appdata)
            .join("MeshLLM Tray")
            .join("settings.json"),
    )
}

/// Write beside the file, then rename over it: a power cut leaves either the
/// old settings or the new ones, never half a file read back as the defaults.
fn write(path: &Path, text: &str) -> bool {
    let temp = path.with_extension("json.tmp");
    let write_temp = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()
    };
    path.parent()
        .is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
        && write_temp().is_ok()
        && std::fs::rename(&temp, path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Settings {
        Settings::parse(text).expect("valid JSON")
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = Settings {
            pause: Pause::UntilAway,
            game_mode: true,
            auto_game_mode: true,
            game_mode_by_tray: true,
            game_models: vec!["Qwen3-8B-Q4_K_M".into()],
            game_quiet_secs: 300,
            not_games: vec!["obs64.exe".into()],
            pause_on_battery: false,
            away_after_mins: 30,
        };
        assert_eq!(parse(&settings.to_json()), settings);
    }

    #[test]
    fn a_missing_file_gives_the_defaults() {
        let nowhere = std::env::temp_dir().join("mesh-llm-tray-no-such-folder");
        let settings = Settings::read(&nowhere.join("settings.json"));
        assert_eq!(settings, Settings::default());
        assert!(!nowhere.exists());
        assert_eq!(parse("{}"), Settings::default());
    }

    #[test]
    fn a_file_that_does_not_read_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!("mesh-llm-tray-broken-{}", std::process::id()));
        let file = dir.join("settings.json");
        // A comma left after the last name, as an edit by hand can.
        let edited = r#"{"game_models": ["a"], "not_games": ["obs64.exe",]}"#;
        assert!(write(&file, edited));
        let settings = Settings::read(&file);
        assert_eq!(settings, Settings::default());
        // The first click saves over it.
        assert!(write(&file, &settings.to_json()));
        let kept = std::fs::read_to_string(dir.join("settings.broken.json"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(kept.ok().as_deref(), Some(edited));
    }

    #[test]
    fn a_name_in_another_encoding_does_not_lose_the_rest() {
        let dir = std::env::temp_dir().join(format!("mesh-llm-tray-ansi-{}", std::process::id()));
        let file = dir.join("settings.json");
        std::fs::create_dir_all(&dir).unwrap();
        // PowerShell 5.1's Set-Content writes an accent as a single byte.
        let ansi = b"{\"game_models\": [\"a\"], \"not_games\": [\"jou\xe9.exe\"]}";
        std::fs::write(&file, ansi).unwrap();
        let settings = Settings::read(&file);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(settings.game_models, ["a"]);
    }

    #[test]
    fn a_file_saved_with_a_byte_order_mark_is_read() {
        let settings = parse("\u{feff}{\"pause\":\"indefinite\"}");
        assert_eq!(settings.pause, Pause::Indefinite);
    }

    #[test]
    fn unknown_values_fall_back_to_the_defaults() {
        let settings = parse(r#"{"pause":"later","away_after_mins":7,"extra":1}"#);
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn defaults_pause_on_battery_and_resume_after_ten_minutes_away() {
        let settings = Settings::default();
        assert!(settings.pause_on_battery);
        assert_eq!(settings.away_after(), Duration::from_secs(600));
    }

    #[test]
    fn automatic_game_mode_is_off_until_asked_for() {
        assert!(!Settings::default().auto_game_mode);
        // An older file without the keys keeps game mode as the user's own.
        let settings = parse(r#"{"game_mode":true}"#);
        assert!(settings.game_mode && !settings.game_mode_by_tray);
        // "Started by the tray" means nothing once game mode is over.
        let settings = parse(r#"{"game_mode":false,"game_mode_by_tray":true}"#);
        assert!(!settings.game_mode_by_tray);
    }

    #[test]
    fn the_game_quiet_delay_is_a_minute_unless_the_file_says_otherwise() {
        assert_eq!(Settings::default().game_quiet(), Duration::from_secs(60));
        assert_eq!(parse(r#"{"game_quiet_secs":300}"#).game_quiet_secs, 300);
        // Out of bounds keeps the default.
        assert_eq!(parse(r#"{"game_quiet_secs":2}"#).game_quiet_secs, 60);
        assert_eq!(parse(r#"{"game_quiet_secs":86400}"#).game_quiet_secs, 60);
    }

    #[test]
    fn saving_creates_the_folder() {
        let dir =
            std::env::temp_dir().join(format!("mesh-llm-tray-settings-{}", std::process::id()));
        let file = dir.join("nested").join("settings.json");
        assert!(write(&file, &Settings::default().to_json()));
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(parse(&text), Settings::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn a_save_that_fails_keeps_the_settings_already_there() {
        let dir = std::env::temp_dir().join(format!("mesh-llm-tray-atomic-{}", std::process::id()));
        let file = dir.join("settings.json");
        assert!(write(&file, "old"));
        assert!(write(&file, "new"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert!(!dir.join("settings.json.tmp").exists());
        // A folder in the way of the temporary file stops the write early.
        std::fs::create_dir(dir.join("settings.json.tmp")).unwrap();
        assert!(!write(&file, "newer"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
