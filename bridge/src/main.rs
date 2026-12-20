//! `echovr-ha-bridge`: Local companion daemon connecting the official Echo VR Launcher's
//! Server Host to Home Assistant via MQTT Auto-Discovery, controlled from the Home Assistant
//! launcher plugin UI.

#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod api;
mod autostart;
mod config;
mod mqtt;
mod server_host;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use config::Config;
use mqtt::{MqttCmd, MqttStatus};
use server_host::HostSnapshot;

pub struct AppState {
    pub config: Mutex<Config>,
    pub snapshot: Mutex<HostSnapshot>,
    pub mqtt_status: Mutex<MqttStatus>,
    pub mqtt_tx: Sender<MqttCmd>,
    pub shutting_down: AtomicBool,
}

impl AppState {
    fn server_host_dir(&self) -> PathBuf {
        let cfg = self.config.lock().unwrap();
        server_host::resolve_server_host_dir(&cfg.server_host_dir)
    }

    fn effective_launcher_exe(&self) -> Option<PathBuf> {
        let cfg = self.config.lock().unwrap();
        if !cfg.launcher_exe.trim().is_empty() {
            let p = PathBuf::from(cfg.launcher_exe.trim());
            if p.is_file() {
                return Some(p);
            }
        }
        if !cfg.detected_launcher_exe.trim().is_empty() {
            let p = PathBuf::from(cfg.detected_launcher_exe.trim());
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    /// Reads fresh server-host status without publishing to MQTT.
    pub fn refresh_snapshot_only(&self) -> HostSnapshot {
        let dir = self.server_host_dir();
        let snap = server_host::read_snapshot(&dir, server_host::now_unix());
        *self.snapshot.lock().unwrap() = snap.clone();
        snap
    }

    /// Reads fresh server-host status and publishes to MQTT.
    pub fn refresh_and_publish(&self) {
        let snap = self.refresh_snapshot_only();
        let _ = self.mqtt_tx.send(MqttCmd::Publish(snap));
    }

    /// Checks whether the EchoVR_Launcher executable is running and caches its path so
    /// "Start All" works even when the launcher GUI is closed.
    pub fn cache_launcher_exe_if_detected(&self) {
        if let Some(found) = server_host::detect_launcher_exe() {
            let found_str = found.display().to_string();
            let mut cfg = self.config.lock().unwrap();
            if cfg.detected_launcher_exe != found_str {
                cfg.detected_launcher_exe = found_str;
                let _ = cfg.save();
            }
        }
    }

    pub fn action_start_all(&self) -> Result<Vec<String>> {
        self.cache_launcher_exe_if_detected();
        let dir = self.server_host_dir();
        let exe = self.effective_launcher_exe();
        server_host::start_all(&dir, exe.as_deref())
    }

    pub fn action_queue_shutdown_all(&self) -> Result<Vec<String>> {
        let dir = self.server_host_dir();
        server_host::queue_shutdown_all(&dir)
    }

    pub fn action_shutdown_now_all(&self) -> Result<Vec<String>> {
        let dir = self.server_host_dir();
        server_host::shutdown_now_all(&dir)
    }

    pub fn action_server(&self, name: &str, action: &str) -> Result<()> {
        if action == "start" {
            self.cache_launcher_exe_if_detected();
        }
        let dir = self.server_host_dir();
        let exe = self.effective_launcher_exe();
        server_host::server_action(&dir, name, action, exe.as_deref())
    }
}

fn init_logging() {
    let log_file = config::log_path();
    if let Some(dir) = log_file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    // Rotate log if over 4 MB.
    if std::fs::metadata(&log_file).is_ok_and(|m| m.len() > 4 * 1024 * 1024) {
        let _ = std::fs::rename(&log_file, log_file.with_extension("log.1"));
    }

    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
    {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_ansi(false)
            .with_writer(Mutex::new(file))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .try_init();
    }
}

/// Ensures only one bridge instance runs per user on Windows.
#[cfg(windows)]
fn acquire_single_instance() -> Option<windows_sys::Win32::Foundation::HANDLE> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "Local\\EchoVRHomeAssistantBridgeMutex\0"
        .encode_utf16()
        .collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if h.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            windows_sys::Win32::Foundation::CloseHandle(h);
            return None;
        }
        Some(h)
    }
}

