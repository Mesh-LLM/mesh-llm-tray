//! The local MeshLLM node, seen from outside: whether it answers, how to
//! open, start or stop it, and its local activity API.

use crate::policy::Model;
use crate::process::{self, Process};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// The console port `mesh-llm` serves by default.
const DEFAULT_CONSOLE_PORT: u16 = 3131;
/// The port it serves its clients on by default.
const DEFAULT_CLIENT_PORT: u16 = 9337;
/// The scheduled task `mesh-llm setup --service` installs on Windows.
const SERVICE_TASK: &str = "mesh-llm";
/// How long a connection to the console has to stay open to count as served.
/// A node that is still starting closes it at once.
const HANGS_UP_WITHIN: Duration = Duration::from_millis(100);
/// How long a node or its service gets to exit once told to.
const END_WAIT: Duration = Duration::from_secs(5);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeState {
    /// The console answers on its port.
    Running,
    /// It takes connections there, and has answered none for a while.
    Silent,
    /// Nothing answers.
    Stopped,
}

/// Whether the node's console serves right now. While it starts, MeshLLM holds
/// the port and closes each connection; a console that serves waits for the
/// request. One that has stopped serving takes connections too, until Windows
/// holds as many as it may and refuses the next.
pub fn probe() -> NodeState {
    match connect() {
        Ok(stream) if !hangs_up(&stream) => NodeState::Running,
        Err(_) if port_is_taken() => NodeState::Running,
        _ => NodeState::Stopped,
    }
}

/// Whether the console answers a request, whatever it says.
pub fn answers() -> bool {
    request("GET", "/api/runtime", None).is_some()
}

/// The port the node serves its clients on, as its console names it.
pub fn client_port() -> Option<u16> {
    let (_, body) = request("GET", "/api/status", None)?;
    let status: serde_json::Value = serde_json::from_str(&body).ok()?;
    status.get("api_port")?.as_u64()?.try_into().ok()
}

/// Whether the other side closes a connection on which nothing was asked.
fn hangs_up(stream: &TcpStream) -> bool {
    if stream.set_read_timeout(Some(HANGS_UP_WITHIN)).is_err() {
        return false;
    }
    match stream.peek(&mut [0]) {
        Ok(read) => read == 0,
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    }
}

/// The console port: 3131, or `MESH_LLM_TRAY_CONSOLE_PORT` for a node
/// started with another `--console` port, such as a test node.
pub fn console_port() -> u16 {
    std::env::var("MESH_LLM_TRAY_CONSOLE_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(DEFAULT_CONSOLE_PORT)
}

fn connect() -> std::io::Result<TcpStream> {
    connect_to(console_port())
}

fn connect_to(port: u16) -> std::io::Result<TcpStream> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300))
}

/// Whether the node watched is the one the background service runs. The
/// service gives its node no `--console`, so that one is on the default port.
pub fn is_the_services() -> bool {
    console_port() == DEFAULT_CONSOLE_PORT
}

/// Whether Start has something to run: setup installed the background service,
/// and it runs the node watched here.
pub fn can_start() -> bool {
    is_the_services() && service_installed()
}

fn service_installed() -> bool {
    hidden("schtasks")
        .args(["/Query", "/TN", SERVICE_TASK])
        .status()
        .is_ok_and(|status| status.success())
}

/// Open the console in the default browser.
pub fn open_console() {
    let url = format!("http://localhost:{}", console_port());
    let _ = hidden("rundll32")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn();
}

/// Start the background service setup installed.
pub fn start() {
    if !is_the_services() {
        return;
    }
    let _ = hidden("schtasks")
        .args(["/Run", "/TN", SERVICE_TASK])
        .spawn();
}

/// The node behind the console port, as Stop found it.
pub struct Serving {
    process: Process,
    /// The service host that runs it, and would start it again.
    service: Option<Process>,
    /// Whether the service's scheduled task has to end with it.
    ends_task: bool,
}

/// Whether any process listens on the console port: a node that starts may hold
/// it long before it answers.
pub fn port_is_taken() -> bool {
    process::listener(console_port()).is_some()
}

