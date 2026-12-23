//! When the tray asks the node to stop taking work: pure decisions, no I/O,
//! so every case is a unit test.

use std::collections::HashMap;
use std::time::{Duration, Instant};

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

/// Whether the tray still has a hold of its own to lift after a poll. One it
/// could not lift is tried again on the next poll.
pub fn still_to_lift(want: bool, was_held: bool, lifted: bool) -> bool {
    want || (was_held && !lifted)
}

/// Whether the node stays held once the tray has quit: only when the user
/// asked for it with no end in sight, or for a game mode that stays on. Nobody
/// would be left to see the user go away or the PC plugged in again.
pub fn holds_without_the_tray(pause: Pause, game_mode: bool) -> bool {
    game_mode || pause == Pause::Indefinite
}

/// A model the node lists as its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    /// The name `mesh-llm load` takes.
    pub name: String,
    /// What `mesh-llm unload` takes: this very instance when the node names
    /// it, since a name two instances share is refused.
    pub target: String,
    /// On its way out: still listed, but as good as gone.
    pub leaving: bool,
}

/// What game mode asks of the node's local models on one poll.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GamePlan {
    pub unload: Vec<Model>,
    pub load: Vec<String>,
    /// The models still to see loaded again once game mode ends.
    pub remember: Vec<String>,
}

/// In game mode, unload whatever is loaded, including models the node
/// loads again after a restart, and remember them all. Out of it, load back
/// the remembered models, and forget each one only once the node lists it
/// again, so a load that fails or is slow gets asked for again. A model still
/// leaving is neither back nor ready to be loaded: it has to be gone first.
pub fn game_plan(game_mode: bool, models: &[Model], remembered: &[String]) -> GamePlan {
    let missing = missing(models, remembered);
    if game_mode {
        let mut remember = remembered.to_vec();
        // One that came back under another name is kept under that one only.
        remember.retain(|name| {
            missing.contains(name) || models.iter().any(|model| model.name == *name)
        });
        for model in models {
            if !remember.contains(&model.name) {
                remember.push(model.name.clone());
            }
        }
        GamePlan {
            unload: models
                .iter()
                .filter(|model| !model.leaving)
                .cloned()
                .collect(),
            load: Vec::new(),
            remember,
        }
    } else {
        let mut load = missing.clone();
        load.retain(|name| !models.iter().any(|model| same_model(&model.name, name)));
        GamePlan {
            unload: Vec::new(),
            load,
            remember: missing,
        }
    }
}

/// The remembered models the node does not list, those on their way out
/// included. A model loaded from a file comes back under another
/// `local-gguf/sha256-...` name, so such a loaded model that matches nothing
/// remembered stands for one missing `local-gguf/` model: when there are at
/// least as many, those are back.
pub fn missing(models: &[Model], remembered: &[String]) -> Vec<String> {
    let loaded: Vec<&str> = models
        .iter()
        .filter(|model| !model.leaving)
        .map(|model| model.name.as_str())
        .collect();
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

/// How long after an unload the node refused before game mode asks again.
const UNLOAD_RETRY: Duration = Duration::from_secs(30);
/// The same for a load.
const LOAD_RETRY: Duration = Duration::from_secs(60);
/// After this many loads that did not bring a model back, game mode stops
/// asking and the menu says no model is loaded.
const LOAD_ATTEMPTS: u32 = 5;
/// `mesh-llm load` and `unload` stop waiting for the node after 30 seconds. A
/// command that failed near that without the node's answer says nothing about
/// the node, which keeps the request and carries it out when its turn comes.
const GAVE_UP_WAITING: Duration = Duration::from_secs(25);
/// How long the node gets to finish such a request before it counts as lost.
const NODE_PATIENCE: Duration = Duration::from_secs(600);

/// What `mesh-llm load` and `unload` print when the node answered with a
/// refusal, and only then. A refusal can take as long as a load: the node reads
/// the model before the GPU turns it down.
const REFUSALS: [&str; 2] = [
    "Failed to load runtime model",
    "Failed to unload runtime model",
];

/// Whether a command that ended brings the node's own answer. `output` is what
/// it printed.
pub fn answered(success: bool, took: Duration, output: &str) -> bool {
    success || took < GAVE_UP_WAITING || REFUSALS.iter().any(|text| output.contains(text))
}

/// Whether a load failed because the GPU gave the node no memory. `output` is
/// what the command printed, with the reason llama.cpp gave.
pub fn refused_for_gpu_memory(output: &str) -> bool {
    output.contains("cudaMalloc failed")
}

/// An NVIDIA card, as another program than the node sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    /// Since the card last started, with the PC or with its driver.
    pub up_for: Duration,
    pub total_mib: u64,
    pub free_mib: u64,
}

