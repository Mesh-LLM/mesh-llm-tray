//! MeshLLM in the Windows notification area: the logo says whether the local
//! node is up, and a menu opens its console, starts or stops it, and pauses
//! the work it takes from the mesh.
//! Everything goes through what a person would use: the console port and its
//! local API, the `mesh-llm` scheduled task, `mesh-llm load` and `unload`.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod autostart;
mod games;
mod gpu;
mod host;
mod icon;
mod node;
mod policy;
mod process;
mod settings;
mod single_instance;

use node::{Activity, NodeState};
use policy::{
    AskLoad, Asked, AutoInputs, AutoStep, Cause, Gpu, Inputs, Pause, Reason, Recovery, Seen,
    Silence, StopStep, Unanswering,
};
use settings::{AWAY_CHOICES, Settings};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, DeviceEventFilter, EventLoopBuilder, EventLoopProxy};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{TrayIcon, TrayIconBuilder};

const POLL: Duration = Duration::from_secs(3);
/// While the node stops, which should not take longer than its requests.
const STOP_POLL: Duration = Duration::from_secs(1);

/// How long the menu says that the tray restarted the node by itself.
const TOLD_FOR: Duration = Duration::from_secs(12 * 3600);

/// How long Quit waits for the worker to save the last clicks.
const QUIT_WAIT: Duration = Duration::from_secs(5);

/// What reaches the event loop, which only draws: anything that may wait for
/// the node or for another program runs in the worker, so the menu always
/// answers.
enum UserEvent {
    Menu(MenuEvent),
    Ticks(Settings),
    Autostart(bool),
    View(View),
}

/// What the event loop asks of the worker.
enum Order {
    Click(Click),
    Autostart(bool),
    Stop,
    /// Look at the node now rather than at the next poll.
    Refresh,
    Quit,
}

/// A click on an item that changes the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Click {
    GameMode,
    AutoGame,
    /// The program that looked like a game is none.
    NotAGame(String),
    Pause(Pause),
    OnBattery,
    AwayAfter(u64),
}

/// What the icon and the menu say about the node.
struct View {
    state: NodeState,
    label: &'static str,
    activity: String,
    /// The program that looks like a game.
    detected: Option<String>,
    can_start: bool,
    can_stop: bool,
}

struct Items {
    status: MenuItem,
    activity: MenuItem,
    open: MenuItem,
    start: MenuItem,
    stop: MenuItem,
    game_mode: CheckMenuItem,
    auto_game: CheckMenuItem,
    not_a_game: MenuItem,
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

/// What the worker keeps between polls.
struct Shown {
    /// The tray put the node's activity override on hold and must lift it.
    held: bool,
    /// The unloads game mode asked for, by what it asked to unload, until the
    /// node no longer lists it.
    unloads: HashMap<String, Request>,
    /// The loads it asked for, by model, until the node lists it.
    loads: HashMap<String, Request>,
    gpu: gpu::Monitor,
    /// Whether another program kept the GPU busy on the last readings, and
    /// since when.
    gpu_since: Option<(bool, Instant)>,
    /// False after the user ended a game mode by hand, until the game is over.
    auto_armed: bool,
    /// When a game was last running for sure, so its exit can end game mode
    /// even when the GPU cannot be read.
    game_seen: Option<Instant>,
    /// The tray that ran before started the current game mode, and this one has
    /// seen no game yet.
    resumed: bool,
    /// The program the menu offers to leave out.
    detected: Option<String>,
    /// The node on its way to a stop.
    stopping: Option<Stopping>,
    /// The GPU refused its memory to the last load sent.
    no_gpu_memory: Arc<AtomicBool>,
    /// What became of a node the tray had to restart, and since when.
    recovery: Option<(Cause, Recovery, Instant)>,
    /// When the tray last restarted a frozen node. One that lost the GPU does not
    /// count: it may freeze on the same day.
    restarted: Option<Instant>,
    /// The node while it takes connections and answers none.
    mute: Option<Mute>,
    /// The port that node serves its clients on, once it has said so.
    client_port: Option<u16>,
}

/// A node that takes connections and says nothing.
struct Mute {
    silence: Silence,
    /// The requests left open on its ports, and how long the silence had lasted
    /// when both were there.
    asked: Option<(node::Unanswered, Duration)>,
    /// The log says it.
    told: bool,
}

/// A click on Stop, until the node has ended.
struct Stopping {
    /// Found at the click, so what ends is the node the menu was about.
    node: node::Serving,
    since: Instant,
}

/// What the icon shows for sure: only what Windows took.
#[derive(Default)]
struct Drawn {
    state: Option<NodeState>,
    tooltip: Option<String>,
    /// How many views in a row it refused.
    refused: u32,
    /// Views since it last took the icon.
    views: u32,
}

/// How many views until the icon is sent again though it did not change, about
/// a minute. When the taskbar starts again and does not take the icon back,
/// nothing else says it is gone.
const SEND_AGAIN: u32 = 20;

impl Drawn {
    /// Bring the icon to a view. What Windows refuses, as when the taskbar is
    /// not there yet at sign-in, is tried again at the next view. True when it
    /// has refused for so long that the icon needs creating again: after 4
    /// views, then 8, 16 and so on, since the taskbar may be gone for good.
    fn update(
        &mut self,
        state: NodeState,
        tooltip: &str,
        set_icon: impl FnOnce() -> bool,
        set_tooltip: impl FnOnce() -> bool,
    ) -> bool {
        self.views += 1;
        if self.state != Some(state) || self.views >= SEND_AGAIN {
            self.state = set_icon().then_some(state);
            self.views = 0;
        }
        if self.tooltip.as_deref() != Some(tooltip) && set_tooltip() {
            self.tooltip = Some(tooltip.to_string());
        }
        if self.state == Some(state) && self.tooltip.as_deref() == Some(tooltip) {
            self.refused = 0;
            return false;
        }
        self.refused += 1;
        self.refused >= 4 && self.refused.is_power_of_two()
    }
}

impl Shown {
    fn new(settings: &Settings) -> Self {
        Self {
            // An override still set by an earlier run is the tray's to lift.
            held: true,
            unloads: HashMap::new(),
            // The tray that ran before may have asked for them a second ago.
            loads: already_loading(settings, &HashMap::new()),
            gpu: gpu::Monitor::default(),
            gpu_since: None,
            auto_armed: true,
            // The game may have exited while no tray was there to see it.
            game_seen: settings.game_mode_by_tray.then(Instant::now),
            resumed: settings.game_mode_by_tray,
            detected: None,
            stopping: None,
            no_gpu_memory: Arc::default(),
            recovery: None,
            restarted: None,
            mute: None,
            client_port: None,
        }
    }
}

/// A `mesh-llm load` or `unload` sent to the node.
struct Request {
    at: Instant,
    tries: u32,
    answered: Arc<AtomicBool>,
}

impl Request {
    /// One just sent, after `previous` if it was sent before.
    fn sent(previous: Option<&Request>, answered: Arc<AtomicBool>) -> Self {
        Self {
            at: Instant::now(),
            tries: previous.map_or(0, |request| request.tries) + 1,
            answered,
        }
    }
}

/// The models still to see back after game mode, as if they had just been asked
/// for: the node may be loading them now, and must not load them twice. The
/// tries so far still count, so one the node dies on is given up in the end.
fn already_loading(
    settings: &Settings,
    loads: &HashMap<String, Request>,
) -> HashMap<String, Request> {
    if settings.game_mode {
        // Nothing is asked for before it ends.
        return HashMap::new();
    }
    let request = |model: &String| Request {
        tries: loads.get(model).map_or(1, |request| request.tries),
        ..Request::sent(None, Arc::default())
    };
    settings
        .game_models
        .iter()
        .map(|model| (model.clone(), request(model)))
        .collect()
}

/// Where each request stands now.
fn asked(requests: &HashMap<String, Request>) -> HashMap<String, Asked> {
    let asked = |request: &Request| Asked {
        ago: request.at.elapsed(),
        tries: request.tries,
        answered: request.answered.load(Ordering::Acquire),
    };
    requests
        .iter()
        .map(|(model, request)| (model.clone(), asked(request)))
        .collect()
}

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
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = proxy.send_event(UserEvent::Menu(event));
    })));

    let settings = Settings::load();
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
        not_a_game: MenuItem::new("Not a game", false, None),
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
    let menu = Menu::new();
    let mut tray: Option<TrayIcon> = None;
    let mut drawn = Drawn::default();
    // The program the menu names, so a click is about the one it showed.
    let mut detected: Option<String> = None;

    let (orders, inbox) = mpsc::channel();
    // Never sent on: it closes when the worker is done.
    let (working, worker_done) = mpsc::channel::<()>();
    let to_loop = event_loop.create_proxy();
    let worker_settings = settings.clone();
    std::thread::spawn(move || {
        let _working = working;
        let run = || work(&inbox, worker_settings, &to_loop);
        // An icon nobody updates would lie about the node.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err() {
            log("the worker stopped unexpectedly: quitting");
            std::process::exit(1);
        }
    });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {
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
                    &items.not_a_game,
                    &items.pause,
                    &items.until_away,
                    &items.on_battery,
                    &items.away,
                    &PredefinedMenuItem::separator(),
                    &items.autostart,
                    &items.quit,
                ]);
                tray = create_icon(&menu);
            }
            Event::UserEvent(UserEvent::Menu(event)) => {
                if event.id == items.open.id() {
                    node::open_console();
                } else if event.id == items.start.id() {
                    node::start();
                } else if event.id == items.stop.id() {
                    let _ = orders.send(Order::Stop);
                } else if event.id == items.autostart.id() {
                    // The menu already flipped the check.
                    let _ = orders.send(Order::Autostart(items.autostart.is_checked()));
                } else if event.id == items.quit.id() {
                    tray.take();
                    let _ = orders.send(Order::Quit);
                    let _ = worker_done.recv_timeout(QUIT_WAIT);
                    *control_flow = ControlFlow::Exit;
                    return;
                } else if let Some(click) = click(&event, &items, detected.as_deref()) {
                    let _ = orders.send(Order::Click(click));
                }
                let _ = orders.send(Order::Refresh);
            }
            Event::UserEvent(UserEvent::Ticks(settings)) => items.show(&settings),
            Event::UserEvent(UserEvent::Autostart(on)) => items.autostart.set_checked(on),
            Event::UserEvent(UserEvent::View(view)) => {
                if draw(tray.as_ref(), &items, &view, &mut drawn) {
                    // Changing an icon Windows never added always fails.
                    log("the taskbar does not take the icon: creating it again");
                    tray = None;
                    tray = create_icon(&menu);
                    (drawn.state, drawn.tooltip) = (None, None);
                }
                detected = view.detected;
            }
            _ => {}
        }
    });
}

