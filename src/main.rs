//! MeshLLM in the Windows notification area: the logo says whether the local
//! node is up, and a menu opens its console, starts or stops it, and pauses
//! the work it takes from the mesh.
//! Everything goes through what a person would use: the console port and its
//! local API, the `mesh-llm` scheduled task and `mesh-llm stop`.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod autostart;
mod games;
mod gpu;
mod host;
mod icon;
mod node;
mod policy;
mod settings;
mod single_instance;

use node::{Activity, NodeState};
use policy::{AutoInputs, AutoStep, Gpu, Inputs, Pause, Reason};
use settings::{AWAY_CHOICES, Settings};
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, DeviceEventFilter, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{TrayIcon, TrayIconBuilder};

const POLL: Duration = Duration::from_secs(3);

enum UserEvent {
    Menu(MenuEvent),
}

struct Items {
    status: MenuItem,
    activity: MenuItem,
    open: MenuItem,
    start: MenuItem,
    stop: MenuItem,
    game_mode: CheckMenuItem,
    auto_game: CheckMenuItem,
    pause: CheckMenuItem,
    until_away: CheckMenuItem,
    on_battery: CheckMenuItem,
    away: Submenu,
    away_choices: Vec<(u64, CheckMenuItem)>,
    autostart: CheckMenuItem,
    quit: MenuItem,
}

impl Items {
    /// Make the ticks match the settings, whatever the click toggled.
    fn show(&self, settings: &Settings) {
        self.game_mode.set_checked(settings.game_mode);
        self.auto_game.set_checked(settings.auto_game_mode);
        self.pause.set_checked(settings.pause == Pause::Indefinite);
        self.until_away
            .set_checked(settings.pause == Pause::UntilAway);
        self.on_battery.set_checked(settings.pause_on_battery);
        for (mins, item) in &self.away_choices {
            item.set_checked(*mins == settings.away_after_mins);
        }
    }
}

/// What the loop keeps between polls.
struct Shown {
    state: Option<NodeState>,
    tooltip: String,
    /// The tray put the node's activity override on hold and must lift it.
    held: bool,
    /// When game mode last asked the node to unload, so a slow unload is
    /// not asked for again on every poll.
    unloading_since: Option<Instant>,
    /// When game mode last asked the node to load its models back, and how
    /// many times it asked since they went missing.
    loading_since: Option<Instant>,
    load_attempts: u32,
    gpu: gpu::Monitor,
    /// Whether another program kept the GPU busy on the last readings, and
    /// since when.
    gpu_since: Option<(bool, Instant)>,
    /// False after the user ended an automatic game mode by hand, until the
    /// GPU goes quiet.
    auto_armed: bool,
    /// When a game was last running for sure, so its exit can end game mode
    /// even when the GPU cannot be read.
    game_seen: Option<Instant>,
}

/// How long an unload may take before game mode asks again.
const UNLOAD_RETRY: Duration = Duration::from_secs(30);
/// How long a load may take before game mode asks again.
const LOAD_RETRY: Duration = Duration::from_secs(60);