/// Whether a node refused GPU memory has lost its card: the card started again
/// after the node did, as an update of its driver makes it, and at least half of
/// it is free. The node keeps its old access to the card, which gets no memory
/// any more, until it ends. Free memory alone proves nothing: Windows also
/// refuses it when the PC runs out of virtual memory, and a restart changes
/// nothing to that.
pub fn lost_its_card(node_age: Duration, cards: &[Card]) -> bool {
    cards.iter().any(|card| {
        card.up_for + Duration::from_secs(5) < node_age && card.free_mib * 2 >= card.total_mib
    })
}

/// How long a node says nothing before the menu stops calling it running.
pub const SILENT_AFTER: Duration = Duration::from_secs(60);
/// How long before the tray may take it for frozen.
const FROZEN_AFTER: Duration = Duration::from_secs(600);
/// The longest time between two polls of a node that says nothing. One takes 7
/// seconds, the waits for its answers included.
const LONGEST_POLL: Duration = Duration::from_secs(30);
/// How long after it restarted a frozen node the tray leaves another one.
const RESTART_AGAIN_AFTER: Duration = Duration::from_secs(24 * 3600);

/// How long a node has said nothing, as the polls saw it.
#[derive(Clone, Copy, Debug)]
pub struct Silence {
    from: Instant,
    to: Instant,
}

impl Silence {
    pub fn starts(now: Instant) -> Self {
        Self { from: now, to: now }
    }

    /// One more poll without an answer. False when the last one is too old for
    /// the time since to count: the PC slept, or could not even run the tray.
    pub fn goes_on(&mut self, now: Instant) -> bool {
        let polled = now.saturating_duration_since(self.to) <= LONGEST_POLL;
        self.to = now;
        polled
    }

    pub fn lasted(&self) -> Duration {
        self.to.saturating_duration_since(self.from)
    }
}

/// What the tray knows of a node that says nothing.
#[derive(Clone, Copy, Debug)]
pub struct Unanswering {
    /// How long a request has waited for an answer on both of its ports.
    pub waited: Duration,
    /// The processor time it has used meanwhile.
    pub cpu: Duration,
    /// Paused, in game mode, or being stopped.
    pub held: bool,
    /// A game or another program keeps the GPU busy.
    pub game: bool,
    /// A load or an unload was sent to it and has not ended.
    pub asked: bool,
    /// How long ago the tray last restarted a frozen node.
    pub restarted: Option<Duration>,
}

/// Whether a node is frozen for good, and the tray may restart it. One that
/// works uses the processor, and a slow one ends up answering.
pub fn restarts_frozen(node: Unanswering) -> bool {
    node.waited >= FROZEN_AFTER
        && node.cpu * 100 < node.waited
        && !node.held
        && !node.game
        && !node.asked
        && node.restarted.is_none_or(|ago| ago >= RESTART_AGAIN_AFTER)
}

/// Why the tray restarts a node by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// It lost the GPU.
    Gpu,
    /// It no longer answered.
    Frozen,
}

/// What became of a node the tray had to restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The tray told it to end, and it has not exited yet.
    Ending,
    /// The tray ended it and started it again. `again` once it needs no second
    /// start: it has had it, or it came.
    Restarting { again: bool },
    /// Its models are back.
    Done,
    /// They are not.
    Failed,
    /// Not the tray's to start again.
    ByHand,
}

impl Recovery {
    /// Whether the tray may restart the node, which it tries only once: after a
    /// restart that worked, only a card that starts again asks for another.
    pub fn may_restart(recovery: Option<Self>) -> bool {
        matches!(recovery, None | Some(Self::Done))
    }
}