/// Put the icon in the notification area.
fn create_icon(menu: &Menu) -> Option<TrayIcon> {
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_tooltip("MeshLLM")
        .with_icon(icon::for_state(NodeState::Stopped))
        .build()
        .inspect_err(|error| log(&format!("tray icon not created: {error}")))
        .ok();
    log(&format!("tray icon created: {}", tray.is_some()));
    tray
}

/// The settings item a click was on, if it was one.
fn click(event: &MenuEvent, items: &Items, detected: Option<&str>) -> Option<Click> {
    if event.id == items.game_mode.id() {
        Some(Click::GameMode)
    } else if event.id == items.auto_game.id() {
        Some(Click::AutoGame)
    } else if event.id == items.not_a_game.id() {
        detected.map(|program| Click::NotAGame(program.to_string()))
    } else if event.id == items.pause.id() {
        Some(Click::Pause(Pause::Indefinite))
    } else if event.id == items.until_away.id() {
        Some(Click::Pause(Pause::UntilAway))
    } else if event.id == items.on_battery.id() {
        Some(Click::OnBattery)
    } else {
        items
            .away_choices
            .iter()
            .find(|(_, item)| event.id == *item.id())
            .map(|(mins, _)| Click::AwayAfter(*mins))
    }
}

/// The settings after a click.
fn apply(click: Click, settings: &Settings) -> Settings {
    let mut next = settings.clone();
    match click {
        Click::GameMode => {
            next.game_mode = !settings.game_mode;
            // Whichever way, game mode is now the user's.
            next.game_mode_by_tray = false;
        }
        Click::AutoGame => next.auto_game_mode = !settings.auto_game_mode,
        Click::NotAGame(program) => {
            if !games::is_left_out(&program, &next.not_games) {
                next.not_games.push(program);
            }
            if settings.game_mode_by_tray {
                next.game_mode = false;
                next.game_mode_by_tray = false;
            }
        }
        Click::Pause(pause) if settings.pause == pause => next.pause = Pause::Off,
        Click::Pause(pause) => next.pause = pause,
        Click::OnBattery => next.pause_on_battery = !settings.pause_on_battery,
        Click::AwayAfter(mins) => next.away_after_mins = mins,
    }
    next
}

/// The settings Quit leaves. A game mode the tray started ends with it, since
/// nobody would be left to see the game exit; one the user started is theirs.
/// While the game runs it stays on, so the models do not come back in the
/// middle of it: the next tray ends it.
fn before_quit(settings: &Settings, game_runs: bool) -> Settings {
    let by_tray = settings.game_mode_by_tray && game_runs;
    Settings {
        game_mode: settings.game_mode && (by_tray || !settings.game_mode_by_tray),
        game_mode_by_tray: by_tray,
        ..settings.clone()
    }
}

/// Whether automatic game mode may still start by itself after a click.
fn armed(was_armed: bool, before: &Settings, after: &Settings) -> bool {
    if before.game_mode && !after.game_mode {
        // The game may still run, whoever started game mode.
        return false;
    }
    // Ticking the option asks for it, whatever was ended before.
    was_armed || (after.auto_game_mode && !before.auto_game_mode)
}

/// Update the icon, tooltip and menu. True when the icon needs creating again.
fn draw(tray: Option<&TrayIcon>, items: &Items, view: &View, drawn: &mut Drawn) -> bool {
    items.open.set_enabled(view.state == NodeState::Running);
    items.start.set_enabled(view.can_start);
    items.stop.set_enabled(view.can_stop);
    items.status.set_text(view.label);
    items.activity.set_text(&view.activity);
    items.not_a_game.set_enabled(view.detected.is_some());
    items.not_a_game.set_text(match &view.detected {
        // A lone `&` would underline the next letter instead of showing.
        Some(program) => format!("Not a game: {}", program.replace('&', "&&")),
        None => "Not a game (none detected)".into(),
    });
    let tooltip = format!("{}\n{}", view.label, view.activity);
    let icon = Some(icon::for_state(view.state));
    drawn.update(
        view.state,
        &tooltip,
        || tray.is_some_and(|tray| tray.set_icon(icon).is_ok()),
        || tray.is_some_and(|tray| tray.set_tooltip(Some(&tooltip)).is_ok()),
    )
}