fn main() {
    // Released when the process ends: the event loop below never returns.
    let Some(_instance) = single_instance::acquire() else {
        log("another MeshLLM tray already runs in this session");
        return;
    };
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    // Raw mouse and keyboard input from the whole desktop is of no use here,
    // and every such event would wake the loop.
    event_loop.set_device_event_filter(DeviceEventFilter::Always);
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    })));

    let mut settings = Settings::load();
    let away_choices: Vec<(u64, CheckMenuItem)> = AWAY_CHOICES
        .iter()
        .map(|mins| {
            let item = CheckMenuItem::new(format!("{mins} minutes"), true, false, None);
            (*mins, item)
        })
        .collect();
    let items = Items {
        status: MenuItem::new("MeshLLM", false, None),
        activity: MenuItem::new("", false, None),
        open: MenuItem::new("Open console", false, None),
        start: MenuItem::new("Start node", false, None),
        stop: MenuItem::new("Stop node", false, None),
        game_mode: CheckMenuItem::new("Game mode (free the GPU)", true, false, None),
        auto_game: CheckMenuItem::new("Game mode when a game uses the GPU", true, false, None),
        pause: CheckMenuItem::new("Pause", true, false, None),
        until_away: CheckMenuItem::new("Pause until I am away", true, false, None),
        on_battery: CheckMenuItem::new("Pause on battery", true, false, None),
        away: Submenu::new("Away after", true),
        away_choices,
        autostart: CheckMenuItem::new("Start with Windows", true, autostart::is_enabled(), None),
        quit: MenuItem::new("Quit", true, None),
    };
    for (_, item) in &items.away_choices {
        let _ = items.away.append(item);
    }
    items.show(&settings);
    let mut tray: Option<TrayIcon> = None;
    let mut shown = Shown {
        state: None,
        tooltip: String::new(),
        // An override still set by an earlier run is the tray's to lift.
        held: true,
        unloading_since: None,
        loading_since: None,
        load_attempts: 0,
        gpu: gpu::Monitor::default(),
        gpu_since: None,
        auto_armed: true,
        game_seen: None,
    };
    // A fixed deadline: events that wake the loop in between must not push
    // the next probe back, or a busy desktop would never refresh the icon.
    let mut next_poll = Instant::now() + POLL;

    event_loop.run(move |event, _, control_flow| {
        if Instant::now() >= next_poll {
            refresh(tray.as_ref(), &items, &mut settings, &mut shown);
            next_poll = Instant::now() + POLL;
        }
        *control_flow = ControlFlow::WaitUntil(next_poll);
        match event {
            Event::NewEvents(StartCause::Init) => {
                let menu = Menu::new();
                let _ = menu.append_items(&[
                    &items.status,
                    &items.activity,
                    &PredefinedMenuItem::separator(),
                    &items.open,
                    &items.start,
                    &items.stop,
                    &PredefinedMenuItem::separator(),
                    &items.game_mode,
                    &items.auto_game,
                    &items.pause,
                    &items.until_away,
                    &items.on_battery,
                    &items.away,
                    &PredefinedMenuItem::separator(),
                    &items.autostart,
                    &items.quit,
                ]);
                tray = TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    .with_tooltip("MeshLLM")
                    .with_icon(icon::for_state(NodeState::Stopped))
                    .build()
                    .inspect_err(|error| log(&format!("tray icon not created: {error}")))
                    .ok();
                log(&format!("tray icon created: {}", tray.is_some()));
                refresh(tray.as_ref(), &items, &mut settings, &mut shown);
            }
            Event::UserEvent(UserEvent::Menu(event)) => {
                if event.id == items.open.id() {
                    node::open_console();
                } else if event.id == items.start.id() {
                    node::start();
                } else if event.id == items.stop.id() {
                    node::stop();
                } else if event.id == items.autostart.id() {
                    // The menu already flipped the check; keep it only if the
                    // registry agrees.
                    let wanted = items.autostart.is_checked();
                    if !autostart::set(wanted) {
                        log(&format!("start with Windows: could not set {wanted}"));
                    }
                    items.autostart.set_checked(autostart::is_enabled());
                } else if event.id == items.quit.id() {
                    tray.take();
                    *control_flow = ControlFlow::Exit;
                    return;
                } else if let Some(changed) = pick(&event, &items, &settings) {
                    if settings.game_mode_by_tray && !changed.game_mode {
                        // The user ended it while the game may still run.
                        shown.auto_armed = false;
                    }
                    settings = changed;
                    if !settings.save() {
                        log("settings: could not save");
                    }
                    items.show(&settings);
                }
                refresh(tray.as_ref(), &items, &mut settings, &mut shown);
            }
            _ => {}
        }
    });
}

