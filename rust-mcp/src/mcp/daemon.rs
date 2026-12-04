//! `mysid start` / `mysid stop`: one real, always-on MCP server *per workspace* that every
//! client's own `mysid` (still spawned the normal way, over stdio, by its existing
//! `{"command": "mysid"}` registration) proxies into when it is launched inside that workspace,
//! instead of handling requests itself. One daemon per project, not one shared across all of
//! them: that way a tool call never has to guess which project it is for, the way a single
//! global daemon serving several clients at once would have to.
//!
//! Transport is loopback TCP, not a Unix socket, so the same code runs on every OS. A random
//! token, written only to a file in the user's own app-data/temp directory, keeps a stray local
//! process from treating this as an open RPC endpoint: this is a dev tool that runs shell
//! commands and edits files, so an unauthenticated local port is not an acceptable default.
//!
//! Lifecycle: `mysid start [path]` spawns `mysid __mcp_daemon <root>` detached (same mechanism as
//! the build worker) and waits for it to announce itself; `mysid stop [path]` kills the one for
//! that workspace by its recorded pid; `mysid stop --all` walks the registry and stops every one.
//! Liveness is always checked by actually connecting, not by trusting the info file: a daemon
//! that crashed leaves a stale file, which the next `start`/`stop`/proxy attempt notices and
//! cleans up.

use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::tools::build::worker::{detach, no_inherit_std_handles};
use crate::tools::workspace::WorkspaceManager;

#[derive(Serialize, Deserialize, Clone)]
struct Info {
    pid: u32,
    port: u16,
    token: String,
    started_ms: u64,
    /// The canonical workspace root this daemon serves, for `stop --all`'s summary.
    workspace: String,
}

fn base_dir() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local_app_data).join("mysid")
    } else {
        std::env::temp_dir().join("mysid")
    }
}

/// One server per workspace, so a tool call is never ambiguous about which project it is for.
fn servers_dir() -> PathBuf {
    let dir = base_dir().join("servers");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Canonicalized and lower-cased so the same project keys to the same file whatever case or
/// relative form a path arrives in (matters most on Windows and macOS). Case is kept: this is
/// the actual path a daemon is told to serve, so the case on disk must survive.
fn canon_root(root: &str) -> String {
    Path::new(root)
        .canonicalize()
        .map(|c| c.to_string_lossy().trim_start_matches(r"\\?\").to_string())
        .unwrap_or_else(|_| root.trim().to_string())
}

/// `canon_root`, lower-cased: for hashing to a registry file only, never as a path to operate on.
fn canon_key(root: &str) -> String {
    canon_root(root).to_lowercase()
}

fn info_path_for(root: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    canon_key(root).hash(&mut hasher);
    servers_dir().join(format!("{:x}.json", hasher.finish()))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn read_info(path: &Path) -> Option<Info> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Written via a temp file + rename so a reader never sees a half-written file.
fn write_info(path: &Path, info: &Info) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string(info).unwrap_or_default())?;
    std::fs::rename(&tmp, path)
}

fn can_connect(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300)).is_ok()
}

/// Four hashes of the time and pid, seeded by the OS's own CSPRNG (what `RandomState` uses to seed
/// a `HashMap`): enough entropy for a loopback-only auth token, no extra dependency.
fn random_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    let mut out = String::new();
    for salt in 0..4u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(now_ms());
        h.write_u64(std::process::id() as u64 ^ salt);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

/// `mysid start [path]`: idempotent for the resolved workspace. `path` lets you start a server
/// for a project without `cd`-ing into it first; with none, the usual cwd/env/pin resolution
/// (the same one every other command uses) picks the workspace.
pub fn start_cmd(root: Option<&str>) -> String {
    let Some(root) = root else {
        return "ERROR: no workspace found here. Run `mysid start` inside a project, or `mysid start <folder>`.".to_string();
    };
    let resolved = canon_root(root);
    let info_path = info_path_for(root);

    if let Some(info) = read_info(&info_path) {
        if can_connect(info.port) {
            return format!(
                "mysid server already running for {} (pid {}, port {}). MCP clients launched there from now on route to it automatically.",
                info.workspace, info.pid, info.port
            );
        }
        let _ = std::fs::remove_file(&info_path); // stale: the process behind it is gone
    }

    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return format!("ERROR: cannot locate mysid executable: {}", e),
    };
    no_inherit_std_handles();
    let spawn = |breakaway: bool| {
        let mut cmd = Command::new(&exe);
        cmd.arg("__mcp_daemon").arg(&resolved).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        detach(&mut cmd, breakaway);
        cmd.spawn()
    };
    if let Err(e) = spawn(true).or_else(|_| spawn(false)) {
        return format!("ERROR: failed to start mysid server: {}", e);
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(info) = read_info(&info_path) {
            if can_connect(info.port) {
                return format!(
                    "mysid server started for {} (pid {}, port {}).\n\
                    MCP clients launched there from now on proxy into it automatically (no config change needed); \
                    restart ones already running so their next call picks it up.\n\
                    `mysid stop` ends it; `mysid start` again reports whether it's up.",
                    info.workspace, info.pid, info.port
                );
            }
        }
    }
    "ERROR: mysid server did not come up within 5s (it may have failed to bind or crashed on start)".to_string()
}

