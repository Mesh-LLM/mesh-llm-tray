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
    /// The models to load again when game mode ends.
    pub remember: Vec<String>,
}

/// In game mode, unload whatever is loaded, including models the node
/// loads again after a restart, and remember them all. Out of it, load back
/// the remembered models that are not loaded yet, once.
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
        GamePlan {
            unload: Vec::new(),
            load: remembered
                .iter()
                .filter(|model| !loaded.contains(model))
                .cloned()
                .collect(),
            remember: Vec::new(),
        }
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
        assert!(plan.remember.is_empty());
    }

    #[test]
    fn outside_game_mode_with_nothing_remembered_nothing_happens() {
        assert_eq!(game_plan(false, &names(&["a"]), &[]), GamePlan::default());
    }
}