/// The node to stop: the process that listens on the console port, not the one
/// an `owner.json` names, since two nodes asked for the same port both write it
/// there. `None` when it is no node of its own, or not this user's to end.
pub fn serving() -> Option<Serving> {
    let process = Process::open(process::listener(console_port())?)?;
    if !process::is_node(&process.program()?) {
        return None;
    }
    let host = service_host();
    let hosted = host
        .as_ref()
        .map(|host| process.parent() == Some(host.pid()));
    Some(Serving {
        process,
        service: host.filter(|_| hosted == Some(true)),
        ends_task: ends_task(hosted, is_the_services()),
    })
}

/// Whether the service's task runs the node watched. `hosted` tells whether
/// the service host started that node, `None` when no host runs. The task may
/// then have been edited to run a script of its owner, which would start the
/// node again as well. Ending a task that does not run does nothing.
fn ends_task(hosted: Option<bool>, on_service_port: bool) -> bool {
    hosted.unwrap_or(on_service_port)
}

impl Serving {
    #[cfg(all(test, windows))]
    pub fn of(pid: u32) -> Option<Self> {
        let process = Process::open(pid)?;
        Some(Self {
            process,
            service: None,
            ends_task: false,
        })
    }

    /// Whether the service's scheduled task started this node, so that running
    /// the task again starts the same one. A node its user started by hand, with
    /// options of its own, is not that one.
    pub fn is_the_tasks(&self) -> bool {
        self.ends_task
            && (self.service.is_some()
                || process::task_scheduler()
                    .is_some_and(|scheduler| self.process.ancestors().contains(&scheduler)))
    }

    /// How long ago this node started.
    pub fn age(&self) -> Option<Duration> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        let started = u64::try_from(self.process.started_at_unix()?).ok()?;
        now.checked_sub(Duration::from_secs(started))
    }

    /// End this node the way `mesh-llm stop` does, which would end every other
    /// node of the PC too. True once it has exited.
    pub fn end(&self) -> bool {
        if self.ends_task {
            // What the task runs starts its node again unless it ends first.
            let _ = hidden("schtasks")
                .args(["/End", "/TN", SERVICE_TASK])
                .status();
        }
        if let Some(host) = &self.service {
            // The host takes the node down with it.
            if !host.gone_within(END_WAIT) {
                force(host);
            }
            if self.process.gone_within(END_WAIT) {
                return true;
            }
        }
        force(&self.process);
        self.process.gone_within(END_WAIT)
    }
}

/// A request left open on a port.
struct Open {
    port: u16,
    stream: TcpStream,
}

impl Open {
    fn ask(port: u16, path: &str) -> Option<Self> {
        let mut stream = connect_to(port).ok()?;
        let head = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(head.as_bytes()).ok()?;
        stream.set_nonblocking(true).ok()?;
        Some(Self { port, stream })
    }

    /// Whether `node` still holds the port and has neither said anything nor
    /// hung up.
    fn waits_for(&self, node: &Process) -> bool {
        process::listener(self.port) == Some(node.pid())
            && self
                .stream
                .peek(&mut [0])
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    }
}

/// A node that says nothing, with a request left open on its console and one on
/// the port of its clients. A node that is only slow answers them in the end,
/// however long it takes; one that no longer serves its connections never does.
pub struct Unanswered {
    pub node: Serving,
    console: Open,
    clients: Option<Open>,
    /// The processor time the node had used when its clients' port was asked,
    /// or when the count started again.
    cpu: Duration,
}

impl Unanswered {
    /// `None` when that node is not this user's to end, or cannot be asked now.
    pub fn ask(client_port: Option<u16>) -> Option<Self> {
        Self::ask_on(serving()?, console_port(), client_port)
    }

    pub fn ask_on(node: Serving, console: u16, client_port: Option<u16>) -> Option<Self> {
        let mut asked = Self {
            console: Open::ask(console, "/api/runtime")?,
            clients: None,
            cpu: Duration::ZERO,
            node,
        };
        asked.ask_clients(client_port);
        Some(asked)
    }

    /// Ask on the port of its clients, again when they got an answer there.
    pub fn ask_clients(&mut self, client_port: Option<u16>) {
        self.clients = Open::ask(client_port.unwrap_or(DEFAULT_CLIENT_PORT), "/v1/models");
        self.count_again();
    }

    /// Count the processor time of the node from now on.
    pub fn count_again(&mut self) {
        self.cpu = self.node.process.cpu_time().unwrap_or_default();
    }

