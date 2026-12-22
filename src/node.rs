//! The local MeshLLM node, seen from outside: whether it answers, the
//! commands a person would type to open, start or stop it, and its local
//! activity API.

use crate::policy::Model;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// The console port `mesh-llm` serves by default.
const DEFAULT_CONSOLE_PORT: u16 = 3131;
/// The scheduled task `mesh-llm setup --service` installs on Windows.
const SERVICE_TASK: &str = "mesh-llm";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeState {
    /// The console answers on its port.
    Running,
    /// Nothing answers.
    Stopped,
}

/// Whether the node's console accepts a connection right now.
pub fn probe() -> NodeState {
    match connect() {
        Ok(_) => NodeState::Running,
        Err(_) => NodeState::Stopped,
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
    let addr = SocketAddr::from(([127, 0, 0, 1], console_port()));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300))
}

/// Whether setup installed the background service, so Start has something to run.
pub fn service_installed() -> bool {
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
    let _ = hidden("schtasks")
        .args(["/Run", "/TN", SERVICE_TASK])
        .spawn();
}

/// Stop the node the way a person would: `mesh-llm stop` ends the service
/// first, so its supervisor cannot restart the node.
pub fn stop() {
    if let Some(exe) = mesh_llm_exe() {
        let _ = hidden(exe).arg("stop").spawn();
    }
}

/// The `mesh-llm.exe` to drive the node with: the very binary the node runs
/// (its `owner.json` records it), so an older install on PATH never gets to
/// stop a newer node; else the one on PATH, else install.ps1's default.
pub fn mesh_llm_exe() -> Option<PathBuf> {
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
    Some(Activity {
        held: activity.get("override_mode")?.as_str()? == "active",
        accepting_remote: runtime
            .pointer("/capabilities/accepting_remote")?
            .as_bool()?,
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
fn hidden(program: impl AsRef<std::ffi::OsStr>) -> Command {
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