/// The worker: owns the settings, polls the node, and carries out the clicks
/// in the order they came.
fn work(orders: &Receiver<Order>, mut settings: Settings, to_loop: &EventLoopProxy<UserEvent>) {
    match autostart::update_copy() {
        Some(true) => log("start with Windows: the copy is now this version"),
        Some(false) => log("start with Windows: could not replace the older copy"),
        None => {}
    }
    let mut shown = Shown::new(&settings);
    loop {
        let view = refresh(to_loop, &mut settings, &mut shown);
        let _ = to_loop.send_event(UserEvent::View(view));
        let wait = if shown.stopping.is_some() {
            STOP_POLL
        } else {
            POLL
        };
        let first = match orders.recv_timeout(wait) {
            Ok(order) => order,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        for order in std::iter::once(first).chain(orders.try_iter()) {
            match order {
                Order::Click(click) => {
                    // Another game may still start it at once.
                    let not_a_game = matches!(click, Click::NotAGame(_));
                    let changed = apply(click, &settings);
                    if !not_a_game {
                        shown.auto_armed = armed(shown.auto_armed, &settings, &changed);
                    }
                    settings = changed;
                    save(&settings, to_loop);
                }
                Order::Autostart(wanted) => {
                    if !autostart::set(wanted) {
                        log(&format!("start with Windows: could not set {wanted}"));
                    }
                    // Keep the tick only if the registry agrees.
                    let _ = to_loop.send_event(UserEvent::Autostart(autostart::is_enabled()));
                }
                Order::Stop => {
                    // The user wants no node any more.
                    shown.recovery = None;
                    stop(&mut shown, node::serving);
                }
                Order::Refresh => {}
                Order::Quit => {
                    if shown.stopping.is_some() {
                        // Nobody would be left to end it once it is done.
                        end_node(&mut settings, &mut shown);
                    }
                    quit(&settings, &shown);
                    return;
                }
            }
        }
    }
}

/// Begin to stop the node `find` gives. Clicking again meanwhile changes
/// nothing.
fn stop(shown: &mut Shown, find: impl FnOnce() -> Option<node::Serving>) {
    if shown.stopping.is_some() {
        return;
    }
    let Some(node) = find() else {
        log("stopping the node: found none to stop on the console port");
        return;
    };
    log("stopping the node: it finishes its requests first");
    // What game mode was refused is worth asking again.
    shown
        .unloads
        .retain(|_, request| !request.answered.load(Ordering::Acquire));
    shown.stopping = Some(Stopping {
        node,
        since: Instant::now(),
    });
}

/// Unload the models of a node that stops, and end it once they are gone or
/// have had their time. True once that is over.
fn keep_stopping(settings: &mut Settings, shown: &mut Shown) -> bool {
    let Some(stopping) = &shown.stopping else {
        return false;
    };
    // Read before the list, as in game mode.
    let unloads = asked(&shown.unloads);
    let models = listed(&unloads);
    let since = stopping.since.elapsed();
    match policy::stop_step(since, models.as_deref(), &unloads) {
        StopStep::Unload(models) => {
            for model in models {
                log(&format!("stopping the node: unloading {}", model.name));
                let child = node::unload(&model.target);
                let answered = run_logged("unload", &model.name, child, Arc::default());
                shown
                    .unloads
                    .insert(model.target, Request::sent(None, answered));
            }
            false
        }
        StopStep::Wait => false,
        StopStep::End => {
            if since >= policy::STOP_PATIENCE {
                log("stopping the node: its requests did not finish in time");
            }
            end_node(settings, shown);
            true
        }
    }
}

/// End the node that stops, now.
fn end_node(settings: &mut Settings, shown: &mut Shown) {
    let Some(stopping) = shown.stopping.take() else {
        return;
    };
    if !stopping.node.end() {
        log("stopping the node: could not end it");
        return;
    }
    log("the node has stopped");
    // The next one starts without the override, and loads its models by itself.
    shown.held = false;
    shown.unloads.clear();
    shown.loads.clear();
    let after = after_stop(settings);
    if after != *settings {
        *settings = after;
        if !settings.save() {
            log("settings: could not save");
        }
    }
}

/// The settings once Stop has ended the node: no model is left for game mode to
/// load back into the next one.
fn after_stop(settings: &Settings) -> Settings {
    Settings {
        game_models: Vec::new(),
        ..settings.clone()
    }
}

/// Give back what the tray would have given back later: the pauses that end by
/// themselves, and the models of a game mode it started, once its game is over.
fn quit(settings: &Settings, shown: &Shown) {
    let last = before_quit(settings, game_runs(settings, shown));
    if last.game_mode_by_tray {
        log("quitting: a game still runs, its models stay unloaded until the next start");
    }
    if last != *settings {
        log("quitting: the game mode the tray started ends");
        if !last.save() {
            log("settings: could not save");
        }
    }
    if shown.held && !policy::holds_without_the_tray(last.pause, last.game_mode) {
        log(if node::set_held(false) {
            "quitting: activity override lifted"
        } else {
            "quitting: could not lift the activity override"
        });
    }
    if last.game_mode || last.game_models.is_empty() {
        return;
    }
    let loads = asked(&shown.loads);
    let Some(models) = listed(&asked(&shown.unloads)) else {
        return;
    };
    // The node takes requests in turn, so a load sent while it still unloads
    // the model waits for its turn. The next tray checks they came back.
    for name in policy::missing(&models, &last.game_models) {
        if loads.get(&name).is_none_or(|asked| !asked.pending()) {
            log(&format!("quitting: loading {name}"));
            if !node::load_unwatched(&name) {
                log(&format!("load {name}: mesh-llm could not be started"));
            }
        }
    }
}

/// Whether a game runs, or another program keeps the GPU busy.
fn game_runs(settings: &Settings, shown: &Shown) -> bool {
    matches!(shown.gpu_since, Some((true, _))) || games::running_game(&settings.not_games).is_some()
}

/// Save the settings and make the ticks match them.
fn save(settings: &Settings, to_loop: &EventLoopProxy<UserEvent>) {
    if !settings.save() {
        log("settings: could not save");
    }
    let _ = to_loop.send_event(UserEvent::Ticks(settings.clone()));
}

/// Probe the node, apply the pause the settings ask for, and say what the
/// icon, tooltip and menu should show.
fn refresh(
    to_loop: &EventLoopProxy<UserEvent>,
    settings: &mut Settings,
    shown: &mut Shown,
) -> View {
    let probed = node::probe();
    let running = probed == NodeState::Running;
    // Only a stopped node needs to know: Start is off while it runs.
    let can_start = !running && node::can_start();

    auto_game_mode(to_loop, settings, shown);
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
        save(settings, to_loop);
    }
    let mut activity = running.then(node::activity).flatten();
    // A node that stops needs no more watching, and each wait delays its end.
    let stopping = shown.stopping.is_some();
    let answered = activity.is_some() || (running && !stopping && node::answers());
    if !running {
        shown.client_port = None;
    } else if answered && shown.client_port.is_none() {
        shown.client_port = node::client_port();
    }
    let silent = if stopping {
        shown.mute.as_ref().is_some_and(|mute| mute.told)
    } else {
        follow_silence(shown, running && !answered) >= policy::SILENT_AFTER
    };
    let state = if silent { NodeState::Silent } else { probed };
    if let Some(now) = activity {
        let want = decision.hold.is_some() || shown.stopping.is_some();
        let mut lifted = !now.held;
        if (want && !now.held) || (!want && shown.held && now.held) {
            if node::set_held(want) {
                lifted = true;
                log(&format!("activity override held: {want}"));
            } else {
                log(&format!("activity override: could not set {want}"));
            }
            activity = node::activity();
        }
        shown.held = policy::still_to_lift(want, shown.held, lifted);
    }
    if keep_stopping(settings, shown) {
        // Say what came of it at once.
        return refresh(to_loop, settings, shown);
    }
    let stopping = shown.stopping.is_some();
    let local = if stopping {
        Local::Stopping
    } else if answered {
        game_mode(settings, shown)
    } else if running {
        Local::Unknown
    } else {
        node_is_down(settings, shown);
        Local::Stopped
    };
    follow_recovery(shown, local, settings.game_mode, silent);
    if running
        && !stopping
        && (recover_gpu(settings, shown, decision.hold)
            || recover_frozen(settings, shown, decision.hold))
    {
        return refresh(to_loop, settings, shown);
    }
    let mut activity = activity_label(decision.hold, activity, local);
    if decision.hold.is_none() && !stopping {
        if silent {
            activity = SILENT.into();
        }
        if let Some((cause, recovery, at)) = shown.recovery {
            activity = recovery_label(cause, recovery, at.elapsed(), activity);
        }
    }
    View {
        state,
        label: node_label(state, stopping, can_start, node::is_the_services()),
        activity,
        detected: shown.detected.clone(),
        can_start,
        can_stop: running && !stopping && node::serving().is_some(),
    }
}

/// How long a node has taken connections without answering any, zero when it
/// answers.
fn follow_silence(shown: &mut Shown, silent: bool) -> Duration {
    if !silent {
        if shown.mute.take().is_some_and(|mute| mute.told) {
            log("the node answers again, or has ended");
        }
        return Duration::ZERO;
    }
    let now = Instant::now();
    let waits = |mute: &Mute| {
        let asked = mute.asked.as_ref();
        asked.is_none_or(|(asked, _)| asked.console_waits())
    };
    if !shown.mute.as_ref().is_some_and(waits) {
        shown.mute = None;
    }
    let mute = shown.mute.get_or_insert_with(|| Mute {
        silence: Silence::starts(now),
        asked: None,
        told: false,
    });
    if !mute.silence.goes_on(now) {
        // The time counts from now on, but the requests stay open: Windows
        // refuses new connections to a program that has left 200 waiting,
        // which the polls alone reach in about 8 minutes.
        mute.silence = Silence::starts(now);
        mute.told = false;
        if let Some((asked, since)) = &mut mute.asked {
            asked.count_again();
            *since = Duration::ZERO;
        }
    }
    let lasted = mute.silence.lasted();
    match &mut mute.asked {
        Some((asked, _)) if asked.cpu_if_silent().is_some() => {}
        Some((asked, since)) => {
            asked.ask_clients(shown.client_port);
            *since = lasted;
        }
        None => {
            mute.asked = node::Unanswered::ask(shown.client_port).map(|asked| (asked, lasted));
        }
    }
    if lasted >= policy::SILENT_AFTER && !mute.told {
        mute.told = true;
        log("the node takes connections but has not answered for a minute");
    }
    lasted
}

/// What is known of a node that has left a request unanswered on both of its
/// ports. `None` for any other.
fn unanswering(settings: &Settings, shown: &Shown, hold: Option<Reason>) -> Option<Unanswering> {
    let mute = shown.mute.as_ref()?;
    let (unanswered, since) = mute.asked.as_ref()?;
    let pending = |requests| asked(requests).values().any(|asked| asked.pending());
    Some(Unanswering {
        waited: mute.silence.lasted().saturating_sub(*since),
        cpu: unanswered.cpu_if_silent()?,
        held: hold.is_some() || shown.stopping.is_some(),
        game: game_runs(settings, shown),
        asked: pending(&shown.loads) || pending(&shown.unloads),
        restarted: shown.restarted.map(|at| at.elapsed()),
    })
}