/// What the tray sees of a node it started again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Nothing holds the console port.
    Nobody,
    /// It starts, or loads its models.
    Busy,
    /// The models are back.
    Models,
    /// It runs, and the tray gave up on its models.
    NoModel,
}

/// Where a node that takes its time to exit stands, `since` it was told to: it
/// is started again once it has gone. A process gives back all its memory first,
/// which takes long on a PC that has none left. After a while, whoever ends it
/// is not the tray any more.
pub fn follow_end(since: Duration, seen: Seen) -> Recovery {
    match seen {
        _ if since >= NODE_PATIENCE => Recovery::ByHand,
        Seen::Nobody => Recovery::Restarting { again: false },
        Seen::Models | Seen::NoModel | Seen::Busy => Recovery::Ending,
    }
}

/// How long after a start that brought nothing the tray starts the node again.
const START_PATIENCE: Duration = Duration::from_secs(60);

/// Where a restart stands, `since` the last start. A start the Task Scheduler
/// ignored, its task still ending, is worth one more; it ignores that one too
/// when the node is only slow to take its port. A node that came and left is not
/// started again: someone stopped it, or its service host starts it by itself.
/// One that has just started lists no model yet: only one that stays so has
/// failed.
pub fn follow_restart(again: bool, since: Duration, seen: Seen) -> Recovery {
    match seen {
        Seen::Models => Recovery::Done,
        Seen::Nobody | Seen::NoModel if since >= NODE_PATIENCE => Recovery::Failed,
        Seen::Nobody if since < START_PATIENCE => Recovery::Restarting { again },
        Seen::Nobody | Seen::NoModel | Seen::Busy => Recovery::Restarting { again: true },
    }
}

/// A load or an unload sent to the node.
#[derive(Clone, Copy, Debug)]
pub struct Asked {
    /// Since the last time it was sent.
    pub ago: Duration,
    pub tries: u32,
    /// The node said how it went, see [`answered`].
    pub answered: bool,
}

impl Asked {
    /// The node may still be working on it.
    pub fn pending(self) -> bool {
        !self.answered && self.ago < NODE_PATIENCE
    }

    /// For a model still listed: unloading it did not work, now or before.
    pub fn failed(self) -> bool {
        self.answered || self.tries > 1
    }

    /// It did not bring what was asked, and may be sent again: never while
    /// pending, or the node would do the same work twice.
    fn due(self, retry: Duration) -> bool {
        !self.pending() && self.ago >= retry
    }
}

pub fn ask_unload(asked: Option<Asked>) -> bool {
    asked.is_none_or(|asked| asked.due(UNLOAD_RETRY))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskLoad {
    Now,
    Wait,
    GiveUp,
}

pub fn ask_load(asked: Option<Asked>) -> AskLoad {
    match asked {
        Some(asked) if !asked.due(LOAD_RETRY) => AskLoad::Wait,
        Some(asked) if asked.tries >= LOAD_ATTEMPTS => AskLoad::GiveUp,
        _ => AskLoad::Now,
    }
}

/// How long Stop lets the node finish its requests: as long as the node itself
/// gives them when it unloads a model.
pub const STOP_PATIENCE: Duration = Duration::from_secs(30);

/// What Stop does on one poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopStep {
    /// Unload these: the node gives a model no new request, and lets those it
    /// is answering finish.
    Unload(Vec<Model>),
    Wait,
    /// End the node.
    End,
}

/// `models` is `None` when the node does not answer, and `unloads` what it was
/// asked to unload.
pub fn stop_step(
    since: Duration,
    models: Option<&[Model]>,
    unloads: &HashMap<String, Asked>,
) -> StopStep {
    if since >= STOP_PATIENCE {
        return StopStep::End;
    }
    let Some(models) = models else {
        // Too busy for one poll, or stuck: only worth waiting for an unload.
        return if unloads.values().any(|asked| asked.pending()) {
            StopStep::Wait
        } else {
            StopStep::End
        };
    };
    let ask: Vec<Model> = models
        .iter()
        .filter(|model| !model.leaving && !unloads.contains_key(&model.target))
        .cloned()
        .collect();
    if !ask.is_empty() {
        StopStep::Unload(ask)
    } else if models.iter().any(|model| model.leaving) {
        StopStep::Wait
    } else {
        // All gone, or the node refused to unload the rest.
        StopStep::End
    }
}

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
    /// False after the user ended a game mode by hand, until the game is
    /// over, so the game still running does not start it again.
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