/// `mysid stop [path]` stops the one server for the resolved workspace; `mysid stop --all` walks
/// the registry and stops every one, reporting how many it actually found running.
pub fn stop_cmd(root: Option<&str>, all: bool) -> String {
    if all {
        let dir = servers_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return "mysid: no servers running.".to_string();
        };
        let mut stopped = Vec::new();
        let mut stale = 0u32;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(info) = read_info(&path) else { continue };
            if can_connect(info.port) {
                kill(info.pid);
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(100));
                    if !can_connect(info.port) {
                        break;
                    }
                }
                stopped.push(info.workspace.clone());
            } else {
                stale += 1;
            }
            let _ = std::fs::remove_file(&path);
        }
        if stopped.is_empty() && stale == 0 {
            return "mysid: no servers running.".to_string();
        }
        let mut out = format!("mysid: stopped {} server(s).", stopped.len());
        for w in &stopped {
            out.push_str(&format!("\n  {}", w));
        }
        if stale > 0 {
            out.push_str(&format!("\n({} stale record(s) of crashed servers removed)", stale));
        }
        return out;
    }

    let Some(root) = root else {
        return "ERROR: no workspace found here. Run `mysid stop` inside a project, `mysid stop <folder>`, or `mysid stop --all`.".to_string();
    };
    let info_path = info_path_for(root);
    let Some(info) = read_info(&info_path) else {
        return "mysid server is not running for this workspace.".to_string();
    };
    if !can_connect(info.port) {
        let _ = std::fs::remove_file(&info_path);
        return "mysid server is not running for this workspace (a stale record of a crashed one was removed).".to_string();
    }
    kill(info.pid);
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(100));
        if !can_connect(info.port) {
            break;
        }
    }
    let _ = std::fs::remove_file(&info_path);
    format!("mysid server stopped for {} (pid {}).", info.workspace, info.pid)
}

fn kill(pid: u32) {
    #[cfg(windows)]
    let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/F"]).output();
    #[cfg(unix)]
    let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).output();
}

/// Called from `mcp::run()`: if a daemon for `root` is up, this process (spawned by an MCP
/// client over stdio, exactly as before) becomes a thin proxy into it instead of handling
/// requests itself. Returns `false` (and does nothing) when there is no daemon for this
/// workspace, or it is not actually reachable, so the caller falls back to serving it directly.
pub fn try_proxy(root: Option<&str>) -> bool {
    let Some(root) = root else { return false };
    let Some(info) = read_info(&info_path_for(root)) else { return false };
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
        return false;
    };
    if writeln!(stream, "{}", info.token).is_err() {
        return false;
    }
    eprintln!("mysid: proxying stdio to the shared server for {} (pid {}, port {}).", info.workspace, info.pid, info.port);

    let Ok(mut from_server) = stream.try_clone() else { return false };
    let reader = std::thread::spawn(move || {
        let mut stdout = io::stdout();
        let _ = io::copy(&mut from_server, &mut stdout);
    });
    let mut stdin = io::stdin();
    let _ = io::copy(&mut stdin, &mut stream);
    // Our stdin closed (the client disconnected): tell the server so it can drop this session,
    // then wait for its side of the pipe to finish flushing to our stdout.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = reader.join();
    true
}

/// Entry point of the detached process (`mysid __mcp_daemon <root>`). Never returns in normal
/// operation. Every connection is guaranteed to be for `root` (that is the whole point of one
/// daemon per workspace), so one `WorkspaceManager`, preset and shared, is correct and simpler
/// than giving each connection its own.
pub fn run_daemon(root: &str) {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mysid server: cannot bind 127.0.0.1: {}", e);
            std::process::exit(1);
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            eprintln!("mysid server: cannot read bound address: {}", e);
            std::process::exit(1);
        }
    };

    let mut workspace_mgr = WorkspaceManager::new();
    workspace_mgr.register_and_activate(root, None);
    let workspace = workspace_mgr.get_current().unwrap_or_else(|| root.to_string());
    let workspace_mgr = Arc::new(Mutex::new(workspace_mgr));

    let token = random_token();
    let info = Info { pid: std::process::id(), port, token: token.clone(), started_ms: now_ms(), workspace: workspace.clone() };
    if let Err(e) = write_info(&info_path_for(root), &info) {
        eprintln!("mysid server: cannot write info file: {}", e);
        std::process::exit(1);
    }
    eprintln!("mysid: server for {} listening on 127.0.0.1:{} (pid {})", workspace, port, info.pid);

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let token = token.clone();
        let workspace_mgr = Arc::clone(&workspace_mgr);
        std::thread::spawn(move || serve_connection(stream, &token, workspace_mgr));
    }
}

fn serve_connection(stream: TcpStream, token: &str, workspace_mgr: Arc<Mutex<WorkspaceManager>>) {
    let Ok(clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(clone);
    let mut writer = stream;

    let mut first = String::new();
    if reader.read_line(&mut first).is_err() || first.trim() != token {
        return; // wrong or missing token: not a real mysid client
    }

    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break, // EOF or a dropped connection
            Ok(_) => {}
        }
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            continue;
        }
        super::handle_request_line(trimmed, &workspace_mgr, &mut writer);
    }
}
