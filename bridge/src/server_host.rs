//! Echo VR Launcher Server Host reader & controller (supports both Echo-RS and legacy nEVR).
//!
//! Reads and controls the launcher's server host data folder:
//! - Windows: `%LOCALAPPDATA%\EchoVR_Launcher\server-host\`
//! - Linux:   `~/.local/share/EchoVR_Launcher/server-host/`
//!
//! Supported protocols (auto-detected):
//! 1. **Echo-RS (`rust-server-host` plugin):**
//!    - `config.json`: `server_count`, `udp_port`, `frame_hz`, `region`, `guilds`, `want_running`, etc.
//!    - `alive`: Unix timestamp rewritten while `EchoVR_Launcher --server-host` runs (fresh <= 20 s).
//!    - `supervisor-status.json`: Echo-RS supervisor state (`stopped`, `starting`, `running`,
//!      `draining`, `updating`, `backoff`, `failed`), `version`, `pid`, `restarts`, `last_error`.
//!    - `server-status.json`: live per-instance match/player status written by `echo-rust-server`.
//!    - `control`: newline-delimited JSON commands (`{"cmd":"start"}`, `{"cmd":"drain"}`, `{"cmd":"stop"}`).
//! 2. **Legacy nEVR (`servers.json`):**
//!    - `servers.json`, `alive`, `servers/<name>/status.json`, and `servers/<name>/control`.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Official supervisor heartbeat constants (`src/core/server_host/status.rs` & `supervisor.rs`).
pub const STATUS_HEARTBEAT_S: i64 = 15;
pub const STATUS_FRESH_WINDOW_S: i64 = 3 * STATUS_HEARTBEAT_S; // 45 s
pub const ALIVE_FRESH_WINDOW_S: i64 = 20;

/// Raw server state from `servers/<name>/status.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RawState {
    Starting,
    AwaitingApproval,
    Registered,
    InSession,
    Stopping,
    Backoff,
    Failed,
    #[default]
    Stopped,
}

/// Raw JSON schema of `servers/<name>/status.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RawStatus {
    pub name: String,
    pub state: RawState,
    pub since: i64,
    pub updated: i64,
    pub pid: u32,
    pub port: u16,
    pub public_ip: String,
    pub runtime: String,
    pub session: String,
    pub matches: u32,
    pub restarts: u32,
    pub registrations: u32,
    pub last_exit: Option<i32>,
    pub reason: Option<String>,
    pub last_error: String,
    pub next_start: i64,
    pub sign_in_url: String,
    pub sign_in_expires: i64,
}

impl RawStatus {
    pub fn fresh(&self, now: i64) -> bool {
        self.updated > 0 && (now - self.updated).abs() <= STATUS_FRESH_WINDOW_S
    }
}

/// Clean effective state for Home Assistant and the launcher plugin UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveState {
    Stopped,
    Starting,
    AwaitingApproval,
    Ready,
    InMatch,
    /// `run == false` while currently hosting a match (`in_session`): finishes match then stops.
    Draining,
    Stopping,
    Backoff,
    Failed,
}

impl EffectiveState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::AwaitingApproval => "Approve sign-in",
            Self::Ready => "Ready",
            Self::InMatch => "In a match",
            Self::Draining => "Queued for shutdown",
            Self::Stopping => "Stopping",
            Self::Backoff => "Waiting to restart",
            Self::Failed => "Error",
        }
    }

    pub fn is_live(self) -> bool {
        !matches!(self, Self::Stopped)
    }
}

/// Overall host state across all configured server instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    NoServers,
    Stopped,
    Starting,
    Ready,
    InMatch,
    Draining,
    Stopping,
    Error,
}

impl HostState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoServers => "No servers configured",
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::Ready => "Ready",
            Self::InMatch => "In a match",
            Self::Draining => "Queued for shutdown",
            Self::Stopping => "Stopping",
            Self::Error => "Error",
        }
    }
}

/// Snapshot of a single configured server instance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerSnapshot {
    pub name: String,
    pub port: u16,
    pub run: bool,
    pub regions: String,
    pub guilds: String,
    pub state: EffectiveState,
    pub state_label: String,
    pub alive: bool,
    pub in_match: bool,
    pub queued_shutdown: bool,
    pub public_ip: String,
    pub runtime: String,
    pub session: String,
    pub matches: u32,
    pub restarts: u32,
    pub registrations: u32,
    pub uptime_s: i64,
    pub pid: u32,
    pub last_error: String,
    pub reason: String,
    pub next_start_in_s: i64,
    pub sign_in_url: String,
}

/// Complete snapshot of the Echo VR Launcher Server Host (Echo-RS or legacy nEVR).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostSnapshot {
    pub timestamp: i64,
    pub data_dir: String,
    pub data_dir_found: bool,
    /// Detected server host backend: `"echo_rs"`, `"nevr"`, or `"none"`.
    #[serde(default)]
    pub backend: String,
    pub supervisor_running: bool,
    pub state: HostState,
    pub state_label: String,
    pub total_servers: usize,
    pub active_servers: usize,
    pub ready_servers: usize,
    pub in_match_servers: usize,
    pub draining_servers: usize,
    pub starting_servers: usize,
    pub stopping_servers: usize,
    pub error_servers: usize,
    pub stopped_servers: usize,
    pub total_matches: u64,
    pub servers: Vec<ServerSnapshot>,
}