/// The settings after a click on one of the pause items, if it was one.
fn pick(event: &MenuEvent, items: &Items, settings: &Settings) -> Option<Settings> {
    let mut next = settings.clone();
    let toggle = |pause| {
        if settings.pause == pause {
            Pause::Off
        } else {
            pause
        }
    };
    if event.id == items.game_mode.id() {
        next.game_mode = !settings.game_mode;
        // Whichever way, game mode is now the user's.
        next.game_mode_by_tray = false;
    } else if event.id == items.auto_game.id() {
        next.auto_game_mode = !settings.auto_game_mode;
    } else if event.id == items.pause.id() {
        next.pause = toggle(Pause::Indefinite);
    } else if event.id == items.until_away.id() {
        next.pause = toggle(Pause::UntilAway);
    } else if event.id == items.on_battery.id() {
        next.pause_on_battery = !settings.pause_on_battery;
    } else if let Some((mins, _)) = items
        .away_choices
        .iter()
        .find(|(_, item)| event.id == *item.id())
    {
        next.away_after_mins = *mins;
    } else {
        return None;
    }
    Some(next)
}

/// Probe the node, apply the pause the settings ask for, and update the
/// icon, tooltip and menu.
fn refresh(tray: Option<&TrayIcon>, items: &Items, settings: &mut Settings, shown: &mut Shown) {
    let state = node::probe();
    let service = node::service_installed();
    let running = state == NodeState::Running;
    items.open.set_enabled(running);
    items
        .stop
        .set_enabled(running && node::mesh_llm_exe().is_some());
    items.start.set_enabled(!running && service);
    let label = match (state, service) {
        (NodeState::Running, _) => "MeshLLM is running",
        (NodeState::Stopped, true) => "MeshLLM is stopped",
        (NodeState::Stopped, false) => "MeshLLM is stopped (run `mesh-llm setup` first)",
    };
    items.status.set_text(label);

    auto_game_mode(items, settings, shown);
    let decision = policy::decide(Inputs {
        pause: settings.pause,
        game_mode: settings.game_mode,
        pause_on_battery: settings.pause_on_battery,
        on_battery: host::on_battery(),
        idle: host::idle(),
        away_after: settings.away_after(),
    });
    if decision.end_until_away {
        log("you are away: the pause ends");
        settings.pause = Pause::Off;
        if !settings.save() {
            log("settings: could not save");
        }
        items.show(settings);
    }
    let mut activity = running.then(node::activity).flatten();
    if let Some(now) = activity {
        let want = decision.hold.is_some();
        if (want && !now.held) || (!want && shown.held && now.held) {
            if node::set_held(want) {
                log(&format!("activity override held: {want}"));
            } else {
                log(&format!("activity override: could not set {want}"));
            }
            activity = node::activity();
        }
        shown.held = want;
    }
    let local = if running {
        game_mode(settings, shown)
    } else {
        Local::Unknown
    };
    let activity_label = activity_label(decision.hold, activity, local);
    items.activity.set_text(&activity_label);

    if shown.state != Some(state) {
        if let Some(tray) = tray {
            let _ = tray.set_icon(Some(icon::for_state(state)));
        }
        shown.state = Some(state);
    }
    let tooltip = format!("{label}\n{activity_label}");
    if shown.tooltip != tooltip {
        if let Some(tray) = tray {
            let _ = tray.set_tooltip(Some(&tooltip));
        }
        shown.tooltip = tooltip;
    }
}

/// What the tray knows of the node's own models, for the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Local {
    Unknown,
    /// Game mode is over and its models are not all back yet.
    LoadingBack,
    NoModel,
    Loaded,
}