/// Restart a node that serves nobody any more: it takes connections on both of
/// its ports, has answered none for a long time, and does nothing else. True
/// when it was restarted.
fn recover_frozen(settings: &Settings, shown: &mut Shown, hold: Option<Reason>) -> bool {
    let Some(known) = unanswering(settings, shown, hold) else {
        return false;
    };
    if !policy::restarts_frozen(known) {
        return false;
    }
    let ours = |mute: &mut Mute| {
        let asked = mute.asked.as_ref();
        asked.is_some_and(|(asked, _)| asked.node.is_the_tasks()) && node::can_start()
    };
    let Some((unanswered, _)) = shown.mute.take_if(ours).and_then(|mute| mute.asked) else {
        return false;
    };
    log(&format!(
        "the node has answered nothing for {} s, on any port, and used {} ms of processor time",
        known.waited.as_secs(),
        known.cpu.as_millis()
    ));
    restart(settings, shown, &unanswered.node, Cause::Frozen)
}

/// Restart a node that lost the GPU: only a new process gets the card back. Only
/// when it was refused memory after a game, serves no model, and nothing holds
/// it. True when it was restarted.
fn recover_gpu(settings: &Settings, shown: &mut Shown, hold: Option<Reason>) -> bool {
    if !shown.no_gpu_memory.load(Ordering::Acquire)
        || !Recovery::may_restart(shown.recovery.map(|(_, recovery, _)| recovery))
        || hold.is_some()
        || asked(&shown.loads).values().any(|asked| asked.pending())
        || game_runs(settings, shown)
    {
        return false;
    }
    // Looked at once for each refusal.
    shown.no_gpu_memory.store(false, Ordering::Release);
    let Some(node) = node::serving() else {
        return false;
    };
    let lost = |age| policy::lost_its_card(age, &gpu::cards());
    if !node.age().is_some_and(lost) || node::local_models().is_none_or(|models| !models.is_empty())
    {
        return false;
    }
    log("the GPU has restarted since the node started, and the node can no longer use it");
    restart(settings, shown, &node, Cause::Gpu)
}

/// End a node and run its task again, when that task started it. True when it
/// was restarted.
fn restart(settings: &Settings, shown: &mut Shown, node: &node::Serving, cause: Cause) -> bool {
    let recovery = if !node::can_start() || !node.is_the_tasks() {
        log("the tray cannot restart this node: stop it and start it again");
        Recovery::ByHand
    } else if node.end() {
        log("restarting the node");
        start_again(shown, cause, node::start);
        shown.held = false;
        node_is_down(settings, shown);
        Recovery::Restarting { again: false }
    } else {
        log("the node has not exited yet: the tray starts it again once it has");
        Recovery::Ending
    };
    shown.recovery = Some((cause, recovery, Instant::now()));
    matches!(recovery, Recovery::Restarting { .. })
}

/// Start a node the tray has ended.
fn start_again(shown: &mut Shown, cause: Cause, start: impl FnOnce()) {
    start();
    if cause == Cause::Frozen {
        shown.restarted = Some(Instant::now());
    }
}

/// What a node that holds its port says of its restart.
fn seen(cause: Cause, local: Local, game_mode: bool, silent: bool) -> Seen {
    match local {
        // Frozen again.
        _ if silent => Seen::NoModel,
        Local::Stopped | Local::Unknown => Seen::Busy,
        // Answering is all it was asked for.
        _ if cause == Cause::Frozen => Seen::Models,
        Local::Loaded => Seen::Models,
        // During game mode that is what was asked for.
        Local::NoModel if !game_mode => Seen::NoModel,
        _ => Seen::Busy,
    }
}

/// See whether a node the tray had to restart is back.
fn follow_recovery(shown: &mut Shown, local: Local, game_mode: bool, silent: bool) {
    let Some((cause, before, since)) = shown.recovery else {
        return;
    };
    let seen = match local {
        Local::Stopped if !node::port_is_taken() => Seen::Nobody,
        _ => seen(cause, local, game_mode, silent),
    };
    let after = match before {
        Recovery::Restarting { again } => policy::follow_restart(again, since.elapsed(), seen),
        Recovery::Ending if seen != Seen::Models => policy::follow_end(since.elapsed(), seen),
        _ => {
            if before != Recovery::Done && seen == Seen::Models {
                shown.recovery = None;
            }
            return;
        }
    };
    if after == before {
        return;
    }
    let runs = matches!(after, Recovery::Restarting { .. });
    if runs && seen != Seen::Nobody {
        // It came: from here on it only has to load its models.
        shown.recovery = Some((cause, after, since));
        return;
    }
    log(match (after, cause) {
        (Recovery::Restarting { again: false }, _) => "the node has exited: starting it again",
        (Recovery::ByHand, _) => "the node has not exited: stop it and start it again",
        (Recovery::Done, Cause::Gpu) => "the node restarted and its models are back",
        (Recovery::Done, Cause::Frozen) => "the node restarted and answers",
        (Recovery::Restarting { .. }, _) => "the node did not start: starting it once more",
        (_, Cause::Gpu) => "the node restarted, but its models are not back",
        (_, Cause::Frozen) => "the node restarted, but does not answer",
    });
    if runs {
        start_again(shown, cause, node::start);
    }
    shown.recovery = Some((cause, after, Instant::now()));
}

/// The second line of the menu while the node does not answer. Only its console
/// is known to be silent: it may still serve its clients.
const SILENT: &str = "If this lasts, stop the node and start it again";

/// The second line of the menu, about a node the tray had to restart. `usual`
/// is what it says otherwise.
fn recovery_label(cause: Cause, recovery: Recovery, since: Duration, usual: String) -> String {
    match (recovery, cause) {
        (Recovery::Ending | Recovery::Restarting { .. }, Cause::Gpu) => {
            "The GPU restarted: restarting the node to use it".into()
        }
        (Recovery::Ending | Recovery::Restarting { .. }, Cause::Frozen) => {
            "The node no longer answered: restarting it".into()
        }
        (Recovery::Done, _) if since >= TOLD_FOR => usual,
        (Recovery::Done, Cause::Gpu) => {
            format!("{usual}. The tray restarted the node because the GPU had restarted")
        }
        (Recovery::Done, Cause::Frozen) => {
            format!("{usual}. The tray restarted the node because it no longer answered")
        }
        (Recovery::Failed, Cause::Gpu) => {
            "The GPU restarted, and the node has not loaded its models since: see the log".into()
        }
        (Recovery::Failed, Cause::Frozen) => {
            "The node no longer answered, and still does not after a restart: see the log".into()
        }
        (Recovery::ByHand, Cause::Gpu) => {
            "The GPU restarted: stop the node and start it again to use it".into()
        }
        (Recovery::ByHand, Cause::Frozen) => {
            "The node no longer answers, and the tray could not end it: see the log".into()
        }
    }
}

/// A stopped node forgot what it was asked, and loads its own models as it
/// starts again.
fn node_is_down(settings: &Settings, shown: &mut Shown) {
    shown.unloads.clear();
    shown.loads = already_loading(settings, &shown.loads);
}

/// The first line of the menu.
fn node_label(
    state: NodeState,
    stopping: bool,
    can_start: bool,
    is_the_services: bool,
) -> &'static str {
    match state {
        _ if stopping => "MeshLLM is stopping...",
        NodeState::Running => "MeshLLM is running",
        NodeState::Silent => "MeshLLM does not answer",
        // `setup` would not start a node on another port.
        NodeState::Stopped if can_start || !is_the_services => "MeshLLM is stopped",
        NodeState::Stopped => "MeshLLM is stopped (run `mesh-llm setup` first)",
    }
}

/// What the tray knows of the node's own models, for the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Local {
    /// No node runs.
    Stopped,
    /// The node does not say.
    Unknown,
    /// The node finishes its requests before it stops.
    Stopping,
    /// Game mode is on, resumed at start, and its models stay until a game is
    /// seen.
    Kept,
    /// Game mode is on and models are still on their way out.
    Unloading,
    /// Game mode is on and the node did not unload a model.
    NotUnloaded,
    /// Game mode is over and its models are not all back yet.
    LoadingBack,
    NoModel,
    Loaded,
}

/// Start game mode when a game keeps the GPU busy, and end it once the GPU
/// is quiet again, if the user ticked the option.
fn auto_game_mode(to_loop: &EventLoopProxy<UserEvent>, settings: &mut Settings, shown: &mut Shown) {
    if !settings.auto_game_mode && !settings.game_mode_by_tray {
        shown.gpu_since = None;
        shown.detected = None;
        return;
    }
    let now = Instant::now();
    let game = games::running_game(&settings.not_games);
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
    let gpu = match shown.gpu.busiest(&settings.not_games) {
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
            None
        }
    };
    shown.detected = games::to_leave_out(
        program.as_deref(),
        shown.detected.take(),
        settings.game_mode_by_tray,
    );
    let inputs = AutoInputs {
        enabled: settings.auto_game_mode,
        game_mode: settings.game_mode,
        started_by_tray: settings.game_mode_by_tray,
        armed: shown.auto_armed,
        gpu,
        game_running: game.is_some(),
        game_gone_for,
        quiet_after: settings.game_quiet(),
    };
    match auto_step(inputs, shown) {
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
    save(settings, to_loop);
}