/// Default path to the official Echo VR Launcher's `server-host` folder.
pub fn default_server_host_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("EchoVR_Launcher")
        .join("server-host")
}

pub fn resolve_server_host_dir(override_dir: &str) -> PathBuf {
    let trimmed = override_dir.trim();
    if trimmed.is_empty() {
        default_server_host_dir()
    } else {
        PathBuf::from(trimmed)
    }
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---- Echo-RS schema types ----

const ECHO_RS_SUPERVISOR_FRESH_S: i64 = 20;
const ECHO_RS_LIVE_FRESH_S: i64 = 30;
const ECHO_RS_MAX_SERVERS: u16 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    EchoRs,
    LegacyNevr,
    None,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct EchoRsConfig {
    server_count: u16,
    udp_port: u16,
    frame_hz: u16,
    region: String,
    guilds: String,
    public_ip: String,
    use_playit: bool,
    playit_tunnels: String,
    want_running: bool,
}

impl Default for EchoRsConfig {
    fn default() -> Self {
        Self {
            server_count: 4,
            udp_port: 6792,
            frame_hz: 120,
            region: "default".into(),
            guilds: String::new(),
            public_ip: String::new(),
            use_playit: false,
            playit_tunnels: String::new(),
            want_running: false,
        }
    }
}

impl EchoRsConfig {
    fn effective_server_count(&self) -> usize {
        let wanted = self.server_count.clamp(1, ECHO_RS_MAX_SERVERS) as usize;
        if self.use_playit {
            let tunnels = count_playit_tunnels(&self.playit_tunnels);
            if tunnels > 0 {
                return wanted.min(tunnels);
            }
        }
        wanted
    }
}

fn count_playit_tunnels(text: &str) -> usize {
    let mut total = 0usize;
    for entry in text
        .split([',', ' ', '\n', '\r', '\t', ';'])
        .map(str::trim)
        .filter(|g| !g.is_empty())
    {
        let g = entry.trim_start_matches("udp://");
        let Some((host, ports)) = g.rsplit_once(':') else {
            continue;
        };
        if host.is_empty() {
            continue;
        }
        let port = |p: &str| p.trim().parse::<u16>().ok().filter(|&p| p > 0);
        match ports.split_once('-') {
            Some((a, b)) => {
                if let (Some(a), Some(b)) = (port(a), port(b)) {
                    if b >= a && b - a < ECHO_RS_MAX_SERVERS {
                        total += usize::from(b - a) + 1;
                    }
                }
            }
            None => {
                if port(ports).is_some() {
                    total += 1;
                }
            }
        }
    }
    total
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum EchoRsSupervisorState {
    #[default]
    Stopped,
    Starting,
    Running,
    Draining,
    Updating,
    Backoff,
    Failed,
}

impl EchoRsSupervisorState {
    fn is_live(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Draining)
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct EchoRsSupervisorStatus {
    state: EchoRsSupervisorState,
    since: i64,
    updated: i64,
    pid: u32,
    version: String,
    restarts: u32,
    last_error: String,
    next_start: i64,
}

impl EchoRsSupervisorStatus {
    fn fresh(&self, now: i64) -> bool {
        self.updated > 0 && (now - self.updated).abs() <= ECHO_RS_SUPERVISOR_FRESH_S
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct EchoRsLiveStatus {
    updated: u64,
    servers: Vec<EchoRsLiveInstance>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct EchoRsLiveInstance {
    instance: u64,
    port: u16,
    session: Option<EchoRsLiveSession>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct EchoRsLiveSession {
    mode: String,
    map: String,
    lobby: String,
    players: Vec<EchoRsLivePlayer>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct EchoRsLivePlayer {
    #[allow(dead_code)]
    name: String,
}

fn has_echo_rs_binary(dir: &Path) -> bool {
    dir.join("bin/echo-rust-server.exe").is_file() || dir.join("bin/echo-rust-server").is_file()
}

fn detect_backend(dir: &Path, now: i64) -> BackendKind {
    if !dir.is_dir() {
        return BackendKind::None;
    }
    let has_echo_rs_files = dir.join("config.json").is_file()
        || dir.join("supervisor-status.json").is_file()
        || has_echo_rs_binary(dir);
    let has_legacy = dir.join("servers.json").is_file();

    match (has_echo_rs_files, has_legacy) {
        (true, false) => BackendKind::EchoRs,
        (false, true) => BackendKind::LegacyNevr,
        (false, false) => BackendKind::None,
        (true, true) => {
            // If Echo-RS supervisor status is fresh, prefer Echo-RS.
            let sup: Option<EchoRsSupervisorStatus> =
                std::fs::read_to_string(dir.join("supervisor-status.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok());
            if sup.is_some_and(|s| s.fresh(now)) {
                return BackendKind::EchoRs;
            }
            // Otherwise prefer whichever config/status file was modified more recently.
            let mtime = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let echo_t = mtime(dir.join("supervisor-status.json"))
                .or_else(|| mtime(dir.join("config.json")));
            let legacy_t = mtime(dir.join("servers.json"));
            match (echo_t, legacy_t) {
                (Some(e), Some(l)) if e >= l => BackendKind::EchoRs,
                (Some(_), None) => BackendKind::EchoRs,
                _ => BackendKind::LegacyNevr,
            }
        }
    }
}

/// Reads the live snapshot of the Echo VR Launcher server host (Echo-RS or legacy nEVR) at `dir`.
pub fn read_snapshot(dir: &Path, now: i64) -> HostSnapshot {
    match detect_backend(dir, now) {
        BackendKind::EchoRs => read_echo_rs_snapshot(dir, now),
        BackendKind::LegacyNevr => read_legacy_snapshot(dir, now),
        BackendKind::None => HostSnapshot {
            timestamp: now,
            data_dir: dir.display().to_string(),
            data_dir_found: false,
            backend: "none".into(),
            supervisor_running: false,
            state: HostState::NoServers,
            state_label: HostState::NoServers.label().to_string(),
            total_servers: 0,
            active_servers: 0,
            ready_servers: 0,
            in_match_servers: 0,
            draining_servers: 0,
            starting_servers: 0,
            stopping_servers: 0,
            error_servers: 0,
            stopped_servers: 0,
            total_matches: 0,
            servers: Vec::new(),
        },
    }
}

fn read_echo_rs_snapshot(dir: &Path, now: i64) -> HostSnapshot {
    let cfg: EchoRsConfig = std::fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let sup: EchoRsSupervisorStatus = std::fs::read_to_string(dir.join("supervisor-status.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let live_raw: Option<EchoRsLiveStatus> =
        std::fs::read_to_string(dir.join("server-status.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());

    let alive_file_fresh = std::fs::read_to_string(dir.join("alive"))
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .is_some_and(|at| (now - at).abs() <= ALIVE_FRESH_WINDOW_S);
    let sup_fresh = sup.fresh(now);
    let supervisor_running = alive_file_fresh || sup_fresh;

    let live_fresh = live_raw.as_ref().filter(|l| {
        sup_fresh
            && sup.state.is_live()
            && l.updated > 0
            && (now - l.updated as i64).abs() <= ECHO_RS_LIVE_FRESH_S
    });

    let configured_count = cfg.effective_server_count();
    let live_len = live_fresh.map_or(0, |l| l.servers.len());
    let total = configured_count.max(live_len);

    let hz = if cfg.frame_hz == 180 { 180 } else { 120 };
    let runtime = if sup.version.is_empty() {
        format!("Echo-RS ({hz} Hz)")
    } else {
        format!("Echo-RS {} ({hz} Hz)", sup.version)
    };

    let mut servers = Vec::with_capacity(total);
    for i in 0..total {
        let live_inst = live_fresh.and_then(|l| {
            l.servers
                .iter()
                .find(|s| s.instance as usize == i)
                .or_else(|| l.servers.get(i))
        });
        let port = live_inst
            .map(|l| l.port)
            .filter(|&p| p > 0)
            .unwrap_or_else(|| cfg.udp_port.saturating_add(i as u16));
        let sess = live_inst.and_then(|l| l.session.as_ref());

        let effective = if !sup_fresh {
            EffectiveState::Stopped
        } else {
            match sup.state {
                EchoRsSupervisorState::Stopped => EffectiveState::Stopped,
                EchoRsSupervisorState::Starting | EchoRsSupervisorState::Updating => {
                    EffectiveState::Starting
                }
                EchoRsSupervisorState::Backoff => EffectiveState::Backoff,
                EchoRsSupervisorState::Failed => EffectiveState::Failed,
                EchoRsSupervisorState::Draining => {
                    if sess.is_some() {
                        EffectiveState::Draining
                    } else {
                        EffectiveState::Stopping
                    }
                }
                EchoRsSupervisorState::Running => {
                    if sess.is_some() {
                        if !cfg.want_running {
                            EffectiveState::Draining
                        } else {
                            EffectiveState::InMatch
                        }
                    } else if !cfg.want_running {
                        EffectiveState::Stopping
                    } else {
                        EffectiveState::Ready
                    }
                }
            }
        };

        let alive = effective.is_live();
        let in_match = matches!(effective, EffectiveState::InMatch | EffectiveState::Draining);
        let queued_shutdown = matches!(effective, EffectiveState::Draining)
            || (alive && effective == EffectiveState::Stopping);

        let session_str = match sess {
            Some(s) if alive => {
                let players = s.players.len();
                let mut parts = Vec::new();
                if !s.mode.is_empty() {
                    parts.push(s.mode.clone());
                }
                if !s.map.is_empty() {
                    parts.push(s.map.clone());
                }
                parts.push(format!("{players}p"));
                if !s.lobby.is_empty() {
                    parts.push(s.lobby.clone());
                }
                parts.join(" · ")
            }
            _ => String::new(),
        };

        let uptime_s = if alive && sup.since > 0 {
            (now - sup.since).max(0)
        } else {
            0
        };
        let next_start_in_s = if alive && sup.next_start > now {
            sup.next_start - now
        } else {
            0
        };

        servers.push(ServerSnapshot {
            name: format!("echo-rs-{}", i + 1),
            port,
            run: cfg.want_running,
            regions: cfg.region.clone(),
            guilds: cfg.guilds.clone(),
            state: effective,
            state_label: effective.label().to_string(),
            alive,
            in_match,
            queued_shutdown,
            public_ip: cfg.public_ip.clone(),
            runtime: runtime.clone(),
            session: session_str,
            matches: 0,
            restarts: sup.restarts,
            registrations: 0,
            uptime_s,
            pid: if alive { sup.pid } else { 0 },
            last_error: sup.last_error.clone(),
            reason: String::new(),
            next_start_in_s,
            sign_in_url: String::new(),
        });
    }

    let mut active_servers = 0;
    let mut ready_servers = 0;
    let mut in_match_servers = 0;
    let mut draining_servers = 0;
    let mut starting_servers = 0;
    let mut stopping_servers = 0;
    let mut error_servers = 0;
    let mut stopped_servers = 0;

    for s in &servers {
        if s.alive {
            active_servers += 1;
        }
        match s.state {
            EffectiveState::Ready => ready_servers += 1,
            EffectiveState::InMatch => in_match_servers += 1,
            EffectiveState::Draining => draining_servers += 1,
            EffectiveState::Starting | EffectiveState::AwaitingApproval => starting_servers += 1,
            EffectiveState::Stopping => stopping_servers += 1,
            EffectiveState::Backoff | EffectiveState::Failed => error_servers += 1,
            EffectiveState::Stopped => stopped_servers += 1,
        }
    }

    let state = if sup_fresh && sup.state == EchoRsSupervisorState::Failed {
        HostState::Error
    } else {
        compute_host_state(
            &servers,
            active_servers,
            ready_servers,
            in_match_servers,
            draining_servers,
            starting_servers,
            stopping_servers,
            error_servers,
        )
    };

    HostSnapshot {
        timestamp: now,
        data_dir: dir.display().to_string(),
        data_dir_found: true,
        backend: "echo_rs".into(),
        supervisor_running,
        state,
        state_label: state.label().to_string(),
        total_servers: servers.len(),
        active_servers,
        ready_servers,
        in_match_servers,
        draining_servers,
        starting_servers,
        stopping_servers,
        error_servers,
        stopped_servers,
        total_matches: 0,
        servers,
    }
}

/// Reads the live snapshot of the legacy nEVR server host (`servers.json`) at `dir`.
fn read_legacy_snapshot(dir: &Path, now: i64) -> HostSnapshot {
    let servers_json_path = dir.join("servers.json");
    let data_dir_found = dir.is_dir() && servers_json_path.is_file();

    let raw_cfg: Value = std::fs::read_to_string(&servers_json_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);

    let configured = raw_cfg
        .get("servers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let alive_file_fresh = std::fs::read_to_string(dir.join("alive"))
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .is_some_and(|at| (now - at).abs() <= ALIVE_FRESH_WINDOW_S);

    let mut servers = Vec::with_capacity(configured.len());
    let mut any_fresh_live = false;

    for entry in &configured {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let port = entry.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        let run = entry.get("run").and_then(Value::as_bool).unwrap_or(false);
        let regions = entry
            .get("regions")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let guilds = entry
            .get("guilds")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let status_path = dir.join("servers").join(&name).join("status.json");
        let st: Option<RawStatus> = std::fs::read_to_string(&status_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());

        let snap = build_server_snapshot(name, port, run, regions, guilds, st.as_ref(), now);
        if snap.alive {
            any_fresh_live = true;
        }
        servers.push(snap);
    }

    let supervisor_running = alive_file_fresh || any_fresh_live;

    let mut active_servers = 0;
    let mut ready_servers = 0;
    let mut in_match_servers = 0;
    let mut draining_servers = 0;
    let mut starting_servers = 0;
    let mut stopping_servers = 0;
    let mut error_servers = 0;
    let mut stopped_servers = 0;
    let mut total_matches: u64 = 0;

    for s in &servers {
        total_matches += u64::from(s.matches);
        if s.alive {
            active_servers += 1;
        }
        match s.state {
            EffectiveState::Ready => ready_servers += 1,
            EffectiveState::InMatch => in_match_servers += 1,
            EffectiveState::Draining => draining_servers += 1,
            EffectiveState::Starting | EffectiveState::AwaitingApproval => starting_servers += 1,
            EffectiveState::Stopping => stopping_servers += 1,
            EffectiveState::Backoff | EffectiveState::Failed => error_servers += 1,
            EffectiveState::Stopped => stopped_servers += 1,
        }
    }

    let state = compute_host_state(
        &servers,
        active_servers,
        ready_servers,
        in_match_servers,
        draining_servers,
        starting_servers,
        stopping_servers,
        error_servers,
    );

    HostSnapshot {
        timestamp: now,
        data_dir: dir.display().to_string(),
        data_dir_found,
        backend: if data_dir_found {
            "nevr".into()
        } else {
            "none".into()
        },
        supervisor_running,
        state,
        state_label: state.label().to_string(),
        total_servers: servers.len(),
        active_servers,
        ready_servers,
        in_match_servers,
        draining_servers,
        starting_servers,
        stopping_servers,
        error_servers,
        stopped_servers,
        total_matches,
        servers,
    }
}

fn build_server_snapshot(
    name: String,
    port: u16,
    run: bool,
    regions: String,
    guilds: String,
    st: Option<&RawStatus>,
    now: i64,
) -> ServerSnapshot {
    let fresh = st.is_some_and(|s| s.fresh(now));
    let raw_state = st.map(|s| s.state).unwrap_or(RawState::Stopped);

    let effective = match st {
        None => EffectiveState::Stopped,
        Some(_) if !fresh => EffectiveState::Stopped,
        Some(_) if raw_state == RawState::Stopped => EffectiveState::Stopped,
        Some(_) if !run && raw_state == RawState::InSession => EffectiveState::Draining,
        Some(_) if !run => EffectiveState::Stopping,
        Some(_) => match raw_state {
            RawState::Starting => EffectiveState::Starting,
            RawState::AwaitingApproval => EffectiveState::AwaitingApproval,
            RawState::Registered => EffectiveState::Ready,
            RawState::InSession => EffectiveState::InMatch,
            RawState::Stopping => EffectiveState::Stopping,
            RawState::Backoff => EffectiveState::Backoff,
            RawState::Failed => EffectiveState::Failed,
            RawState::Stopped => EffectiveState::Stopped,
        },
    };

    let alive = effective.is_live();
    let in_match = matches!(effective, EffectiveState::InMatch | EffectiveState::Draining);
    let queued_shutdown = matches!(effective, EffectiveState::Draining)
        || (!run && alive && effective == EffectiveState::Stopping);

    let (
        public_ip,
        runtime,
        session,
        matches,
        restarts,
        registrations,
        uptime_s,
        pid,
        last_error,
        reason,
        next_start_in_s,
        sign_in_url,
    ) = match st {
        Some(s) => (
            s.public_ip.clone(),
            s.runtime.clone(),
            if alive { s.session.clone() } else { String::new() },
            s.matches,
            s.restarts,
            s.registrations,
            if alive && s.since > 0 {
                (now - s.since).max(0)
            } else {
                0
            },
            if alive { s.pid } else { 0 },
            s.last_error.clone(),
            s.reason.clone().unwrap_or_default(),
            if alive && s.next_start > now {
                s.next_start - now
            } else {
                0
            },
            if effective == EffectiveState::AwaitingApproval {
                s.sign_in_url.clone()
            } else {
                String::new()
            },
        ),
        None => Default::default(),
    };

    ServerSnapshot {
        name,
        port,
        run,
        regions,
        guilds,
        state: effective,
        state_label: effective.label().to_string(),
        alive,
        in_match,
        queued_shutdown,
        public_ip,
        runtime,
        session,
        matches,
        restarts,
        registrations,
        uptime_s,
        pid,
        last_error,
        reason,
        next_start_in_s,
        sign_in_url,
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_host_state(
    servers: &[ServerSnapshot],
    active: usize,
    ready: usize,
    in_match: usize,
    draining: usize,
    starting: usize,
    stopping: usize,
    errors: usize,
) -> HostState {
    if servers.is_empty() {
        return HostState::NoServers;
    }
    if active == 0 {
        return HostState::Stopped;
    }
    // If every live server is draining/stopping and none are set to keep running:
    let any_want_run = servers.iter().any(|s| s.run);
    if !any_want_run {
        if draining > 0 {
            return HostState::Draining;
        }
        return HostState::Stopping;
    }
    if in_match > 0 {
        return HostState::InMatch;
    }
    if ready > 0 {
        return HostState::Ready;
    }
    if starting > 0 {
        return HostState::Starting;
    }
    if draining > 0 {
        return HostState::Draining;
    }
    if errors > 0 {
        return HostState::Error;
    }
    if stopping > 0 {
        return HostState::Stopping;
    }
    HostState::Stopped
}

// ---- Actions ----

/// Mutates `run` on matching servers in `servers.json`, preserving every other JSON key untouched.
/// Returns the list of affected server names.
fn update_servers_run(dir: &Path, target: Option<&str>, run: bool) -> Result<Vec<String>> {
    let path = dir.join("servers.json");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("could not read {} (is Server Host set up in the launcher?)", path.display()))?;
    let mut doc: Value = serde_json::from_str(&text)
        .with_context(|| format!("invalid JSON in {}", path.display()))?;

    let arr = doc
        .get_mut("servers")
        .and_then(Value::as_array_mut)
        .context("servers.json has no 'servers' array")?;

    let mut matched = Vec::new();
    for item in arr.iter_mut() {
        let Some(name) = item.get("name").and_then(Value::as_str).map(str::to_string) else {
            continue;
        };
        if target.is_none_or(|t| t == name) {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("run".to_string(), Value::Bool(run));
                matched.push(name);
            }
        }
    }

    if let Some(t) = target {
        if matched.is_empty() {
            bail!("no server named '{t}' in servers.json");
        }
    } else if matched.is_empty() {
        bail!("no servers configured in servers.json — add at least one server in the launcher's Server host tab first");
    }

    let part = path.with_extension("json.part");
    let out = serde_json::to_string_pretty(&doc)?;
    std::fs::write(&part, &out).with_context(|| format!("write {}", part.display()))?;
    std::fs::rename(&part, &path).with_context(|| format!("replace {}", path.display()))?;
    Ok(matched)
}

/// Appends one control command (`stop-now`, `restart`, `apply`) to `servers/<name>/control`.
pub fn send_control(dir: &Path, server_name: &str, cmd: &str) -> Result<()> {
    let server_dir = dir.join("servers").join(server_name);
    std::fs::create_dir_all(&server_dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(server_dir.join("control"))
        .with_context(|| format!("open control file for {server_name}"))?;
    writeln!(f, "{cmd}")?;
    Ok(())
}

// ---- Echo-RS control helpers ----

fn update_echo_rs_want_running(dir: &Path, want_running: bool) -> Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("config.json");
    let mut doc: Value = if path.is_file() {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        serde_json::from_str(&text)
            .with_context(|| format!("invalid JSON in {}", path.display()))?
    } else {
        serde_json::json!({})
    };
    let obj = doc
        .as_object_mut()
        .context("config.json root must be a JSON object")?;
    obj.insert("want_running".to_string(), Value::Bool(want_running));

    let part = path.with_extension("json.part");
    std::fs::write(&part, serde_json::to_string_pretty(&doc)?)
        .with_context(|| format!("write {}", part.display()))?;
    std::fs::rename(&part, &path).with_context(|| format!("replace {}", path.display()))?;

    let cfg: EchoRsConfig = serde_json::from_value(doc).unwrap_or_default();
    let count = cfg.effective_server_count();
    Ok((1..=count).map(|i| format!("echo-rs-{i}")).collect())
}

fn send_echo_rs_control(dir: &Path, cmd: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("control"))
        .with_context(|| format!("open {}", dir.join("control").display()))?;
    writeln!(f, "{{\"cmd\":\"{cmd}\"}}")?;
    Ok(())
}

/// Queues ALL configured servers for graceful shutdown.
/// - Echo-RS: sets `want_running = false` in `config.json` and sends `{"cmd":"drain"}` to `control`.
/// - Legacy nEVR: sets `run = false` in `servers.json`.
pub fn queue_shutdown_all(dir: &Path) -> Result<Vec<String>> {
    match detect_backend(dir, now_unix()) {
        BackendKind::EchoRs => {
            let names = update_echo_rs_want_running(dir, false)?;
            let _ = send_echo_rs_control(dir, "drain");
            Ok(names)
        }
        _ => update_servers_run(dir, None, false),
    }
}

/// Immediately shuts down ALL configured servers.
/// - Echo-RS: sets `want_running = false` in `config.json` and sends `{"cmd":"stop"}` to `control`.
/// - Legacy nEVR: sets `run = false` in `servers.json` + writes `stop-now` to each `control` file.
pub fn shutdown_now_all(dir: &Path) -> Result<Vec<String>> {
    match detect_backend(dir, now_unix()) {
        BackendKind::EchoRs => {
            let names = update_echo_rs_want_running(dir, false)?;
            let _ = send_echo_rs_control(dir, "stop");
            Ok(names)
        }
        _ => {
            let names = update_servers_run(dir, None, false)?;
            for name in &names {
                let _ = send_control(dir, name, "stop-now");
            }
            Ok(names)
        }
    }
}

/// Starts ALL configured servers and spawns `EchoVR_Launcher --server-host` if needed.
pub fn start_all(dir: &Path, launcher_exe: Option<&Path>) -> Result<Vec<String>> {
    match detect_backend(dir, now_unix()) {
        BackendKind::EchoRs => {
            let names = update_echo_rs_want_running(dir, true)?;
            ensure_supervisor_running(dir, launcher_exe)?;
            send_echo_rs_control(dir, "start")?;
            Ok(names)
        }
        _ => {
            let names = update_servers_run(dir, None, true)?;
            ensure_supervisor_running(dir, launcher_exe)?;
            Ok(names)
        }
    }
}

/// Per-server action helper (on Echo-RS, all instances share one supervised pool).
pub fn server_action(
    dir: &Path,
    name: &str,
    action: &str,
    launcher_exe: Option<&Path>,
) -> Result<()> {
    if detect_backend(dir, now_unix()) == BackendKind::EchoRs {
        match action {
            "start" => {
                start_all(dir, launcher_exe)?;
            }
            "queue_shutdown" => {
                queue_shutdown_all(dir)?;
            }
            "stop_now" => {
                shutdown_now_all(dir)?;
            }
            "restart" => {
                let _ = send_echo_rs_control(dir, "stop");
                start_all(dir, launcher_exe)?;
            }
            other => bail!("unknown server action '{other}'"),
        }
        return Ok(());
    }
    match action {
        "start" => {
            update_servers_run(dir, Some(name), true)?;
            ensure_supervisor_running(dir, launcher_exe)?;
        }
        "queue_shutdown" => {
            update_servers_run(dir, Some(name), false)?;
        }
        "stop_now" => {
            update_servers_run(dir, Some(name), false)?;
            send_control(dir, name, "stop-now")?;
        }
        "restart" => {
            send_control(dir, name, "restart")?;
        }
        other => bail!("unknown server action '{other}'"),
    }
    Ok(())
}

/// Checks if the official `--server-host` supervisor is alive and spawns it if not.
pub fn ensure_supervisor_running(dir: &Path, launcher_exe: Option<&Path>) -> Result<()> {
    let now = now_unix();
    let snap = read_snapshot(dir, now);
    if snap.supervisor_running {
        return Ok(());
    }
    let exe = launcher_exe
        .filter(|p| p.is_file())
        .map(Path::to_path_buf)
        .or_else(detect_launcher_exe)
        .context(
            "could not find EchoVR_Launcher executable to start the server supervisor — open the Echo VR Launcher once or set its path in Bridge Settings",
        )?;

    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--server-host")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    cmd.spawn()
        .with_context(|| format!("failed to launch {} --server-host", exe.display()))?;
    tracing::info!("spawned {} --server-host", exe.display());
    Ok(())
}

/// Attempts to locate the official `EchoVR_Launcher` executable automatically:
/// 1. Currently running `EchoVR_Launcher` process (most accurate!)
/// 2. Windows Registry Run / Uninstall / common install directories
pub fn detect_launcher_exe() -> Option<PathBuf> {
    // 1. Check currently running processes for EchoVR_Launcher.
    {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
        for proc in sys.processes().values() {
            let pname = proc.name().to_string_lossy().to_ascii_lowercase();
            if pname == "echovr_launcher.exe" || pname == "echovr_launcher" {
                if let Some(exe) = proc.exe() {
                    if exe.is_file() {
                        return Some(exe.to_path_buf());
                    }
                }
            }
        }
    }

    // 2. Windows Registry Run entries (e.g. launcher tray or server-host autostart).
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(run) = hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run") {
            for (name, _) in run.enum_values().flatten() {
                if let Ok(val) = run.get_value::<String, _>(&name) {
                    if val.to_ascii_lowercase().contains("echovr_launcher") {
                        if let Some(p) = extract_exe_from_cmdline(&val) {
                            if p.is_file() {
                                return Some(p);
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Common install paths.
    let mut candidates = Vec::new();
    #[cfg(windows)]
    {
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(local.join("Programs").join("EchoVR_Launcher").join("EchoVR_Launcher.exe"));
            candidates.push(local.join("EchoVR_Launcher").join("EchoVR_Launcher.exe"));
        }
        candidates.push(PathBuf::from(r"C:\Program Files\EchoVR_Launcher\EchoVR_Launcher.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files (x86)\EchoVR_Launcher\EchoVR_Launcher.exe"));
        if let Some(desktop) = dirs::desktop_dir() {
            candidates.push(desktop.join("EchoVR_Launcher").join("EchoVR_Launcher.exe"));
            candidates.push(desktop.join("EchoVR_Launcher.exe"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local/bin/EchoVR_Launcher"));
            candidates.push(home.join("Applications/EchoVR_Launcher"));
        }
        candidates.push(PathBuf::from("/usr/local/bin/EchoVR_Launcher"));
        candidates.push(PathBuf::from("/usr/bin/EchoVR_Launcher"));
    }

    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(windows)]
fn extract_exe_from_cmdline(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        Some(PathBuf::from(&rest[..end]))
    } else {
        trimmed.split_whitespace().next().map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn setup_fake_host(dir: &Path, now: i64) {
        std::fs::create_dir_all(dir.join("servers/echo-1")).unwrap();
        std::fs::create_dir_all(dir.join("servers/echo-2")).unwrap();
        std::fs::write(dir.join("alive"), now.to_string()).unwrap();
        let cfg = json!({
            "version": "pc-latest",
            "custom_keep_me": 42,
            "servers": [
                { "name": "echo-1", "port": 6792, "run": true, "regions": "uwu", "extra_field": "ok" },
                { "name": "echo-2", "port": 6793, "run": true, "regions": "uwu" }
            ]
        });
        std::fs::write(dir.join("servers.json"), serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let st1 = RawStatus {
            name: "echo-1".into(),
            state: RawState::InSession,
            since: now - 120,
            updated: now - 2,
            port: 6792,
            matches: 5,
            runtime: "6.9.0".into(),
            public_ip: "203.0.113.1".into(),
            ..Default::default()
        };
        let st2 = RawStatus {
            name: "echo-2".into(),
            state: RawState::Registered,
            since: now - 300,
            updated: now - 3,
            port: 6793,
            matches: 2,
            runtime: "6.9.0".into(),
            public_ip: "203.0.113.1".into(),
            ..Default::default()
        };
        std::fs::write(
            dir.join("servers/echo-1/status.json"),
            serde_json::to_string_pretty(&st1).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("servers/echo-2/status.json"),
            serde_json::to_string_pretty(&st2).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn reads_states_and_queues_shutdown_preserving_unknown_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let now = 1_700_000_000;
        setup_fake_host(tmp.path(), now);

        let snap = read_snapshot(tmp.path(), now);
        assert!(snap.supervisor_running);
        assert_eq!(snap.state, HostState::InMatch);
        assert_eq!(snap.total_servers, 2);
        assert_eq!(snap.in_match_servers, 1);
        assert_eq!(snap.ready_servers, 1);
        assert_eq!(snap.total_matches, 7);

        // Queue shutdown all -> run becomes false, unknown JSON fields preserved.
        let affected = queue_shutdown_all(tmp.path()).unwrap();
        assert_eq!(affected, vec!["echo-1", "echo-2"]);

        let raw: Value = serde_json::from_str(
            &std::fs::read_to_string(tmp.path().join("servers.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["custom_keep_me"], 42);
        assert_eq!(raw["servers"][0]["extra_field"], "ok");
        assert_eq!(raw["servers"][0]["run"], false);
        assert_eq!(raw["servers"][1]["run"], false);

        // Now echo-1 (in_session + run=false) should appear as Draining, and host as Draining!
        let snap2 = read_snapshot(tmp.path(), now);
        assert_eq!(snap2.servers[0].state, EffectiveState::Draining);
        assert_eq!(snap2.servers[1].state, EffectiveState::Stopping);
        assert_eq!(snap2.state, HostState::Draining);
        assert_eq!(snap2.draining_servers, 1);
    }

    #[test]
    fn shutdown_now_writes_control_files() {
        let tmp = tempfile::tempdir().unwrap();
        let now = 1_700_000_000;
        setup_fake_host(tmp.path(), now);

        let affected = shutdown_now_all(tmp.path()).unwrap();
        assert_eq!(affected, vec!["echo-1", "echo-2"]);

        for name in ["echo-1", "echo-2"] {
            let ctrl = std::fs::read_to_string(tmp.path().join("servers").join(name).join("control")).unwrap();
            assert_eq!(ctrl.trim(), "stop-now");
        }
    }

    #[test]
    fn echo_rs_snapshot_and_controls_work() {
        let tmp = tempfile::tempdir().unwrap();
        let now = 1_700_000_000;
        std::fs::write(tmp.path().join("alive"), now.to_string()).unwrap();

        let cfg = json!({
            "server_count": 3,
            "udp_port": 6792,
            "frame_hz": 180,
            "region": "us-central",
            "guilds": "111,222",
            "cheat_checks": "enforce",
            "want_running": true
        });
        std::fs::write(
            tmp.path().join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();

        let sup = json!({
            "state": "running",
            "since": now - 600,
            "updated": now - 2,
            "pid": 4242,
            "version": "v0.14.2",
            "restarts": 1,
            "last_error": ""
        });
        std::fs::write(
            tmp.path().join("supervisor-status.json"),
            serde_json::to_string_pretty(&sup).unwrap(),
        )
        .unwrap();

        let live = json!({
            "updated": now - 1,
            "servers": [
                {
                    "instance": 0,
                    "port": 6792,
                    "session": {
                        "mode": "echo_arena",
                        "map": "mpl_arena_a",
                        "lobby": "abc-123",
                        "players": [{"name": "Alice"}, {"name": "Bob"}]
                    }
                },
                { "instance": 1, "port": 6793, "session": null },
                { "instance": 2, "port": 6794, "session": null }
            ]
        });
        std::fs::write(
            tmp.path().join("server-status.json"),
            serde_json::to_string_pretty(&live).unwrap(),
        )
        .unwrap();

        let snap = read_snapshot(tmp.path(), now);
        assert_eq!(snap.backend, "echo_rs");
        assert!(snap.data_dir_found);
        assert!(snap.supervisor_running);
        assert_eq!(snap.state, HostState::InMatch);
        assert_eq!(snap.total_servers, 3);
        assert_eq!(snap.active_servers, 3);
        assert_eq!(snap.in_match_servers, 1);
        assert_eq!(snap.ready_servers, 2);
        assert_eq!(snap.servers[0].name, "echo-rs-1");
        assert_eq!(snap.servers[0].port, 6792);
        assert_eq!(snap.servers[0].runtime, "Echo-RS v0.14.2 (180 Hz)");
        assert!(snap.servers[0].session.contains("echo_arena"));
        assert!(snap.servers[0].session.contains("2p"));

        // Queue shutdown -> want_running becomes false, other fields preserved, drain sent.
        let names = queue_shutdown_all(tmp.path()).unwrap();
        assert_eq!(names, vec!["echo-rs-1", "echo-rs-2", "echo-rs-3"]);
        let saved_cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(tmp.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(saved_cfg["want_running"], false);
        assert_eq!(saved_cfg["frame_hz"], 180);
        assert_eq!(saved_cfg["cheat_checks"], "enforce");
        let ctrl = std::fs::read_to_string(tmp.path().join("control")).unwrap();
        assert!(ctrl.contains(r#"{"cmd":"drain"}"#), "{ctrl}");

        // Snapshot now reflects Draining on match 0 and Stopping on idle instances.
        let snap2 = read_snapshot(tmp.path(), now);
        assert_eq!(snap2.servers[0].state, EffectiveState::Draining);
        assert_eq!(snap2.servers[1].state, EffectiveState::Stopping);
        assert_eq!(snap2.state, HostState::Draining);
        assert_eq!(snap2.draining_servers, 1);

        // Shutdown now appends stop.
        shutdown_now_all(tmp.path()).unwrap();
        let ctrl2 = std::fs::read_to_string(tmp.path().join("control")).unwrap();
        assert!(ctrl2.contains(r#"{"cmd":"stop"}"#), "{ctrl2}");
    }
}