/// Start game mode when a game keeps the GPU busy, and end it once the GPU
/// is quiet again, if the user ticked the option.
fn auto_game_mode(items: &Items, settings: &mut Settings, shown: &mut Shown) {
    if !settings.auto_game_mode && !settings.game_mode_by_tray {
        shown.gpu_since = None;
        return;
    }
    let now = Instant::now();
    let game = games::running_game();
    if game.is_some() {
        shown.game_seen = Some(now);
    } else if !settings.game_mode && shown.auto_armed {
        // Nothing left for that game's exit to end.
        shown.game_seen = None;
    }
    let game_gone_for = if game.is_some() {
        None
    } else {
        shown.game_seen.map(|at| now - at)
    };
    let mut program = game.clone();
    let gpu = match shown.gpu.busiest() {
        Ok(busy) => {
            // A running game counts as a busy GPU, so the quiet delay only
            // starts once it has exited.
            let is_busy = busy.is_some() || game.is_some();
            if shown
                .gpu_since
                .is_none_or(|(was_busy, _)| was_busy != is_busy)
            {
                shown.gpu_since = Some((is_busy, now));
            }
            if !is_busy {
                shown.auto_armed = true;
            }
            if program.is_none() {
                program = busy.map(|busy| busy.program);
            }
            let since = shown.gpu_since.map_or(Duration::ZERO, |(_, at)| now - at);
            Some(if is_busy {
                Gpu::BusyFor(since)
            } else {
                Gpu::QuietFor(since)
            })
        }
        Err(()) => {
            shown.gpu_since = None;
            if game_gone_for.is_some_and(|gone| gone >= settings.game_quiet()) {
                shown.auto_armed = true;
            }
            None
        }
    };
    match policy::auto_game(AutoInputs {
        enabled: settings.auto_game_mode,
        game_mode: settings.game_mode,
        started_by_tray: settings.game_mode_by_tray,
        armed: shown.auto_armed,
        gpu,
        game_running: game.is_some(),
        game_gone_for,
        quiet_after: settings.game_quiet(),
    }) {
        AutoStep::Stay => return,
        AutoStep::Start => {
            log(&format!(
                "{} {}: game mode starts",
                program.as_deref().unwrap_or("a program"),
                if game.is_some() {
                    "is running"
                } else {
                    "keeps the GPU busy"
                }
            ));
            settings.game_mode = true;
            settings.game_mode_by_tray = true;
        }
        AutoStep::End => {
            log(if gpu.is_some() {
                "the GPU is free again: game mode ends"
            } else {
                "the game has exited: game mode ends"
            });
            settings.game_mode = false;
            settings.game_mode_by_tray = false;
        }
    }
    if !settings.save() {
        log("settings: could not save");
    }
    items.show(settings);
}

/// Unload the node's models in game mode, load them back after it, and ask
/// again until the node lists them.
fn game_mode(settings: &mut Settings, shown: &mut Shown) -> Local {
    let Some(loaded) = node::local_models() else {
        return Local::Unknown;
    };
    let mut plan = policy::game_plan(settings.game_mode, &loaded, &settings.game_models);
    if plan.unload.is_empty() {
        shown.unloading_since = None;
    } else if shown
        .unloading_since
        .is_none_or(|since| since.elapsed() >= UNLOAD_RETRY)
    {
        for model in &plan.unload {
            log(&format!("game mode: unloading {model}"));
            run_logged("unload", model, node::unload(model));
        }
        shown.unloading_since = Some(Instant::now());
    }
    if plan.load.is_empty() {
        shown.loading_since = None;
        shown.load_attempts = 0;
    } else if shown.load_attempts >= policy::LOAD_ATTEMPTS {
        log(&format!(
            "game mode over: {} still not loaded after {} tries, giving up",
            plan.load.join(", "),
            shown.load_attempts
        ));
        plan.remember.clear();
        shown.loading_since = None;
        shown.load_attempts = 0;
    } else if shown
        .loading_since
        .is_none_or(|since| since.elapsed() >= LOAD_RETRY)
    {
        for model in &plan.load {
            log(&format!("game mode over: loading {model}"));
            run_logged("load", model, node::load(model));
        }
        shown.loading_since = Some(Instant::now());
        shown.load_attempts += 1;
    }
    let loading_back = !plan.remember.is_empty() && !settings.game_mode;
    if plan.remember != settings.game_models {
        settings.game_models = plan.remember;
        if !settings.save() {
            log("settings: could not save");
        }
    }
    if loading_back {
        Local::LoadingBack
    } else if loaded.is_empty() {
        Local::NoModel
    } else {
        Local::Loaded
    }
}