    pub fn console_waits(&self) -> bool {
        self.console.waits_for(&self.node.process)
    }

    /// The processor time the node has used since both ports wait for an
    /// answer. `None` when one of them does not.
    pub fn cpu_if_silent(&self) -> Option<Duration> {
        let waits = |open: &Open| open.waits_for(&self.node.process);
        if !waits(&self.console) || !self.clients.as_ref().is_some_and(waits) {
            return None;
        }
        self.node.process.cpu_time()?.checked_sub(self.cpu)
    }
}

/// End a process and those it started. A node has no window to close, so
/// Windows only ends it by force.
fn force(process: &Process) {
    let _ = hidden("taskkill")
        .args(["/PID", &process.pid().to_string(), "/T", "/F"])
        .status();
}

/// The host of the background service, which records itself as it starts.
fn service_host() -> Option<Process> {
    let record = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("mesh-llm")
        .join("logs")
        .join("service-host.pid");
    let (pid, started_at_unix) = service_record(&std::fs::read_to_string(record).ok()?)?;
    let host = Process::open(pid)?;
    // The id may be another process's by now.
    (host.started_at_unix()?.abs_diff(started_at_unix) <= 2).then_some(host)
}

/// The process id and start time in a service host record.
fn service_record(record: &str) -> Option<(u32, i64)> {
    let mut fields = record.split_whitespace();
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

/// The `mesh-llm.exe` to load and unload models with: the very binary the node
/// runs (its `owner.json` records it), so an older install on PATH never drives
/// a newer node; else the one on PATH, else install.ps1's default.
fn mesh_llm_exe() -> Option<PathBuf> {
    running_node_exe().or_else(installed_exe)
}

/// The binary of the newest runtime slot that serves this console port.
fn running_node_exe() -> Option<PathBuf> {
    let root = std::env::var_os("MESH_LLM_RUNTIME_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|home| PathBuf::from(home).join(".mesh-llm").join("runtime"))
        })?;
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let owner = entry.path().join("owner.json");
            let modified = std::fs::metadata(&owner).and_then(|m| m.modified()).ok()?;
            let json: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&owner).ok()?).ok()?;
            (json.get("api_port")?.as_u64()? == u64::from(console_port())).then_some(())?;
            let exe = PathBuf::from(json.get("mesh_llm_binary")?.as_str()?);
            exe.is_file().then_some((modified, exe))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, exe)| exe)
}

/// `mesh-llm.exe` on PATH, else where install.ps1 puts it by default.
fn installed_exe() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").into_iter().flat_map(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("mesh-llm.exe"))
            .collect::<Vec<_>>()
    });
    let default = std::env::var_os("LOCALAPPDATA").map(|dir| {
        PathBuf::from(dir)
            .join("mesh-llm")
            .join("bin")
            .join("mesh-llm.exe")
    });
    on_path.chain(default).find(|candidate| candidate.is_file())
}

/// The node's admission state, from its loopback-only activity API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activity {
    /// Someone asked the node to act as if its user were active.
    pub held: bool,
    /// Whether the node takes work from the mesh right now.
    pub accepting_remote: bool,
    /// Its config makes a pause lower the node's priority, and nothing else.
    pub deprioritized: bool,
}

/// `None` when the node does not answer or predates the activity API.
pub fn activity() -> Option<Activity> {
    let (status, body) = request("GET", "/api/runtime/activity", None)?;
    let activity: serde_json::Value = (status == 200)
        .then(|| serde_json::from_str(&body).ok())
        .flatten()?;
    let (status, body) = request("GET", "/api/runtime", None)?;
    let runtime: serde_json::Value = (status == 200)
        .then(|| serde_json::from_str(&body).ok())
        .flatten()?;
    activity_in(&activity, &runtime)
}

/// The state in the replies of `/api/runtime/activity` and `/api/runtime`.
fn activity_in(activity: &serde_json::Value, runtime: &serde_json::Value) -> Option<Activity> {
    Some(Activity {
        held: activity.get("override_mode")?.as_str()? == "active",
        accepting_remote: runtime
            .pointer("/capabilities/accepting_remote")?
            .as_bool()?,
        deprioritized: activity
            .get("effective_state")
            .is_some_and(|state| state == "accepting_deprioritized"),
    })
}