/// What automatic game mode does on one poll, after noting whether the game is
/// over or on.
fn auto_step(mut inputs: AutoInputs, shown: &mut Shown) -> AutoStep {
    if policy::game_over(&inputs) {
        shown.auto_armed = true;
        inputs.armed = true;
    }
    if policy::game_on(&inputs) {
        shown.resumed = false;
    }
    policy::auto_game(inputs)
}

/// Whether game mode leaves the models alone for now: it was on when the last
/// tray ended, and no game has been seen since. After a restart of Windows the
/// node has loaded its models again, and nothing needs their room.
fn keeps_models(settings: &Settings, shown: &Shown) -> bool {
    settings.game_mode_by_tray && shown.resumed
}

/// What the tray asks of the node's models on one poll.
fn plan(settings: &Settings, shown: &Shown, models: &[policy::Model]) -> policy::GamePlan {
    if keeps_models(settings, shown) {
        return policy::GamePlan {
            remember: settings.game_models.clone(),
            ..Default::default()
        };
    }
    policy::game_plan(settings.game_mode, models, &settings.game_models)
}

/// The node's models, those it was asked to unload marked as leaving.
fn listed(unloads: &HashMap<String, Asked>) -> Option<Vec<policy::Model>> {
    let mut models = node::local_models()?;
    for model in &mut models {
        model.leaving |= unloads
            .get(&model.target)
            .is_some_and(|asked| asked.pending());
    }
    Some(models)
}

/// Unload the node's models in game mode, load them back after it, and ask
/// again until the node lists them.
fn game_mode(settings: &mut Settings, shown: &mut Shown) -> Local {
    // Read before the list, which has lost a model by the time the node says
    // it unloaded it.
    let unloads = asked(&shown.unloads);
    let loads = asked(&shown.loads);
    let Some(models) = listed(&unloads) else {
        return Local::Unknown;
    };
    // Forget what is settled. A request the node may still be carrying out
    // stays, whatever was clicked since, so it is never sent twice.
    let missing = policy::missing(&models, &settings.game_models);
    shown.unloads.retain(|target, _| {
        models.iter().any(|model| model.target == *target)
            && (settings.game_mode || unloads[target].pending())
    });
    shown
        .loads
        .retain(|name, _| missing.contains(name) && (!settings.game_mode || loads[name].pending()));
    let mut plan = plan(settings, shown, &models);
    for model in &plan.unload {
        if policy::ask_unload(unloads.get(&model.target).copied()) {
            log(&format!("game mode: unloading {}", model.name));
            let child = node::unload(&model.target);
            let answered = run_logged("unload", &model.name, child, Arc::default());
            let request = Request::sent(shown.unloads.get(&model.target), answered);
            shown.unloads.insert(model.target.clone(), request);
        }
    }
    for name in &plan.load {
        match policy::ask_load(loads.get(name).copied()) {
            AskLoad::Wait => {}
            AskLoad::Now => {
                log(&format!("game mode over: loading {name}"));
                shown.no_gpu_memory = Arc::default();
                let no_gpu_memory = shown.no_gpu_memory.clone();
                let answered = run_logged("load", name, node::load(name), no_gpu_memory);
                let request = Request::sent(shown.loads.get(name), answered);
                shown.loads.insert(name.clone(), request);
            }
            AskLoad::GiveUp => {
                log(&format!(
                    "game mode over: {name} still not loaded after {} tries, giving up",
                    loads[name].tries
                ));
                shown.loads.remove(name);
                plan.remember.retain(|model| model != name);
            }
        }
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
    } else if models.is_empty() {
        Local::NoModel
    } else if keeps_models(settings, shown) {
        Local::Kept
    } else if settings.game_mode {
        let failed = |model: &policy::Model| {
            unloads
                .get(&model.target)
                .is_some_and(|asked| asked.failed())
        };
        if models.iter().any(failed) {
            Local::NotUnloaded
        } else {
            Local::Unloading
        }
    } else {
        Local::Loaded
    }
}

/// Log how a `mesh-llm load` or `unload` ended, without blocking the worker.
/// What it returns turns true once the node has answered, and `no_gpu_memory`
/// before that when the GPU refused its memory.
fn run_logged(
    verb: &'static str,
    model: &str,
    child: Option<std::process::Child>,
    no_gpu_memory: Arc<AtomicBool>,
) -> Arc<AtomicBool> {
    let answered = Arc::new(AtomicBool::new(child.is_none()));
    let Some(child) = child else {
        log(&format!("{verb} {model}: mesh-llm could not be started"));
        return answered;
    };
    let model = model.to_string();
    let (told, started) = (answered.clone(), Instant::now());
    std::thread::spawn(move || {
        let output = child.wait_with_output();
        let success = output.as_ref().is_ok_and(|output| output.status.success());
        let printed = output.as_ref().map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stderr).into_owned(),
        );
        if policy::refused_for_gpu_memory(&printed) {
            no_gpu_memory.store(true, Ordering::Release);
        }
        told.store(
            policy::answered(success, started.elapsed(), &printed),
            Ordering::Release,
        );
        match output {
            Ok(_) if success => log(&format!("{verb} {model}: done")),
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
        }
    });
    answered
}

/// The second line of the menu: whether the node takes work from the mesh.
fn activity_label(hold: Option<Reason>, activity: Option<Activity>, local: Local) -> String {
    match (hold, activity) {
        _ if local == Local::Stopping => "Finishing its requests, 30 seconds at most".into(),
        (
            Some(reason),
            Some(Activity {
                accepting_remote: true,
                deprioritized: true,
                ..
            }),
        ) if reason != Reason::GameMode => {
            "Pause only lowers the priority: the node config has response = \"reduce_priority\""
                .into()
        }
        (
            Some(reason),
            Some(Activity {
                accepting_remote: true,
                ..
            }),
        ) if reason != Reason::GameMode => {
            "Pause not applied: set [runtime.activity] enabled = true in the node config".into()
        }
        (Some(Reason::GameMode), _) if local == Local::Kept => {
            "Game mode: no game seen yet, models kept".into()
        }
        (Some(Reason::GameMode), _) if local == Local::Unloading => {
            "Game mode: unloading models...".into()
        }
        (Some(Reason::GameMode), _) if local == Local::NotUnloaded => {
            "Game mode: models still loaded, see the log".into()
        }
        (Some(Reason::GameMode), _) if local == Local::Unknown => {
            "Game mode: the node does not answer, its models may still be loaded".into()
        }
        // Too busy to answer in time, or older than the activity API.
        (Some(reason), None) if local != Local::Stopped && reason != Reason::GameMode => {
            "Pause not confirmed: the node does not answer".into()
        }
        (Some(reason), _) => reason.label().into(),
        (None, _) if local == Local::LoadingBack => "Loading models back...".into(),
        (None, _) if local == Local::NoModel => "Not sharing: no model loaded".into(),
        (
            None,
            Some(Activity {
                accepting_remote: true,
                ..
            }),
        ) => "Sharing with the mesh".into(),
        (None, Some(_)) => "Not taking mesh work".into(),
        (None, None) if local == Local::Stopped => "Not sharing".into(),
        (None, None) => "The node does not say whether it shares".into(),
    }
}

