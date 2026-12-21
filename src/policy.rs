//! When the tray asks the node to stop taking work: pure decisions, no I/O,
//! so every case is a unit test.

use std::time::Duration;

/// The pause the user picked from the menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pause {
    #[default]
    Off,
    /// Until the user resumes it.
    Indefinite,
    /// Until nobody has touched the keyboard or mouse for a while.
    UntilAway,
}

/// Why the node is held paused; the highest priority one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    GameMode,
    Paused,
    UntilAway,
    OnBattery,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::GameMode => "Game mode: models unloaded",
            Reason::Paused => "Paused",
            Reason::UntilAway => "Paused until you are away",
            Reason::OnBattery => "Paused on battery",
        }
    }
}

/// What the tray knows on one poll.
#[derive(Clone, Copy, Debug)]
pub struct Inputs {
    pub pause: Pause,
    /// The models are unloaded so a game gets the GPU.
    pub game_mode: bool,
    pub pause_on_battery: bool,
    pub on_battery: bool,
    /// Time since the last keyboard or mouse input in this session.
    pub idle: Duration,
    /// Idle time after which "until away" ends.
    pub away_after: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// Why the node should not take work now; `None` lets it run.
    pub hold: Option<Reason>,
    /// The user has been away long enough: "until away" is over.
    pub end_until_away: bool,
}

pub fn decide(inputs: Inputs) -> Decision {
    let end_until_away = inputs.pause == Pause::UntilAway && inputs.idle >= inputs.away_after;
    let pause = if end_until_away {
        Pause::Off
    } else {
        inputs.pause
    };
    let hold = match pause {
        _ if inputs.game_mode => Some(Reason::GameMode),
        Pause::Indefinite => Some(Reason::Paused),
        Pause::UntilAway => Some(Reason::UntilAway),
        Pause::Off if inputs.pause_on_battery && inputs.on_battery => Some(Reason::OnBattery),
        Pause::Off => None,
    };
    Decision {
        hold,
        end_until_away,
    }
}

/// What game mode asks of the node's local models on one poll.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GamePlan {
    pub unload: Vec<String>,
    pub load: Vec<String>,
    /// The models still to see loaded again once game mode ends.
    pub remember: Vec<String>,
}

/// In game mode, unload whatever is loaded, including models the node
/// loads again after a restart, and remember them all. Out of it, load back
/// the remembered models, and forget each one only once the node lists it
/// again, so a load that fails or is slow gets asked for again.
pub fn game_plan(game_mode: bool, loaded: &[String], remembered: &[String]) -> GamePlan {
    if game_mode {
        let mut remember = remembered.to_vec();
        for model in loaded {
            if !remember.contains(model) {
                remember.push(model.clone());
            }
        }
        GamePlan {
            unload: loaded.to_vec(),
            load: Vec::new(),
            remember,
        }
    } else {
        let missing = missing(loaded, remembered);
        GamePlan {
            unload: Vec::new(),
            load: missing.clone(),
            remember: missing,
        }
    }
}

/// The remembered models the node does not list yet. A model loaded from a
/// file comes back under another `local-gguf/sha256-...` name, so such a
/// loaded model that matches nothing remembered stands for one missing
/// `local-gguf/` model: when there are at least as many, those are back.
fn missing(loaded: &[String], remembered: &[String]) -> Vec<String> {
    let is_gguf = |name: &str| name.to_ascii_lowercase().starts_with("local-gguf/");
    let missing: Vec<String> = remembered
        .iter()
        .filter(|model| !loaded.iter().any(|name| same_model(name, model)))
        .cloned()
        .collect();
    let unknown_gguf = loaded
        .iter()
        .filter(|name| is_gguf(name) && !remembered.iter().any(|model| same_model(name, model)))
        .count();
    let missing_gguf = missing.iter().filter(|model| is_gguf(model)).count();
    if unknown_gguf >= missing_gguf {
        missing
            .into_iter()
            .filter(|model| !is_gguf(model))
            .collect()
    } else {
        missing
    }
}