/// Hold the node paused, or give the decision back to the node. The node
/// pauses only when `[runtime.activity] enabled = true` in its config, and
/// forgets the hold when it restarts, so the caller repeats it.
pub fn set_held(held: bool) -> bool {
    let reply = if held {
        request("PUT", "/api/runtime/activity/override", Some("\"active\""))
    } else {
        request("DELETE", "/api/runtime/activity/override", None)
    };
    reply.is_some_and(|(status, _)| status == 200)
}

/// The models this node serves itself.
pub fn local_models() -> Option<Vec<Model>> {
    let (status, body) = request("GET", "/api/runtime", None)?;
    let runtime: serde_json::Value = (status == 200)
        .then(|| serde_json::from_str(&body).ok())
        .flatten()?;
    models_in(&runtime)
}

/// The models in a `/api/runtime` reply. Older nodes give fewer fields.
fn models_in(runtime: &serde_json::Value) -> Option<Vec<Model>> {
    let text = |model: &serde_json::Value, key| Some(model.get(key)?.as_str()?.to_string());
    Some(
        runtime
            .get("models")?
            .as_array()?
            .iter()
            .filter_map(|model| {
                let name = text(model, "name")?;
                Some(Model {
                    target: text(model, "instance_id").unwrap_or_else(|| name.clone()),
                    leaving: text(model, "status").as_deref() == Some("shutting down"),
                    name,
                })
            })
            .collect(),
    )
}

/// `mesh-llm unload <target>`, which frees the model's memory. The command
/// reads the owner-control credential the node keeps for its owner.
pub fn unload(target: &str) -> Option<Child> {
    watched("unload", target)
}

/// `mesh-llm load <model>`. Loading can outlast the command's own wait; the
/// node finishes it anyway.
pub fn load(model: &str) -> Option<Child> {
    watched("load", model)
}

/// The same as the tray quits: with nobody left to read its output, a piped
/// command could die on the first line it writes. True when it started.
pub fn load_unwatched(model: &str) -> bool {
    model_command("load", model).is_some_and(|mut command| command.spawn().is_ok())
}

/// The command runs in the background; its output is piped so the caller
/// can log why it failed.
fn watched(verb: &str, model: &str) -> Option<Child> {
    model_command(verb, model)?
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()
}

fn model_command(verb: &str, model: &str) -> Option<Command> {
    let port = console_port().to_string();
    let mut command = hidden(mesh_llm_exe()?);
    command.args([verb, model, "--port", port.as_str()]);
    Some(command)
}

/// One HTTP/1.1 request to the console port; the status and body.
fn request(method: &str, path: &str, body: Option<&str>) -> Option<(u16, String)> {
    let mut stream = connect().ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    let body = body.unwrap_or("");
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).ok()?;
    stream.write_all(body.as_bytes()).ok()?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).ok()?;
    parse_reply(&String::from_utf8_lossy(&reply))
}

fn parse_reply(reply: &str) -> Option<(u16, String)> {
    let (head, body) = reply.split_once("\r\n\r\n")?;
    let status = head.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, body.to_string()))
}