fn main() {
    init_logging();

    #[cfg(windows)]
    let _single_instance = match acquire_single_instance() {
        Some(h) => h,
        None => {
            tracing::info!("echovr-ha-bridge is already running; exiting");
            return;
        }
    };

    let mut cfg = Config::load();
    cfg.autostart = autostart::is_enabled();

    // Allow optional `--port <N>` CLI override.
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--port") {
        if let Some(p) = args.get(pos + 1).and_then(|s| s.parse::<u16>().ok()) {
            cfg.http_port = p;
        }
    }

    let http_port = cfg.http_port;
    let http_server = match api::bind(http_port) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("failed to bind local HTTP API on port {http_port}: {e:#}");
            return;
        }
    };

    let initial_dir = server_host::resolve_server_host_dir(&cfg.server_host_dir);
    let initial_snap = server_host::read_snapshot(&initial_dir, server_host::now_unix());

    let (mqtt_tx, mqtt_rx) = std::sync::mpsc::channel();
    let app = Arc::new(AppState {
        config: Mutex::new(cfg),
        snapshot: Mutex::new(initial_snap),
        mqtt_status: Mutex::new(MqttStatus::default()),
        mqtt_tx,
        shutting_down: AtomicBool::new(false),
    });

    app.cache_launcher_exe_if_detected();

    let mqtt_handle = mqtt::spawn_manager(app.clone(), mqtt_rx);

    // Background poller: watches server-host status files and publishes state changes to MQTT.
    let poll_app = app.clone();
    std::thread::Builder::new()
        .name("server-host-poller".into())
        .spawn(move || {
            let mut last_published: Option<HostSnapshot> = None;
            let mut ticks_since_detect: u32 = 0;
            let mut ticks_since_force_pub: u32 = 0;

            while !poll_app.shutting_down.load(Ordering::Relaxed) {
                let interval = poll_app.config.lock().unwrap().poll_interval_s.clamp(1, 60);
                let snap = poll_app.refresh_snapshot_only();

                // Publish immediately if anything meaningful changed, or every ~30 s as heartbeat.
                let changed = match &last_published {
                    None => true,
                    Some(prev) => {
                        prev.state != snap.state
                            || prev.supervisor_running != snap.supervisor_running
                            || prev.total_servers != snap.total_servers
                            || prev.active_servers != snap.active_servers
                            || prev.ready_servers != snap.ready_servers
                            || prev.in_match_servers != snap.in_match_servers
                            || prev.draining_servers != snap.draining_servers
                            || prev.total_matches != snap.total_matches
                            || prev.servers.len() != snap.servers.len()
                            || prev
                                .servers
                                .iter()
                                .zip(snap.servers.iter())
                                .any(|(a, b)| {
                                    a.name != b.name
                                        || a.state != b.state
                                        || a.run != b.run
                                        || a.matches != b.matches
                                        || a.restarts != b.restarts
                                        || a.session != b.session
                                        || a.last_error != b.last_error
                                })
                    }
                };

                ticks_since_force_pub += 1;
                if changed || ticks_since_force_pub >= (30 / interval.max(1)) as u32 {
                    ticks_since_force_pub = 0;
                    last_published = Some(snap.clone());
                    let _ = poll_app.mqtt_tx.send(MqttCmd::Publish(snap));
                }

                ticks_since_detect += 1;
                if ticks_since_detect >= 10 {
                    ticks_since_detect = 0;
                    poll_app.cache_launcher_exe_if_detected();
                }

                std::thread::sleep(Duration::from_secs(interval));
            }
        })
        .expect("spawn server-host-poller");

    tracing::info!(
        "echovr-ha-bridge v{} started (http://127.0.0.1:{})",
        mqtt::BRIDGE_VERSION,
        http_port
    );

    // Run local HTTP server on main thread until `/api/bridge/stop` is called.
    api::serve(http_server, app.clone());

    let _ = app.mqtt_tx.send(MqttCmd::Shutdown);
    let _ = mqtt_handle.join();
    tracing::info!("echovr-ha-bridge stopped cleanly");
}