/// Whether two names the node gave stand for the same model: equal once
/// case, folders and a `.gguf` suffix are left aside, or one a shortened
/// `sha256-` id of the other.
fn same_model(a: &str, b: &str) -> bool {
    fn key(name: &str) -> String {
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let base = base.to_ascii_lowercase();
        base.strip_suffix(".gguf").unwrap_or(&base).to_string()
    }
    let (a, b) = (key(a), key(b));
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    short.starts_with("sha256-") && short.len() >= 15 && long.starts_with(short.as_str())
}

/// After this many loads that did not bring a model back, game mode stops
/// asking and the menu says no model is loaded.
pub const LOAD_ATTEMPTS: u32 = 5;

/// How long another program must keep the GPU busy before automatic game
/// mode starts: two polls, so a loading screen or a short benchmark spike in
/// a browser does not unload the models.
pub const AUTO_GAME_AFTER: Duration = Duration::from_secs(6);
/// How long the GPU must stay quiet before automatic game mode ends, unless
/// the settings say otherwise: a game between two matches or in a menu must
/// not reload the models.
pub const AUTO_GAME_QUIET: Duration = Duration::from_secs(60);

/// What the tray knows for automatic game mode on one poll.
#[derive(Clone, Copy, Debug)]
pub struct AutoInputs {
    /// "Game mode when a game uses the GPU" is ticked.
    pub enabled: bool,
    pub game_mode: bool,
    /// Game mode is on because the tray started it, not the user.
    pub started_by_tray: bool,
    /// False after the user ended an automatic game mode by hand, until the
    /// GPU goes quiet, so the game still running does not start it again.
    pub armed: bool,
    /// The GPU reading: how long another program has kept it busy, or how
    /// long it has been quiet. `None` when it could not be read.
    pub gpu: Option<Gpu>,
    /// A game is running for sure: a program from a game library, or a
    /// game in exclusive full screen. It starts game mode at once, before
    /// the game fills the GPU memory, and keeps it on while the game runs,
    /// even when the GPU is quiet in a menu.
    pub game_running: bool,
    /// How long ago the game that was running for sure exited, `None` when
    /// there was none. It ends game mode when the GPU cannot be read.
    pub game_gone_for: Option<Duration>,
    /// How long the GPU must stay quiet, with no game running, before an
    /// automatic game mode ends.
    pub quiet_after: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gpu {
    BusyFor(Duration),
    QuietFor(Duration),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoStep {
    Stay,
    Start,
    End,
}

/// Start game mode once a game has held the GPU for a while, and end it once
/// the GPU has been quiet for a while, only when the tray started it. A game
/// mode the user turned on by hand is theirs to end.
pub fn auto_game(inputs: AutoInputs) -> AutoStep {
    if inputs.game_mode {
        if !inputs.started_by_tray {
            return AutoStep::Stay;
        }
        if !inputs.enabled {
            return AutoStep::End;
        }
        if inputs.game_running {
            return AutoStep::Stay;
        }
        return match inputs.gpu {
            Some(Gpu::QuietFor(quiet)) if quiet >= inputs.quiet_after => AutoStep::End,
            None if inputs
                .game_gone_for
                .is_some_and(|gone| gone >= inputs.quiet_after) =>
            {
                AutoStep::End
            }
            _ => AutoStep::Stay,
        };
    }
    if !inputs.enabled || !inputs.armed {
        return AutoStep::Stay;
    }
    match inputs.gpu {
        _ if inputs.game_running => AutoStep::Start,
        Some(Gpu::BusyFor(busy)) if busy >= AUTO_GAME_AFTER => AutoStep::Start,
        _ => AutoStep::Stay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn inputs(pause: Pause) -> Inputs {
        Inputs {
            pause,
            game_mode: false,
            pause_on_battery: true,
            on_battery: false,
            idle: Duration::ZERO,
            away_after: 10 * MIN,
        }
    }

    #[test]
    fn nothing_set_lets_the_node_run() {
        let decision = decide(inputs(Pause::Off));
        assert_eq!(decision.hold, None);
        assert!(!decision.end_until_away);
    }

    #[test]
    fn an_indefinite_pause_holds_however_long_the_user_is_away() {
        let mut i = inputs(Pause::Indefinite);
        i.idle = 1000 * MIN;
        assert_eq!(decide(i).hold, Some(Reason::Paused));
        assert!(!decide(i).end_until_away);
    }

    #[test]
    fn until_away_holds_while_the_user_is_active() {
        let mut i = inputs(Pause::UntilAway);
        i.idle = 9 * MIN;
        assert_eq!(decide(i).hold, Some(Reason::UntilAway));
        assert!(!decide(i).end_until_away);
    }

    #[test]
    fn until_away_ends_once_the_user_has_been_idle_long_enough() {
        let mut i = inputs(Pause::UntilAway);
        i.idle = 10 * MIN;
        let decision = decide(i);
        assert_eq!(decision.hold, None);
        assert!(decision.end_until_away);
    }

    #[test]
    fn battery_pauses_only_when_the_setting_is_on() {
        let mut i = inputs(Pause::Off);
        i.on_battery = true;
        assert_eq!(decide(i).hold, Some(Reason::OnBattery));
        i.pause_on_battery = false;
        assert_eq!(decide(i).hold, None);
    }

    #[test]
    fn a_manual_pause_outranks_the_battery() {
        let mut i = inputs(Pause::Indefinite);
        i.on_battery = true;
        assert_eq!(decide(i).hold, Some(Reason::Paused));
        i.pause = Pause::UntilAway;
        assert_eq!(decide(i).hold, Some(Reason::UntilAway));
    }

    #[test]
    fn on_battery_the_node_stays_paused_after_until_away_ends() {
        let mut i = inputs(Pause::UntilAway);
        i.on_battery = true;
        i.idle = 30 * MIN;
        let decision = decide(i);
        assert!(decision.end_until_away);
        assert_eq!(decision.hold, Some(Reason::OnBattery));
    }

    #[test]
    fn game_mode_outranks_every_pause() {
        for pause in [Pause::Off, Pause::Indefinite, Pause::UntilAway] {
            let mut i = inputs(pause);
            i.game_mode = true;
            i.on_battery = true;
            assert_eq!(decide(i).hold, Some(Reason::GameMode), "{pause:?}");
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn game_mode_unloads_and_remembers_what_is_loaded() {
        let plan = game_plan(true, &names(&["a", "b"]), &[]);
        assert_eq!(plan.unload, names(&["a", "b"]));
        assert_eq!(plan.remember, names(&["a", "b"]));
        assert!(plan.load.is_empty());
    }

    #[test]
    fn a_model_reloaded_during_game_mode_is_unloaded_again_and_kept_once() {
        let plan = game_plan(true, &names(&["a"]), &names(&["a", "b"]));
        assert_eq!(plan.unload, names(&["a"]));
        assert_eq!(plan.remember, names(&["a", "b"]));
    }

    #[test]
    fn leaving_game_mode_loads_back_only_what_is_missing() {
        let plan = game_plan(false, &names(&["b"]), &names(&["a", "b"]));
        assert_eq!(plan.load, names(&["a"]));
        assert!(plan.unload.is_empty());
        // Kept until the node lists it again.
        assert_eq!(plan.remember, names(&["a"]));
    }

    #[test]
    fn a_load_that_failed_is_asked_for_again() {
        let first = game_plan(false, &[], &names(&["a"]));
        assert_eq!(first.load, names(&["a"]));
        // Next poll: still nothing loaded, so the model is still remembered.
        let again = game_plan(false, &[], &first.remember);
        assert_eq!(again.load, names(&["a"]));
        assert_eq!(again.remember, names(&["a"]));
    }

    #[test]
    fn a_model_back_in_the_runtime_is_forgotten() {
        let plan = game_plan(false, &names(&["a", "b"]), &names(&["a", "b"]));
        assert_eq!(plan, GamePlan::default());
    }

    #[test]
    fn a_gguf_model_back_under_another_name_counts_as_back() {
        // Seen on MeshLLM 0.81.0: unloaded as the full sha256 name, it comes
        // back under a short one that is not even a prefix of it.
        let plan = game_plan(
            false,
            &names(&["local-gguf/sha256-8465627f3328b215"]),
            &names(&[
                "local-gguf/sha256-9465e63a22add5354d9bb4b99e90117043c7124007664907259bd16d043bb031",
            ]),
        );
        assert_eq!(plan, GamePlan::default());
    }

    #[test]
    fn another_loaded_model_does_not_hide_a_failed_load() {
        let plan = game_plan(
            false,
            &names(&["local-gguf/sha256-8465627f3328b215"]),
            &names(&["Qwen3-8B-Q4_K_M"]),
        );
        assert_eq!(plan.load, names(&["Qwen3-8B-Q4_K_M"]));
    }

    #[test]
    fn names_match_without_case_folders_or_suffix() {
        assert!(same_model("Qwen3-0.6B-Q8_0", "qwen3-0.6b-q8_0.gguf"));
        assert!(same_model("local-gguf/Qwen3-0.6B-Q8_0", "Qwen3-0.6B-Q8_0"));
        assert!(same_model(
            "local-gguf/sha256-0123456789ab",
            "sha256-0123456789abcdef0123456789abcdef"
        ));
        assert!(!same_model("Qwen3-0.6B-Q8_0", "Qwen3-8B-Q4_K_M"));
        assert!(!same_model("sha256-0", "sha256-0123456789ab"));
    }

    #[test]
    fn one_unknown_gguf_model_does_not_stand_for_two_missing_ones() {
        let plan = game_plan(
            false,
            &names(&["local-gguf/sha256-1111111111111111"]),
            &names(&["local-gguf/sha256-aaaa", "local-gguf/sha256-bbbb"]),
        );
        assert_eq!(plan.load.len(), 2);
    }

    #[test]
    fn outside_game_mode_with_nothing_remembered_nothing_happens() {
        assert_eq!(game_plan(false, &names(&["a"]), &[]), GamePlan::default());
    }
}

#[cfg(test)]
mod auto_game_tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    fn off() -> AutoInputs {
        AutoInputs {
            enabled: true,
            game_mode: false,
            started_by_tray: false,
            armed: true,
            gpu: Some(Gpu::QuietFor(Duration::ZERO)),
            game_running: false,
            game_gone_for: None,
            quiet_after: AUTO_GAME_QUIET,
        }
    }

    fn running() -> AutoInputs {
        AutoInputs {
            game_mode: true,
            started_by_tray: true,
            ..off()
        }
    }

    #[test]
    fn a_game_that_holds_the_gpu_starts_game_mode() {
        let mut i = off();
        i.gpu = Some(Gpu::BusyFor(3 * SEC));
        assert_eq!(auto_game(i), AutoStep::Stay);
        i.gpu = Some(Gpu::BusyFor(AUTO_GAME_AFTER));
        assert_eq!(auto_game(i), AutoStep::Start);
    }

    #[test]
    fn nothing_starts_when_it_is_off_disarmed_or_unreadable() {
        let busy = Some(Gpu::BusyFor(60 * SEC));
        assert_eq!(
            auto_game(AutoInputs {
                enabled: false,
                gpu: busy,
                ..off()
            }),
            AutoStep::Stay
        );
        assert_eq!(
            auto_game(AutoInputs {
                armed: false,
                gpu: busy,
                ..off()
            }),
            AutoStep::Stay
        );
        assert_eq!(auto_game(AutoInputs { gpu: None, ..off() }), AutoStep::Stay);
    }

    #[test]
    fn it_ends_only_after_the_gpu_stays_quiet() {
        let mut i = running();
        i.gpu = Some(Gpu::BusyFor(600 * SEC));
        assert_eq!(auto_game(i), AutoStep::Stay);
        i.gpu = Some(Gpu::QuietFor(30 * SEC));
        assert_eq!(auto_game(i), AutoStep::Stay);
        // An unreadable GPU never reloads the models in the middle of a game.
        i.gpu = None;
        assert_eq!(auto_game(i), AutoStep::Stay);
        i.gpu = Some(Gpu::QuietFor(AUTO_GAME_QUIET));
        assert_eq!(auto_game(i), AutoStep::End);
    }

    #[test]
    fn a_known_game_that_exited_ends_it_even_when_the_gpu_is_unreadable() {
        let mut i = running();
        i.gpu = None;
        i.game_gone_for = Some(30 * SEC);
        assert_eq!(auto_game(i), AutoStep::Stay);
        i.game_gone_for = Some(AUTO_GAME_QUIET);
        assert_eq!(auto_game(i), AutoStep::End);
        // A busy GPU still wins: another game may be running.
        i.gpu = Some(Gpu::BusyFor(SEC));
        assert_eq!(auto_game(i), AutoStep::Stay);
    }

    #[test]
    fn game_mode_set_by_hand_is_left_alone() {
        let manual = AutoInputs {
            started_by_tray: false,
            gpu: Some(Gpu::QuietFor(3600 * SEC)),
            ..running()
        };
        assert_eq!(auto_game(manual), AutoStep::Stay);
        assert_eq!(
            auto_game(AutoInputs {
                enabled: false,
                ..manual
            }),
            AutoStep::Stay
        );
    }

    #[test]
    fn a_game_from_a_library_starts_game_mode_at_once() {
        let i = AutoInputs {
            game_running: true,
            gpu: Some(Gpu::QuietFor(600 * SEC)),
            ..off()
        };
        assert_eq!(auto_game(i), AutoStep::Start);
        // Even when the GPU cannot be read.
        assert_eq!(auto_game(AutoInputs { gpu: None, ..i }), AutoStep::Start);
    }

    #[test]
    fn a_running_game_does_not_start_game_mode_when_off_or_disarmed() {
        let i = AutoInputs {
            game_running: true,
            ..off()
        };
        assert_eq!(
            auto_game(AutoInputs {
                enabled: false,
                ..i
            }),
            AutoStep::Stay
        );
        assert_eq!(auto_game(AutoInputs { armed: false, ..i }), AutoStep::Stay);
    }

    #[test]
    fn a_game_quiet_in_its_menu_keeps_game_mode_on() {
        let i = AutoInputs {
            game_running: true,
            gpu: Some(Gpu::QuietFor(3600 * SEC)),
            ..running()
        };
        assert_eq!(auto_game(i), AutoStep::Stay);
        // Once it exits, the quiet delay applies.
        assert_eq!(
            auto_game(AutoInputs {
                game_running: false,
                ..i
            }),
            AutoStep::End
        );
    }

    #[test]
    fn the_quiet_delay_comes_from_the_settings() {
        let i = AutoInputs {
            quiet_after: 300 * SEC,
            gpu: Some(Gpu::QuietFor(AUTO_GAME_QUIET)),
            ..running()
        };
        assert_eq!(auto_game(i), AutoStep::Stay);
        assert_eq!(
            auto_game(AutoInputs {
                gpu: Some(Gpu::QuietFor(300 * SEC)),
                ..i
            }),
            AutoStep::End
        );
    }

    #[test]
    fn turning_the_option_off_ends_the_game_mode_it_started() {
        let i = AutoInputs {
            enabled: false,
            gpu: Some(Gpu::BusyFor(60 * SEC)),
            ..running()
        };
        assert_eq!(auto_game(i), AutoStep::End);
    }
}