/// A command that never flashes a console window.
pub fn hidden(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn stop_ends_the_task_that_would_start_the_node_again() {
        assert!(ends_task(Some(true), true));
        // The service runs another node than the one watched.
        assert!(!ends_task(Some(false), true));
        // A task that runs its owner's own script records no host.
        assert!(ends_task(None, true));
        assert!(!ends_task(None, false));
    }

    #[test]
    fn a_listening_console_reads_as_running() {
        // Only meaningful when 3131 is free; skip on a machine running a node.
        let addr = SocketAddr::from(([127, 0, 0, 1], DEFAULT_CONSOLE_PORT));
        let Ok(listener) = TcpListener::bind(addr) else {
            return;
        };
        assert_eq!(probe(), NodeState::Running);
        drop(listener);
        assert_eq!(probe(), NodeState::Stopped);
    }

    #[test]
    fn a_node_that_only_holds_its_port_does_not_serve_yet() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        // What MeshLLM does until its console is ready.
        let starting = TcpStream::connect(addr).unwrap();
        drop(listener.accept().unwrap());
        assert!(hangs_up(&starting));
        // A console waits for the request, whether it took the connection yet
        // or not.
        let waiting = TcpStream::connect(addr).unwrap();
        assert!(!hangs_up(&waiting));
        let _taken = listener.accept().unwrap();
        assert!(!hangs_up(&waiting));
    }

    #[test]
    fn a_listed_model_is_unloaded_by_its_instance() {
        let runtime = serde_json::json!({"models": [
            {"name": "a", "instance_id": "runtime-1", "status": "ready"},
            {"name": "a", "instance_id": "runtime-2", "status": "shutting down"},
            {"name": "b"},
        ]});
        let model = |name: &str, target: &str, leaving| Model {
            name: name.into(),
            target: target.into(),
            leaving,
        };
        assert_eq!(
            models_in(&runtime).unwrap(),
            [
                model("a", "runtime-1", false),
                model("a", "runtime-2", true),
                // An older node that names no instance.
                model("b", "b", false),
            ]
        );
        assert_eq!(models_in(&serde_json::json!({})), None);
    }

    #[test]
    fn a_pause_that_only_lowers_the_priority_is_told_apart() {
        // What MeshLLM 0.80.0 replies with `response = "reduce_priority"`.
        let read = |state: &str| {
            let activity = serde_json::json!({"effective_state": state,
                "override_mode": "active", "detector_category": "unavailable"});
            let runtime = serde_json::json!({"capabilities": {"accepting_remote": true}});
            activity_in(&activity, &runtime).unwrap()
        };
        let lowered = read("accepting_deprioritized");
        assert!(lowered.held && lowered.accepting_remote && lowered.deprioritized);
        assert!(!read("accepting").deprioritized);
    }

    #[test]
    fn the_service_host_record_reads() {
        assert_eq!(
            service_record("4312 1797876778\n"),
            Some((4312, 1_797_876_778))
        );
        assert_eq!(service_record(""), None);
        assert_eq!(service_record("4312"), None);
    }

    #[cfg(windows)]
    #[test]
    fn only_a_node_that_says_nothing_on_both_ports_is_silent() {
        let port = |listener: &TcpListener| listener.local_addr().unwrap().port();
        let settle = || std::thread::sleep(Duration::from_millis(100));
        // Windows takes the connections of a program that never does, as it
        // does for a node that no longer serves them.
        let console = TcpListener::bind("127.0.0.1:0").unwrap();
        let clients = TcpListener::bind("127.0.0.1:0").unwrap();
        let this = Serving::of(std::process::id()).unwrap();
        let mut asked = Unanswered::ask_on(this, port(&console), Some(port(&clients))).unwrap();
        settle();
        assert!(asked.console_waits() && asked.cpu_if_silent().is_some());

        // Its clients get an answer, late: it is not frozen.
        let (mut client, _) = clients.accept().unwrap();
        settle();
        assert!(asked.cpu_if_silent().is_some());
        client.write_all(b"H").unwrap();
        settle();
        assert!(asked.console_waits() && asked.cpu_if_silent().is_none());

        // Asked again, it says nothing there any more, then leaves that port.
        asked.ask_clients(Some(port(&clients)));
        settle();
        assert!(asked.cpu_if_silent().is_some());
        let left = port(&clients);
        drop(clients);
        assert!(asked.console_waits() && asked.cpu_if_silent().is_none());
        asked.ask_clients(Some(left));
        assert!(asked.cpu_if_silent().is_none());

        // Its console only hangs up: it runs.
        drop(console.accept().unwrap());
        settle();
        assert!(!asked.console_waits());

        // Another program holds the port.
        let mut other = hidden("ping")
            .args(["-n", "30", "127.0.0.1"])
            .spawn()
            .unwrap();
        let other_node = Serving::of(other.id()).unwrap();
        let asked = Unanswered::ask_on(other_node, port(&console), None).unwrap();
        settle();
        let waits = asked.console_waits();
        let _ = other.kill();
        let _ = other.wait();
        assert!(!waits);
    }

    #[test]
    fn a_reply_splits_into_status_and_body() {
        let reply = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
        assert_eq!(parse_reply(reply), Some((200, "{\"a\":1}".to_string())));
        assert_eq!(
            parse_reply("HTTP/1.1 503 Service Unavailable\r\n\r\n")
                .unwrap()
                .0,
            503
        );
        assert_eq!(parse_reply("garbage"), None);
    }
}