/// Whether the game is over: none runs, and the GPU has been quiet for long
/// enough that this is no loading screen or menu. When the GPU cannot be read,
/// only a game that was running for sure can be seen to end.
pub fn game_over(inputs: &AutoInputs) -> bool {
    if inputs.game_running {
        return false;
    }
    let quiet = match inputs.gpu {
        Some(Gpu::QuietFor(quiet)) => Some(quiet),
        Some(Gpu::BusyFor(_)) => None,
        None => inputs.game_gone_for,
    };
    quiet.is_some_and(|quiet| quiet >= inputs.quiet_after)
}

/// Whether a game is on for sure: one runs, or another program has kept the
/// GPU busy long enough.
pub fn game_on(inputs: &AutoInputs) -> bool {
    inputs.game_running || matches!(inputs.gpu, Some(Gpu::BusyFor(busy)) if busy >= AUTO_GAME_AFTER)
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
        return if game_over(&inputs) {
            AutoStep::End
        } else {
            AutoStep::Stay
        };
    }
    if inputs.enabled && inputs.armed && game_on(&inputs) {
        AutoStep::Start
    } else {
        AutoStep::Stay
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
    fn stop_waits_for_the_requests_to_finish_and_no_longer() {
        let model = |target: &str, leaving| Model {
            name: "m".into(),
            target: target.into(),
            leaving,
        };
        let asked = |answered| Asked {
            ago: Duration::from_secs(1),
            tries: 1,
            answered,
        };
        let step = |secs, models: Option<&[Model]>, unloads: &HashMap<String, Asked>| {
            stop_step(Duration::from_secs(secs), models, unloads)
        };
        let ready = [model("1", false), model("2", false)];
        let none = HashMap::new();
        assert_eq!(
            step(0, Some(&ready), &none),
            StopStep::Unload(ready.to_vec())
        );
        // One is gone, the other still answers a request.
        let sent = HashMap::from([("1".into(), asked(true)), ("2".into(), asked(false))]);
        let busy = [model("2", true)];
        assert_eq!(step(5, Some(&busy), &sent), StopStep::Wait);
        assert_eq!(step(5, None, &sent), StopStep::Wait);
        assert_eq!(step(6, Some(&[]), &sent), StopStep::End);
        // The time is up, whatever still runs.
        assert_eq!(step(30, Some(&busy), &sent), StopStep::End);
        assert_eq!(step(30, None, &sent), StopStep::End);
        assert_eq!(step(30, Some(&ready), &none), StopStep::End);
        // One that was still loading at the click.
        let late = [model("2", true), model("3", false)];
        assert_eq!(
            step(7, Some(&late), &sent),
            StopStep::Unload(vec![model("3", false)])
        );
        // One the node refuses to unload does not hold the rest up.
        let refused = HashMap::from([("2".into(), asked(true))]);
        assert_eq!(step(7, Some(&[model("2", false)]), &refused), StopStep::End);
    }

    #[test]
    fn stop_does_not_wait_for_a_node_with_nothing_to_finish() {
        let none = HashMap::new();
        // Stuck: it does not even answer.
        assert_eq!(stop_step(Duration::ZERO, None, &none), StopStep::End);
        assert_eq!(stop_step(Duration::ZERO, Some(&[]), &none), StopStep::End);
    }

    #[test]
    fn only_a_card_that_restarted_under_the_node_is_lost() {
        let secs = Duration::from_secs;
        let card = |up_for, free_mib| Card {
            up_for: secs(up_for),
            total_mib: 12_282,
            free_mib,
        };
        // 2026-12-23, RTX 4070 Ti: driver updated at 12:09, node up since the
        // evening before, model refused at 15:18.
        let node = secs(64_848);
        assert!(lost_its_card(node, &[card(11_360, 11_110)]));
        // Another program fills the card: a restart would not help.
        assert!(!lost_its_card(node, &[card(11_360, 900)]));
        // The card is older than the node: the PC is out of virtual memory, or
        // the tray has just restarted the node.
        assert!(!lost_its_card(secs(60), &[card(11_360, 11_110)]));
        assert!(!lost_its_card(secs(60), &[card(57, 11_110)]));
        // No NVIDIA card, or a driver that does not say.
        assert!(!lost_its_card(node, &[]));
    }

    #[test]
    fn a_refusal_for_lack_of_gpu_memory_is_told_apart() {
        // What mesh-llm 0.81.0 prints.
        assert!(refused_for_gpu_memory(
            "Failed to load runtime model\nReason: load Skippy runtime for model m: ModelError: \
             failed to load llama model: ggml_backend_cuda_buffer_type_alloc_buffer: allocating \
             1407.73 MiB on device 0: cudaMalloc failed: out of memory"
        ));
        assert!(!refused_for_gpu_memory(
            "Failed to load runtime model\nReason: no such file"
        ));
    }

    #[test]
    fn only_polls_close_together_count_as_silence() {
        let secs = Duration::from_secs;
        let start = Instant::now();
        let mut silence = Silence::starts(start);
        for poll in 1..=90 {
            assert!(silence.goes_on(start + secs(poll * 7)));
        }
        assert_eq!(silence.lasted(), secs(630));
        // The PC slept for an hour: Windows counts that time too.
        assert!(!silence.goes_on(start + secs(630 + 3600)));
        // A PC too busy to run the tray proves nothing about the node either.
        let mut silence = Silence::starts(start);
        assert!(silence.goes_on(start + secs(30)));
        assert!(!silence.goes_on(start + secs(61)));
    }

    #[test]
    fn only_a_frozen_node_nobody_holds_is_restarted() {
        let secs = Duration::from_secs;
        // 2026-12-23, mesh-llm 0.81.0: no answer on any port, no processor time.
        let frozen = Unanswering {
            waited: secs(600),
            cpu: Duration::ZERO,
            held: false,
            game: false,
            asked: false,
            restarted: None,
        };
        assert!(restarts_frozen(frozen));
        let spared = [
            Unanswering {
                waited: secs(599),
                ..frozen
            },
            // It works on something: 1 % of one core.
            Unanswering {
                cpu: secs(6),
                ..frozen
            },
            Unanswering {
                held: true,
                ..frozen
            },
            Unanswering {
                game: true,
                ..frozen
            },
            Unanswering {
                asked: true,
                ..frozen
            },
            Unanswering {
                restarted: Some(secs(86_399)),
                ..frozen
            },
        ];
        for node in spared {
            assert!(!restarts_frozen(node), "{node:?}");
        }
        // Another one, on another day.
        let restarted = Some(secs(86_400));
        assert!(restarts_frozen(Unanswering {
            restarted,
            ..frozen
        }));
    }

    #[test]
    fn a_node_that_lost_its_card_is_restarted_once() {
        let secs = Duration::from_secs;
        let restarting = |again| Recovery::Restarting { again };
        assert!(Recovery::may_restart(None));
        assert!(!Recovery::may_restart(Some(restarting(false))));
        assert_eq!(
            follow_restart(false, secs(59), Seen::Nobody),
            restarting(false)
        );
        // Slow to load is no reason to start it again.
        assert_eq!(
            follow_restart(false, secs(900), Seen::Busy),
            restarting(true)
        );
        // It came, then someone stopped it: that is no start to try again.
        assert_eq!(
            follow_restart(true, secs(120), Seen::Nobody),
            restarting(true)
        );
        assert_eq!(
            follow_restart(false, secs(60), Seen::Nobody),
            restarting(true)
        );
        assert_eq!(
            follow_restart(true, secs(599), Seen::Nobody),
            restarting(true)
        );
        assert_eq!(
            follow_restart(true, secs(600), Seen::Nobody),
            Recovery::Failed
        );
        // It answers before it lists the model it is loading.
        assert_eq!(
            follow_restart(false, secs(5), Seen::NoModel),
            restarting(true)
        );
        assert_eq!(
            follow_restart(false, secs(600), Seen::NoModel),
            Recovery::Failed
        );
        assert_eq!(
            follow_restart(false, secs(90), Seen::Models),
            Recovery::Done
        );
        // Without its models back, never again by itself.
        assert!(!Recovery::may_restart(Some(Recovery::Failed)));
        assert!(!Recovery::may_restart(Some(Recovery::ByHand)));
        // The next driver update, weeks later.
        assert!(Recovery::may_restart(Some(Recovery::Done)));
    }

    #[test]
    fn a_node_that_takes_its_time_to_exit_is_started_again() {
        let secs = Duration::from_secs;
        assert_eq!(follow_end(secs(3), Seen::Busy), Recovery::Ending);
        assert_eq!(follow_end(secs(599), Seen::NoModel), Recovery::Ending);
        assert_eq!(
            follow_end(secs(20), Seen::Nobody),
            Recovery::Restarting { again: false }
        );
        // Someone else ended it, long after: the tray does not start it.
        assert_eq!(follow_end(secs(600), Seen::Nobody), Recovery::ByHand);
        assert_eq!(follow_end(secs(600), Seen::Busy), Recovery::ByHand);
        // Nothing to end again meanwhile.
        assert!(!Recovery::may_restart(Some(Recovery::Ending)));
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

    #[test]
    fn a_hold_that_could_not_be_lifted_is_still_to_lift() {
        assert!(still_to_lift(true, false, false));
        assert!(still_to_lift(false, true, false));
        assert!(!still_to_lift(false, true, true));
        // One the tray did not put is not its to lift.
        assert!(!still_to_lift(false, false, false));
    }

    #[test]
    fn only_what_the_user_turned_on_outlives_the_tray() {
        assert!(holds_without_the_tray(Pause::Indefinite, false));
        assert!(holds_without_the_tray(Pause::Off, true));
        assert!(!holds_without_the_tray(Pause::UntilAway, false));
        // On battery, nothing else set.
        assert!(!holds_without_the_tray(Pause::Off, false));
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    fn listed(list: &[&str]) -> Vec<Model> {
        let model = |name: &&str| Model {
            name: name.to_string(),
            target: name.to_string(),
            leaving: false,
        };
        list.iter().map(model).collect()
    }

    #[test]
    fn game_mode_unloads_and_remembers_what_is_loaded() {
        let plan = game_plan(true, &listed(&["a", "b"]), &[]);
        assert_eq!(plan.unload, listed(&["a", "b"]));
        assert_eq!(plan.remember, names(&["a", "b"]));
        assert!(plan.load.is_empty());
    }

    #[test]
    fn a_model_reloaded_during_game_mode_is_unloaded_again_and_kept_once() {
        let plan = game_plan(true, &listed(&["a"]), &names(&["a", "b"]));
        assert_eq!(plan.unload, listed(&["a"]));
        assert_eq!(plan.remember, names(&["a", "b"]));
    }

    #[test]
    fn leaving_game_mode_loads_back_only_what_is_missing() {
        let plan = game_plan(false, &listed(&["b"]), &names(&["a", "b"]));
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
        let plan = game_plan(false, &listed(&["a", "b"]), &names(&["a", "b"]));
        assert_eq!(plan, GamePlan::default());
    }

    #[test]
    fn a_gguf_model_back_under_another_name_counts_as_back() {
        // Seen on MeshLLM 0.81.0: unloaded as the full sha256 name, it comes
        // back under a short one that is not even a prefix of it.
        let plan = game_plan(
            false,
            &listed(&["local-gguf/sha256-8465627f3328b215"]),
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
            &listed(&["local-gguf/sha256-8465627f3328b215"]),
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
            &listed(&["local-gguf/sha256-1111111111111111"]),
            &names(&["local-gguf/sha256-aaaa", "local-gguf/sha256-bbbb"]),
        );
        assert_eq!(plan.load.len(), 2);
    }

    #[test]
    fn a_model_still_leaving_when_game_mode_ends_is_loaded_back_once_gone() {
        // Unticked a second after ticking: the node still lists the model it
        // is unloading.
        let mut models = listed(&["a"]);
        models[0].leaving = true;
        let plan = game_plan(false, &models, &names(&["a"]));
        assert_eq!(plan.remember, names(&["a"]));
        assert!(plan.load.is_empty(), "loaded before it is gone");
        let plan = game_plan(false, &[], &plan.remember);
        assert_eq!(plan.load, names(&["a"]));
        // Ticked again meanwhile: it is not unloaded twice.
        let plan = game_plan(true, &models, &names(&["a"]));
        assert!(plan.unload.is_empty());
        assert_eq!(plan.remember, names(&["a"]));
    }

    #[test]
    fn a_gguf_model_back_during_game_mode_is_remembered_once() {
        let plan = game_plan(
            true,
            &listed(&["local-gguf/sha256-8465627f3328b215"]),
            &names(&["local-gguf/sha256-9465e63a22add535", "b"]),
        );
        assert_eq!(
            plan.remember,
            names(&["b", "local-gguf/sha256-8465627f3328b215"])
        );
    }

    fn asked(secs: u64, tries: u32, answered: bool) -> Option<Asked> {
        Some(Asked {
            ago: Duration::from_secs(secs),
            tries,
            answered,
        })
    }

    #[test]
    fn a_slow_load_is_not_asked_for_twice() {
        assert_eq!(ask_load(None), AskLoad::Now);
        // `mesh-llm load` gave up waiting after 30 seconds; the node is still
        // loading, and a second request would load the model a second time.
        let gave_up = answered(
            false,
            Duration::from_secs(30),
            "Load request to mesh-llm on port 3131 timed out while loading m; \
             it may have been accepted and may still be running.",
        );
        assert_eq!(ask_load(asked(150, 1, gave_up)), AskLoad::Wait);
        // Lost for good, after a while.
        assert_eq!(ask_load(asked(600, 1, gave_up)), AskLoad::Now);
    }

    #[test]
    fn a_load_the_node_refused_is_asked_for_again_five_times() {
        let refused = answered(false, Duration::from_secs(2), "");
        assert_eq!(ask_load(asked(59, 1, refused)), AskLoad::Wait);
        assert_eq!(ask_load(asked(60, 4, refused)), AskLoad::Now);
        // The fifth gets as long as the others before game mode gives up.
        assert_eq!(ask_load(asked(3, 5, refused)), AskLoad::Wait);
        assert_eq!(ask_load(asked(60, 5, refused)), AskLoad::GiveUp);
    }

    #[test]
    fn a_load_the_node_refused_late_is_asked_for_again_after_a_minute() {
        // Seen after a game: the GPU turned the model down after 29 seconds.
        let refused = answered(
            false,
            Duration::from_secs(29),
            "❌ Failed to load runtime model\n\nModel: m\nReason: out of memory\n",
        );
        assert_eq!(ask_load(asked(59, 1, refused)), AskLoad::Wait);
        assert_eq!(ask_load(asked(60, 1, refused)), AskLoad::Now);
        assert!(answered(
            false,
            Duration::from_secs(29),
            "❌ Failed to unload runtime model\n\nModel: m\nReason: busy\n",
        ));
    }

    #[test]
    fn an_unload_is_asked_for_again_only_once_the_node_refused_it() {
        assert!(ask_unload(None));
        assert!(!ask_unload(asked(40, 1, false)));
        assert!(!ask_unload(asked(29, 1, true)));
        assert!(ask_unload(asked(30, 1, true)));
    }

    #[test]
    fn a_model_still_listed_after_the_answer_was_not_unloaded() {
        let failed = |asked: Option<Asked>| asked.unwrap().failed();
        assert!(!failed(asked(10, 1, false)));
        assert!(failed(asked(10, 1, true)));
        // Asking again does not make it look like a first try.
        assert!(failed(asked(0, 2, false)));
    }

    #[test]
    fn outside_game_mode_with_nothing_remembered_nothing_happens() {
        assert_eq!(game_plan(false, &listed(&["a"]), &[]), GamePlan::default());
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
    fn one_quiet_reading_does_not_make_the_game_over() {
        // A loading screen: automatic game mode must not start again behind
        // the user who just ended it.
        let mut i = AutoInputs {
            armed: false,
            ..off()
        };
        assert!(!game_over(&i));
        i.gpu = Some(Gpu::QuietFor(AUTO_GAME_QUIET));
        assert!(game_over(&i));
        i.game_running = true;
        assert!(!game_over(&i));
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