/// Log how a `mesh-llm load` or `unload` ended, without blocking the loop.
fn run_logged(verb: &'static str, model: &str, child: Option<std::process::Child>) {
    let Some(child) = child else {
        log(&format!("{verb} {model}: mesh-llm could not be started"));
        return;
    };
    let model = model.to_string();
    std::thread::spawn(move || match child.wait_with_output() {
        Ok(output) if output.status.success() => log(&format!("{verb} {model}: done")),
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let detail = if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            };
            log(&format!(
                "{verb} {model}: failed ({}): {}",
                output.status,
                detail.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
        Err(error) => log(&format!("{verb} {model}: {error}")),
    });
}

/// The second line of the menu: whether the node takes work from the mesh.
fn activity_label(hold: Option<Reason>, activity: Option<Activity>, local: Local) -> String {
    match (hold, activity) {
        (
            Some(reason),
            Some(Activity {
                accepting_remote: true,
                ..
            }),
        ) if reason != Reason::GameMode => {
            "Pause not applied: set [runtime.activity] enabled = true in the node config".into()
        }
        (Some(reason), _) => reason.label().into(),
        (None, Some(_)) if local == Local::LoadingBack => "Loading models back...".into(),
        (None, Some(_)) if local == Local::NoModel => "Not sharing: no model loaded".into(),
        (
            None,
            Some(Activity {
                accepting_remote: true,
                ..
            }),
        ) => "Sharing with the mesh".into(),
        (None, Some(_)) => "Not taking mesh work".into(),
        (None, None) => "Not sharing".into(),
    }
}

/// Append a line to %TEMP%\mesh-llm-tray.log; the app has no console to print to.
fn log(line: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("mesh-llm-tray.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{} {line}", utc_stamp(std::time::SystemTime::now()));
    }
}

/// `2026-12-21T18:12:58Z` for a log line: UTC, so it reads the same on any
/// machine and needs no time zone database.
fn utc_stamp(at: std::time::SystemTime) -> String {
    let secs = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_carry_a_utc_time() {
        use std::time::{Duration, UNIX_EPOCH};
        let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
        assert_eq!(utc_stamp(at(0)), "1970-01-01T00:00:00Z");
        // 2024-02-29 is a leap day; 2026-12-21 18:12:58 UTC is the tray log above.
        assert_eq!(utc_stamp(at(1_709_208_000)), "2024-02-29T12:00:00Z");
        assert_eq!(utc_stamp(at(1_797_876_778)), "2026-12-21T18:12:58Z");
    }

    const SHARING: Activity = Activity {
        held: false,
        accepting_remote: true,
    };
    const PAUSED: Activity = Activity {
        held: true,
        accepting_remote: false,
    };

    #[test]
    fn the_menu_says_whether_the_node_shares() {
        let loaded = Local::Loaded;
        assert_eq!(
            activity_label(None, Some(SHARING), loaded),
            "Sharing with the mesh"
        );
        assert_eq!(activity_label(None, None, loaded), "Not sharing");
        assert_eq!(
            activity_label(Some(Reason::OnBattery), Some(PAUSED), loaded),
            "Paused on battery"
        );
    }

    #[test]
    fn the_menu_does_not_claim_sharing_without_a_model() {
        assert_eq!(
            activity_label(None, Some(SHARING), Local::LoadingBack),
            "Loading models back..."
        );
        assert_eq!(
            activity_label(None, Some(SHARING), Local::NoModel),
            "Not sharing: no model loaded"
        );
        // A node that does not answer the runtime API keeps the old line.
        assert_eq!(
            activity_label(None, Some(SHARING), Local::Unknown),
            "Sharing with the mesh"
        );
        // Game mode itself still reads as game mode.
        assert_eq!(
            activity_label(Some(Reason::GameMode), Some(SHARING), Local::NoModel),
            "Game mode: models unloaded"
        );
    }

    #[test]
    fn a_pause_the_node_ignores_points_at_its_config() {
        let label = activity_label(Some(Reason::Paused), Some(SHARING), Local::Loaded);
        assert!(label.contains("[runtime.activity]"), "{label}");
        // Game mode unloads the models whatever the config says.
        assert_eq!(
            activity_label(Some(Reason::GameMode), Some(SHARING), Local::Loaded),
            "Game mode: models unloaded"
        );
    }
}