/// Append a line to %TEMP%\mesh-llm-tray.log; the app has no console to print to.
fn log(line: &str) {
    use std::io::Write;
    if cfg!(test) {
        // That file is the one of the tray this PC may be running.
        return;
    }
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
        deprioritized: false,
    };
    const PAUSED: Activity = Activity {
        held: true,
        accepting_remote: false,
        deprioritized: false,
    };

    #[test]
    fn the_menu_says_whether_the_node_shares() {
        let loaded = Local::Loaded;
        assert_eq!(
            activity_label(None, Some(SHARING), loaded),
            "Sharing with the mesh"
        );
        assert_eq!(activity_label(None, None, Local::Stopped), "Not sharing");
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
    fn the_menu_says_that_the_tray_restarted_the_node() {
        let usual = || activity_label(None, Some(SHARING), Local::Loaded);
        let label = |recovery, since| recovery_label(Cause::Gpu, recovery, since, usual());
        let done = label(Recovery::Done, Duration::ZERO);
        assert!(done.starts_with(&usual()) && done.contains("restarted"));
        assert_eq!(label(Recovery::Done, TOLD_FOR), usual());
        for recovery in [
            Recovery::Ending,
            Recovery::Restarting { again: false },
            Recovery::Failed,
            Recovery::ByHand,
        ] {
            let label = label(recovery, Duration::ZERO);
            assert!(!label.contains("Sharing"), "{label}");
        }
        // Windows cuts a tooltip at 127 characters.
        for cause in [Cause::Gpu, Cause::Frozen] {
            let usual = activity_label(None, None, Local::Loaded);
            let longest = recovery_label(cause, Recovery::Done, Duration::ZERO, usual);
            assert!(
                format!("MeshLLM is running\n{longest}").len() < 128,
                "{longest}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_load_the_gpu_refused_its_memory_is_noticed() {
        let refused = |said: &str| {
            let child = node::hidden("cmd")
                .args(["/D", "/C", &format!("echo {said} 1>&2 & exit 1")])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .ok();
            let no_gpu_memory = Arc::new(AtomicBool::new(false));
            let _ = run_logged("load", "m", child, no_gpu_memory.clone());
            // The thread that reads the command drops its copy at its end.
            let asked = Instant::now();
            while Arc::strong_count(&no_gpu_memory) > 1 && asked.elapsed().as_secs() < 30 {
                std::thread::sleep(Duration::from_millis(20));
            }
            no_gpu_memory.load(Ordering::Acquire)
        };
        assert!(refused("cudaMalloc failed: out of memory"));
        assert!(!refused("no such model"));
    }

    #[test]
    fn a_node_that_lost_the_gpu_is_left_alone_while_something_holds_it() {
        let settings = Settings::default();
        let refused = || {
            let shown = Shown::new(&settings);
            shown.no_gpu_memory.store(true, Ordering::Release);
            shown
        };
        for hold in [Reason::GameMode, Reason::Paused, Reason::OnBattery] {
            let mut shown = refused();
            assert!(!recover_gpu(&settings, &mut shown, Some(hold)));
            // Still to look at once nothing holds it.
            assert!(shown.no_gpu_memory.load(Ordering::Acquire), "{hold:?}");
        }
        // Another model is loading, or a program keeps the GPU busy.
        let mut shown = refused();
        let sent = Request::sent(None, Arc::default());
        shown.loads.insert("b".into(), sent);
        assert!(!recover_gpu(&settings, &mut shown, None));
        assert!(shown.no_gpu_memory.load(Ordering::Acquire));
        let mut shown = refused();
        shown.gpu_since = Some((true, Instant::now()));
        assert!(!recover_gpu(&settings, &mut shown, None));
        assert!(shown.no_gpu_memory.load(Ordering::Acquire));
        // Restarted once already, without its models since.
        let mut shown = refused();
        shown.recovery = Some((Cause::Gpu, Recovery::Failed, Instant::now()));
        assert!(!recover_gpu(&settings, &mut shown, None));
        assert!(
            shown
                .recovery
                .is_some_and(|(_, r, _)| r == Recovery::Failed)
        );
    }

    #[test]
    fn a_restarted_node_is_followed_until_its_models_are_back() {
        let recovery = |shown: &Shown| shown.recovery.map(|(_, recovery, _)| recovery);
        let restarting = Recovery::Restarting { again: false };
        let mut shown = Shown::new(&Settings::default());
        follow_recovery(&mut shown, Local::Loaded, false, false);
        assert_eq!(recovery(&shown), None);
        let since = Instant::now() - Duration::from_secs(30);
        shown.recovery = Some((Cause::Gpu, restarting, since));
        follow_recovery(&mut shown, Local::LoadingBack, false, false);
        // It came, and is not started again if someone stops it now.
        let came = Recovery::Restarting { again: true };
        assert_eq!(shown.recovery, Some((Cause::Gpu, came, since)));
        assert_eq!(
            seen(Cause::Gpu, Local::NoModel, false, false),
            Seen::NoModel
        );
        // A game started meanwhile: no model is what was asked for.
        assert_eq!(seen(Cause::Gpu, Local::NoModel, true, false), Seen::Busy);
        follow_recovery(&mut shown, Local::Loaded, false, false);
        assert_eq!(recovery(&shown), Some(Recovery::Done));
        // One that stayed without them has nothing left to say once they are.
        for left in [Recovery::Ending, Recovery::Failed, Recovery::ByHand] {
            shown.recovery = Some((Cause::Gpu, left, Instant::now()));
            follow_recovery(&mut shown, Local::LoadingBack, false, false);
            assert_eq!(recovery(&shown), Some(left));
            follow_recovery(&mut shown, Local::Loaded, false, false);
            assert_eq!(recovery(&shown), None);
        }
    }

    #[test]
    fn a_node_that_lost_the_gpu_may_still_freeze_on_the_same_day() {
        let mut shown = Shown::new(&Settings::default());
        start_again(&mut shown, Cause::Gpu, || {});
        assert!(shown.restarted.is_none());
        start_again(&mut shown, Cause::Frozen, || {});
        assert!(shown.restarted.is_some());
    }

    #[test]
    fn a_frozen_node_is_back_once_it_answers() {
        // It may have had no model to begin with.
        for local in [Local::Loaded, Local::LoadingBack, Local::NoModel] {
            assert_eq!(seen(Cause::Frozen, local, false, false), Seen::Models);
        }
        assert_eq!(
            seen(Cause::Frozen, Local::Unknown, false, false),
            Seen::Busy
        );
        // Frozen again: the menu must not say for ever that it restarts.
        assert_eq!(
            seen(Cause::Frozen, Local::Unknown, false, true),
            Seen::NoModel
        );
    }

    /// This very process, that says nothing on two ports, polled each second
    /// for `waited` from `start` on.
    #[cfg(windows)]
    fn mute(ports: &[std::net::TcpListener; 2], start: Instant, waited: u64) -> Mute {
        let [console, clients] = ports.each_ref().map(|l| l.local_addr().unwrap().port());
        let node = node::Serving::of(std::process::id()).unwrap();
        let asked = node::Unanswered::ask_on(node, console, Some(clients)).unwrap();
        let mut silence = Silence::starts(start);
        for poll in 1..=waited {
            silence.goes_on(start + Duration::from_secs(poll));
        }
        Mute {
            silence,
            asked: Some((asked, Duration::ZERO)),
            told: true,
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_node_the_task_did_not_start_is_never_restarted() {
        let ports = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let settings = Settings::default();
        let mut shown = Shown::new(&settings);
        // This very test would end if it were.
        shown.mute = Some(mute(&ports, Instant::now(), 3600));
        assert!(!recover_frozen(&settings, &mut shown, None));
        assert!(shown.recovery.is_none() && shown.restarted.is_none());
        assert!(shown.mute.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn what_holds_a_node_that_says_nothing_is_known() {
        let ports = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let settings = Settings::default();
        let silent = || {
            let mut shown = Shown::new(&settings);
            shown.mute = Some(mute(&ports, Instant::now(), 700));
            shown
        };
        let known = |shown: &Shown, hold| unanswering(&settings, shown, hold).unwrap();
        let free = known(&silent(), None);
        assert_eq!(free.waited, Duration::from_secs(700));
        assert!(!free.held && !free.asked && free.restarted.is_none());

        assert!(known(&silent(), Some(Reason::Paused)).held);
        let mut shown = silent();
        stop(&mut shown, || node::Serving::of(std::process::id()));
        assert!(known(&shown, None).held);
        let mut shown = silent();
        shown.gpu_since = Some((true, Instant::now()));
        assert!(known(&shown, None).game);
        let request = || Request::sent(None, Arc::default());
        let mut shown = silent();
        shown.loads.insert("m".into(), request());
        assert!(known(&shown, None).asked);
        let mut shown = silent();
        shown.unloads.insert("m".into(), request());
        assert!(known(&shown, None).asked);
        let mut shown = silent();
        shown.restarted = Some(Instant::now());
        assert!(known(&shown, None).restarted.is_some());
        // Its clients have waited less than its console.
        let mut shown = silent();
        shown.mute.as_mut().unwrap().asked.as_mut().unwrap().1 = Duration::from_secs(200);
        assert_eq!(known(&shown, None).waited, Duration::from_secs(500));
        // Someone else holds one of its ports by now, or nobody.
        let shown = silent();
        drop(ports);
        assert!(unanswering(&settings, &shown, None).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_requests_left_open_outlive_a_sleep_of_the_pc() {
        let ports = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let mut shown = Shown::new(&Settings::default());
        // Polled for 20 seconds, then not for 40.
        let start = Instant::now() - Duration::from_secs(60);
        shown.mute = Some(mute(&ports, start, 20));
        shown.mute.as_mut().unwrap().asked.as_mut().unwrap().1 = Duration::from_secs(10);
        assert_eq!(follow_silence(&mut shown, true), Duration::ZERO);
        let mute = shown.mute.as_ref().unwrap();
        assert!(!mute.told);
        // A frozen node may take no new connection by now.
        let (asked, since) = mute.asked.as_ref().unwrap();
        assert!(asked.cpu_if_silent().is_some());
        assert_eq!(*since, Duration::ZERO);
    }

    #[cfg(windows)]
    #[test]
    fn a_node_that_answers_late_is_not_silent() {
        use std::io::Write;
        let ports = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let mut shown = Shown::new(&Settings::default());
        let long = Duration::from_secs(20);
        shown.mute = Some(mute(&ports, Instant::now() - long, 20));
        let since = |shown: &Shown| shown.mute.as_ref().unwrap().asked.as_ref().unwrap().1;
        assert!(follow_silence(&mut shown, true) >= long);
        assert_eq!(since(&shown), Duration::ZERO);
        // Its clients got an answer: it is not frozen, though its console is mute.
        let (mut client, _) = ports[1].accept().unwrap();
        client.write_all(b"H").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(follow_silence(&mut shown, true) >= long);
        assert!(since(&shown) >= long);
        // Its console answered in the end.
        let (mut console, _) = ports[0].accept().unwrap();
        console.write_all(b"H").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(follow_silence(&mut shown, true), Duration::ZERO);
        // Or the node answers the polls again.
        shown.mute = Some(mute(&ports, Instant::now(), 0));
        assert_eq!(follow_silence(&mut shown, false), Duration::ZERO);
        assert!(shown.mute.is_none());
    }

    #[test]
    fn a_pause_the_node_ignores_points_at_its_config() {
        let label = activity_label(Some(Reason::Paused), Some(SHARING), Local::Loaded);
        assert!(label.contains("[runtime.activity]"), "{label}");
        // Game mode unloads the models whatever the config says.
        assert_eq!(
            activity_label(Some(Reason::GameMode), Some(SHARING), Local::NoModel),
            "Game mode: models unloaded"
        );
    }

    #[test]
    fn the_menu_does_not_claim_what_a_running_node_did_not_say() {
        for local in [Local::Loaded, Local::Unknown] {
            let paused = activity_label(Some(Reason::Paused), None, local);
            assert_eq!(paused, "Pause not confirmed: the node does not answer");
            let shares = activity_label(None, None, local);
            assert_eq!(shares, "The node does not say whether it shares");
        }
        let game = activity_label(Some(Reason::GameMode), None, Local::Unknown);
        assert!(!game.contains("unloaded"), "{game}");
        // What it did say still shows, and a stopped node shares nothing.
        assert_eq!(
            activity_label(Some(Reason::GameMode), None, Local::NoModel),
            "Game mode: models unloaded"
        );
        let stopped = |hold| activity_label(hold, None, Local::Stopped);
        assert_eq!(stopped(Some(Reason::Paused)), Reason::Paused.label());
        assert_eq!(stopped(None), "Not sharing");
    }

    #[test]
    fn a_pause_that_only_lowers_the_priority_does_not_ask_for_what_is_set() {
        let lowered = Activity {
            held: true,
            deprioritized: true,
            ..SHARING
        };
        let label = activity_label(Some(Reason::Paused), Some(lowered), Local::Loaded);
        // Turning the policy on is not what is missing.
        assert!(!label.contains("enabled = true"), "{label}");
        assert!(label.contains("reduce_priority"), "{label}");
        // Windows cuts a tooltip at 127 characters.
        assert!(
            format!("MeshLLM is running\n{label}").len() < 128,
            "{label}"
        );
    }

    #[test]
    fn game_mode_does_not_claim_the_models_are_unloaded_before_they_are() {
        assert_eq!(
            activity_label(Some(Reason::GameMode), Some(PAUSED), Local::Unloading),
            "Game mode: unloading models..."
        );
        assert_eq!(
            activity_label(Some(Reason::GameMode), Some(PAUSED), Local::Kept),
            "Game mode: no game seen yet, models kept"
        );
        assert_eq!(
            activity_label(Some(Reason::GameMode), Some(PAUSED), Local::NotUnloaded),
            "Game mode: models still loaded, see the log"
        );
    }

    #[test]
    fn a_click_toggles_from_the_settings_the_worker_holds() {
        let start = Settings::default();
        let paused = apply(Click::Pause(Pause::Indefinite), &start);
        assert_eq!(paused.pause, Pause::Indefinite);
        // The other pause replaces it; the same one ends it.
        let until_away = apply(Click::Pause(Pause::UntilAway), &paused);
        assert_eq!(until_away.pause, Pause::UntilAway);
        assert_eq!(apply(Click::Pause(Pause::UntilAway), &until_away), start);
        // Two quick clicks come back to where they started.
        let twice = apply(Click::OnBattery, &apply(Click::OnBattery, &start));
        assert_eq!(twice, start);
        assert_eq!(apply(Click::AwayAfter(30), &start).away_after_mins, 30);
    }

    #[test]
    fn a_program_left_out_ends_the_game_mode_it_started() {
        let by_tray = Settings {
            game_mode: true,
            game_mode_by_tray: true,
            ..Settings::default()
        };
        let click = || Click::NotAGame("obs64.exe".into());
        let ended = apply(click(), &by_tray);
        assert!(!ended.game_mode && !ended.game_mode_by_tray);
        assert_eq!(ended.not_games, ["obs64.exe"]);
        // A second click adds nothing, and a game mode set by hand stays.
        let by_hand = Settings {
            game_mode: true,
            ..ended
        };
        assert_eq!(apply(click(), &by_hand), by_hand);
    }

    #[test]
    fn what_the_taskbar_refused_is_drawn_again() {
        let mut drawn = Drawn::default();
        let running = NodeState::Running;
        assert!(!drawn.update(running, "up", || false, || true));
        assert_eq!(drawn.state, None);
        // The icon again, the tooltip it took is left alone.
        assert!(!drawn.update(running, "up", || true, || panic!("already drawn")));
        assert_eq!(drawn.state, Some(running));
        assert!(!drawn.update(running, "up", || panic!("drawn"), || panic!("drawn")));
        // An icon Windows never added is created again, ever less often.
        let mut drawn = Drawn::default();
        let again: Vec<u32> = (1..=40)
            .filter(|_| drawn.update(running, "up", || false, || false))
            .collect();
        assert_eq!(again, [4, 8, 16, 32]);
    }

    #[test]
    fn an_icon_lost_with_the_taskbar_is_noticed() {
        let mut drawn = Drawn::default();
        let running = NodeState::Running;
        drawn.update(running, "up", || true, || true);
        // Nothing changes, and the icon is still sent now and then.
        let mut sent = 0;
        for _ in 0..60 {
            let send = || {
                sent += 1;
                true
            };
            assert!(!drawn.update(running, "up", send, || panic!("already drawn")));
        }
        assert_eq!(sent, 3);
        // Explorer started again and the icon is gone: it is created again.
        let again = (1..=60).find(|_| drawn.update(running, "up", || false, || true));
        assert_eq!(again, Some(SEND_AGAIN + 3));
    }

    #[test]
    fn the_menu_says_the_node_is_stopping() {
        use NodeState::{Running, Stopped};
        assert_eq!(
            node_label(Running, true, false, true),
            "MeshLLM is stopping..."
        );
        // Whatever holds it paused meanwhile.
        for hold in [None, Some(Reason::GameMode), Some(Reason::Paused)] {
            assert_eq!(
                activity_label(hold, Some(PAUSED), Local::Stopping),
                "Finishing its requests, 30 seconds at most"
            );
        }
        assert_eq!(
            node_label(Running, false, false, true),
            "MeshLLM is running"
        );
        assert_eq!(node_label(Stopped, false, true, true), "MeshLLM is stopped");
        assert_eq!(
            node_label(Stopped, false, false, true),
            "MeshLLM is stopped (run `mesh-llm setup` first)"
        );
        // The service has nothing to do with a node on another port.
        assert_eq!(
            node_label(Stopped, false, false, false),
            "MeshLLM is stopped"
        );
    }

    #[test]
    fn a_stopped_node_leaves_no_model_to_load_back() {
        let settings = Settings {
            pause: Pause::Indefinite,
            game_mode: true,
            game_models: vec!["a".into()],
            ..Settings::default()
        };
        let after = after_stop(&settings);
        assert!(after.game_models.is_empty());
        // The rest is the user's.
        assert!(after.game_mode && after.pause == Pause::Indefinite);
    }

    #[cfg(windows)]
    #[test]
    fn a_second_click_on_stop_changes_nothing() {
        let mut child = std::process::Command::new("cmd")
            .args(["/d", "/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut settings = Settings::default();
        let mut shown = Shown::new(&settings);
        let request = |answered| Request::sent(None, Arc::new(AtomicBool::new(answered)));
        shown.unloads.insert("refused".into(), request(true));
        shown.unloads.insert("sent".into(), request(false));
        stop(&mut shown, || node::Serving::of(child.id()));
        // Game mode's own unloads go on; one the node refused is asked again.
        assert!(shown.unloads.keys().eq(["sent"]));
        let since = shown.stopping.as_ref().unwrap().since;
        stop(&mut shown, || panic!("looked for a node again"));
        assert_eq!(shown.stopping.as_ref().unwrap().since, since);
        end_node(&mut settings, &mut shown);
        // The next node is neither paused nor asked for anything by this one.
        assert!(shown.stopping.is_none() && !shown.held && shown.unloads.is_empty());
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn a_click_on_game_mode_makes_it_the_users() {
        let by_tray = Settings {
            game_mode: true,
            game_mode_by_tray: true,
            ..Settings::default()
        };
        let ended = apply(Click::GameMode, &by_tray);
        assert!(!ended.game_mode && !ended.game_mode_by_tray);
    }

    #[test]
    fn quit_ends_only_the_game_mode_the_tray_started() {
        let by_hand = Settings {
            game_mode: true,
            game_models: vec!["a".into()],
            pause: Pause::Indefinite,
            ..Settings::default()
        };
        assert_eq!(before_quit(&by_hand, false), by_hand);
        assert_eq!(before_quit(&by_hand, true), by_hand);
        let by_tray = Settings {
            game_mode_by_tray: true,
            ..by_hand
        };
        let last = before_quit(&by_tray, false);
        assert!(!last.game_mode && !last.game_mode_by_tray);
        // Still to see back at the next start.
        assert_eq!(last.game_models, by_tray.game_models);
    }

    #[test]
    fn a_game_that_outlives_the_tray_gets_its_models_back_from_the_next_one() {
        let playing = Settings {
            auto_game_mode: true,
            game_mode: true,
            game_mode_by_tray: true,
            game_models: vec!["a".into()],
            ..Settings::default()
        };
        // Quit during the game changes nothing on disk, so loads nothing.
        let mut next = before_quit(&playing, true);
        assert_eq!(next, playing);
        // The next tray waits for the game, then ends the game mode.
        let shown = Shown::new(&next);
        let poll = |game_running, gpu| {
            policy::auto_game(AutoInputs {
                enabled: next.auto_game_mode,
                game_mode: next.game_mode,
                started_by_tray: next.game_mode_by_tray,
                armed: shown.auto_armed,
                gpu: Some(gpu),
                game_running,
                game_gone_for: None,
                quiet_after: next.game_quiet(),
            })
        };
        assert_eq!(poll(true, Gpu::BusyFor(Duration::ZERO)), AutoStep::Stay);
        assert_eq!(poll(false, Gpu::QuietFor(Duration::ZERO)), AutoStep::Stay);
        assert_eq!(poll(false, Gpu::QuietFor(next.game_quiet())), AutoStep::End);
        // And asks for the models at once.
        next.game_mode = false;
        let plan = policy::game_plan(next.game_mode, &[], &next.game_models);
        assert_eq!(plan.load, ["a"]);
        let loads = asked(&shown.loads);
        assert_eq!(policy::ask_load(loads.get("a").copied()), AskLoad::Now);
    }

    /// The settings on disk when the tray, or Windows, ends during a game.
    fn left_during_a_game() -> Settings {
        Settings {
            auto_game_mode: true,
            game_mode: true,
            game_mode_by_tray: true,
            game_models: vec!["a".into()],
            ..Settings::default()
        }
    }

    fn poll(settings: &Settings, shown: &mut Shown, game_running: bool, gpu: Gpu) -> AutoStep {
        let inputs = AutoInputs {
            enabled: settings.auto_game_mode,
            game_mode: settings.game_mode,
            started_by_tray: settings.game_mode_by_tray,
            armed: shown.auto_armed,
            gpu: Some(gpu),
            game_running,
            game_gone_for: None,
            quiet_after: settings.game_quiet(),
        };
        auto_step(inputs, shown)
    }

    fn loaded() -> [policy::Model; 1] {
        [policy::Model {
            name: "a".into(),
            target: "runtime-1".into(),
            leaving: false,
        }]
    }

    #[test]
    fn a_restart_of_windows_during_game_mode_does_not_unload_the_models_again() {
        let mut settings = left_during_a_game();
        let mut shown = Shown::new(&settings);
        // The node has loaded "a" again, and no game runs. Something drawing
        // for a moment at sign-in is no game.
        for gpu in [
            Gpu::QuietFor(Duration::ZERO),
            Gpu::BusyFor(Duration::from_secs(3)),
        ] {
            assert_eq!(poll(&settings, &mut shown, false, gpu), AutoStep::Stay);
            let plan = plan(&settings, &shown, &loaded());
            assert!(plan.unload.is_empty(), "unloaded for no game: {gpu:?}");
            assert_eq!(plan.remember, settings.game_models);
        }
        let quiet = Gpu::QuietFor(settings.game_quiet());
        assert_eq!(poll(&settings, &mut shown, false, quiet), AutoStep::End);
        settings.game_mode = false;
        settings.game_mode_by_tray = false;
        // "a" is there: nothing to load, nothing left to give back.
        let plan = plan(&settings, &shown, &loaded());
        assert_eq!(plan, policy::GamePlan::default());
    }

    #[test]
    fn a_new_tray_unloads_what_the_node_loaded_again_while_the_game_runs() {
        let settings = left_during_a_game();
        for (game_running, gpu) in [
            (true, Gpu::QuietFor(Duration::ZERO)),
            (false, Gpu::BusyFor(policy::AUTO_GAME_AFTER)),
        ] {
            let mut shown = Shown::new(&settings);
            let step = poll(&settings, &mut shown, game_running, gpu);
            assert_eq!(step, AutoStep::Stay);
            assert_eq!(plan(&settings, &shown, &loaded()).unload, loaded());
            // A quiet moment after that changes nothing.
            poll(&settings, &mut shown, false, Gpu::QuietFor(Duration::ZERO));
            assert_eq!(plan(&settings, &shown, &loaded()).unload, loaded());
        }
    }

    #[test]
    fn a_game_mode_turned_on_by_hand_unloads_without_a_game() {
        // Kept across a restart of Windows.
        let by_hand = Settings {
            game_mode_by_tray: false,
            ..left_during_a_game()
        };
        let shown = Shown::new(&by_hand);
        assert_eq!(plan(&by_hand, &shown, &loaded()).unload, loaded());
        // Or turned off then on again after the last tray left one of its own.
        let by_tray = left_during_a_game();
        let shown = Shown::new(&by_tray);
        let by_hand = apply(Click::GameMode, &apply(Click::GameMode, &by_tray));
        assert_eq!(plan(&by_hand, &shown, &loaded()).unload, loaded());
    }

    #[test]
    fn a_new_tray_does_not_load_again_what_the_last_one_asked_for() {
        let mut settings = Settings {
            game_models: vec!["a".into()],
            ..Settings::default()
        };
        let loads = asked(&Shown::new(&settings).loads);
        assert_eq!(policy::ask_load(loads.get("a").copied()), AskLoad::Wait);
        // During game mode nothing was asked for yet.
        settings.game_mode = true;
        assert!(Shown::new(&settings).loads.is_empty());
    }

    #[test]
    fn a_node_that_starts_again_is_not_asked_at_once_for_what_it_loads_itself() {
        let mut settings = Settings {
            game_models: vec!["a".into()],
            ..Settings::default()
        };
        let mut shown = Shown::new(&settings);
        let second = Request {
            tries: 2,
            ..Request::sent(None, Arc::default())
        };
        shown.loads.insert("a".into(), second);
        // Down for several polls.
        for _ in 0..3 {
            node_is_down(&settings, &mut shown);
        }
        let loads = asked(&shown.loads);
        assert_eq!(policy::ask_load(loads.get("a").copied()), AskLoad::Wait);
        // Loading "a" may be what ended the node: that is not tried for ever.
        assert_eq!(loads["a"].tries, 2);
        // During game mode there is nothing to wait for once it ends.
        settings.game_mode = true;
        node_is_down(&settings, &mut shown);
        assert!(shown.loads.is_empty());
    }

    #[test]
    fn a_new_tray_can_end_a_game_mode_whose_game_it_never_saw() {
        let mut settings = Settings {
            game_mode: true,
            ..Settings::default()
        };
        assert!(Shown::new(&settings).game_seen.is_none());
        settings.game_mode_by_tray = true;
        assert!(Shown::new(&settings).game_seen.is_some());
    }

    #[test]
    fn a_game_mode_ended_by_hand_does_not_start_again_by_itself() {
        let auto = Settings {
            auto_game_mode: true,
            ..Settings::default()
        };
        let on = apply(Click::GameMode, &auto);
        assert!(armed(true, &auto, &on));
        // Started by hand or by the tray, the game may still run.
        assert!(!armed(true, &on, &apply(Click::GameMode, &on)));
        let by_tray = Settings {
            game_mode_by_tray: true,
            ..on
        };
        assert!(!armed(true, &by_tray, &apply(Click::GameMode, &by_tray)));
        // Another click changes nothing, ticking the option again does.
        assert!(!armed(false, &auto, &apply(Click::OnBattery, &auto)));
        let off = apply(Click::AutoGame, &auto);
        assert!(!armed(false, &auto, &off));
        assert!(armed(false, &off, &auto));
    }
}
