//! Home Assistant launcher plugin (Schema 2 WebAssembly component).
//!
//! Connects to the local `echovr-ha-bridge` companion daemon (default `http://127.0.0.1:24780`)
//! to display live Echo VR Server Host instance statuses, control server lifecycle
//! (Start All, Queue Shutdown When Empty, Shutdown All Now, and per-instance controls),
//! and configure Home Assistant MQTT Auto-Discovery entirely inside the launcher UI.
//!
//! When the companion bridge is not running or not installed yet, the page prompts the
//! user to download it from GitHub Releases and retries automatically.

use echovr_plugin::*;

const DEFAULT_BRIDGE_URL: &str = "http://127.0.0.1:24780";
const BRIDGE_DOWNLOAD_URL: &str = "https://github.com/berggggg/echovr-home-assistant/releases/latest";
const TIMER_POLL: u32 = 1;
const POLL_CONNECTED_MS: u32 = 3000;
const POLL_DISCONNECTED_MS: u32 = 5000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReqKind {
    Config,
    Action,
}

#[derive(Default)]
struct PluginState {
    /// Latest `GET /api/status` JSON payload from the bridge.
    status: Value,
    bridge_online: bool,
    connect_error: String,
    action_error: String,
    /// Ticket of the in-flight status poll (if any).
    poll_ticket: Option<u32>,
    /// Ticket of an in-flight config save or control action.
    action_ticket: Option<(u32, ReqKind)>,
    /// Whether we've synced plugin settings to the bridge at least once this session.
    synced_once: bool,
    /// Whether the page is currently visible to the player.
    visible: bool,
    /// Pending confirmation target for single-server stop-now (if any).
    pending_stop_server: Option<String>,
}

static STATE: State<PluginState> = State::new();

struct HomeAssistantPlugin;

impl Plugin for HomeAssistantPlugin {
    fn init(_info: &Value) -> Result<(), String> {
        STATE.with(|s| {
            s.visible = true;
            poll_status(s);
        });
        host::set_timer(TIMER_POLL, POLL_CONNECTED_MS, true);
        Ok(())
    }

    fn render(ui: &mut Ui) {
        STATE.with(|s| render_page(ui, s));
    }

    fn on_event(e: Event) {
        STATE.with(|s| handle_event(s, e));
        host::invalidate();
    }

    fn on_timer(id: u32) {
        if id == TIMER_POLL {
            STATE.with(|s| {
                if s.visible && s.poll_ticket.is_none() {
                    poll_status(s);
                }
            });
            host::invalidate();
        }
    }
}

export_plugin!(HomeAssistantPlugin);

fn bridge_base_url() -> String {
    let raw = setting("bridge_url");
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        DEFAULT_BRIDGE_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

fn bool_setting(key: &str, default: bool) -> bool {
    let v = setting(key);
    let t = v.trim().to_ascii_lowercase();
    if t.is_empty() {
        default
    } else {
        matches!(t.as_str(), "true" | "1" | "yes" | "on")
    }
}

fn u64_setting(key: &str, default: u64) -> u64 {
    setting(key).trim().parse::<u64>().unwrap_or(default)
}

fn poll_status(s: &mut PluginState) {
    if s.poll_ticket.is_some() {
        return;
    }
    let url = format!("{}/api/status", bridge_base_url());
    match get(&url) {
        Ok(ticket) => s.poll_ticket = Some(ticket),
        Err(e) => {
            s.bridge_online = false;
            s.connect_error = e;
        }
    }
}

fn push_settings_to_bridge(s: &mut PluginState) {
    let port = u64_setting("mqtt_port", 1883).clamp(1, 65535);
    let poll_s = u64_setting("poll_interval_s", 3).clamp(1, 60);
    let body = json!({
        "mqtt_enabled": bool_setting("mqtt_enabled", true),
        "mqtt_host": setting("mqtt_host").trim(),
        "mqtt_port": port,
        "mqtt_username": setting("mqtt_username").trim(),
        "mqtt_password": setting("mqtt_password"),
        "mqtt_tls": bool_setting("mqtt_tls", false),
        "discovery_prefix": setting("discovery_prefix").trim(),
        "base_topic": setting("base_topic").trim(),
        "device_name": setting("device_name").trim(),
        "device_id": setting("device_id").trim(),
        "autostart": bool_setting("autostart", true),
        "launcher_exe": setting("launcher_exe").trim(),
        "poll_interval_s": poll_s,
    });
    let url = format!("{}/api/config", bridge_base_url());
    match post(&url, &body, false) {
        Ok(ticket) => {
            s.action_error.clear();
            s.action_ticket = Some((ticket, ReqKind::Config));
        }
        Err(e) => s.action_error = e,
    }
}

fn send_action(s: &mut PluginState, path: &str, body: Value) {
    let url = format!("{}{}", bridge_base_url(), path);
    match post(&url, &body, false) {
        Ok(ticket) => {
            s.action_error.clear();
            s.action_ticket = Some((ticket, ReqKind::Action));
        }
        Err(e) => s.action_error = e,
    }
}

fn handle_event(s: &mut PluginState, e: Event) {
    match e {
        Event::Shown => {
            s.visible = true;
            poll_status(s);
        }
        Event::Hidden => {
            s.visible = false;
        }
        Event::SettingsChanged => {
            if s.bridge_online {
                push_settings_to_bridge(s);
            } else {
                poll_status(s);
            }
        }
        Event::Clicked(id) => handle_click(s, &id),
        Event::Dialog((id, btn)) => handle_dialog(s, &id, btn),
        Event::NetDone((ticket, result)) => handle_net_done(s, ticket, result),
        _ => {}
    }
}

fn handle_click(s: &mut PluginState, id: &str) {
    s.action_error.clear();
    match id {
        "download-bridge" => {
            if let Err(e) = net::open_url(BRIDGE_DOWNLOAD_URL) {
                s.action_error = format!("Could not open download page: {e}");
            }
        }
        "retry" | "refresh" => {
            s.poll_ticket = None;
            poll_status(s);
        }
        "apply-settings" => {
            push_settings_to_bridge(s);
        }
        "republish-mqtt" => {
            send_action(s, "/api/mqtt/republish", json!({}));
        }
        "start-all" => {
            send_action(s, "/api/actions/start-all", json!({}));
        }
        "queue-shutdown-all" => {
            send_action(s, "/api/actions/queue-shutdown", json!({}));
        }
        "shutdown-now-all" => {
            let in_match = at(&s.status, "host.in_match_servers")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let draining = at(&s.status, "host.draining_servers")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let matches_now = in_match + draining;
            if matches_now > 0 {
                host::ask(
                    "confirm-shutdown-now-all",
                    "Shut down all servers now?",
                    &format!(
                        "{matches_now} server(s) are currently in a match. Shutting down now will disconnect active players. Use 'Queue Shutdown' to wait until matches finish."
                    ),
                    &["Shut down now".into(), "Cancel".into()],
                    true,
                );
            } else {
                send_action(s, "/api/actions/shutdown-now", json!({}));
            }
        }
        "stop-bridge" => {
            host::ask(
                "confirm-stop-bridge",
                "Stop Home Assistant Bridge?",
                "This stops the local companion bridge. Home Assistant sensors will go offline until you start echovr-ha-bridge again. Running game servers will NOT be affected.",
                &["Stop bridge".into(), "Cancel".into()],
                true,
            );
        }
        _ => {
            // Table row buttons arrive as `servers/<name>/<btn>`.
            if let Some(rest) = id.strip_prefix("servers/") {
                if let Some((server_name, btn)) = rest.rsplit_once('/') {
                    match btn {
                        "start" => send_action(
                            s,
                            "/api/actions/server",
                            json!({ "name": server_name, "action": "start" }),
                        ),
                        "drain" => send_action(
                            s,
                            "/api/actions/server",
                            json!({ "name": server_name, "action": "queue_shutdown" }),
                        ),
                        "stop-now" => {
                            let is_in_match = server_in_match(&s.status, server_name);
                            if is_in_match {
                                s.pending_stop_server = Some(server_name.to_string());
                                host::ask(
                                    "confirm-stop-server",
                                    &format!("Stop {server_name} now?"),
                                    "This server is currently in a match. Stopping it now will disconnect active players.",
                                    &["Stop now".into(), "Cancel".into()],
                                    true,
                                );
                            } else {
                                send_action(
                                    s,
                                    "/api/actions/server",
                                    json!({ "name": server_name, "action": "stop_now" }),
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

fn handle_dialog(s: &mut PluginState, id: &str, btn: u32) {
    if btn != 0 {
        s.pending_stop_server = None;
        return;
    }
    match id {
        "confirm-shutdown-now-all" => {
            send_action(s, "/api/actions/shutdown-now", json!({}));
        }
        "confirm-stop-bridge" => {
            send_action(s, "/api/bridge/stop", json!({}));
        }
        "confirm-stop-server" => {
            if let Some(name) = s.pending_stop_server.take() {
                send_action(
                    s,
                    "/api/actions/server",
                    json!({ "name": name, "action": "stop_now" }),
                );
            }
        }
        _ => {}
    }
}

fn handle_net_done(s: &mut PluginState, ticket: u32, result: Result<Response, String>) {
    if s.poll_ticket == Some(ticket) {
        s.poll_ticket = None;
        match result {
            Ok(resp) if (200..300).contains(&resp.status) => {
                let parsed = parse(&resp.body);
                if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
                    let was_offline = !s.bridge_online;
                    s.bridge_online = true;
                    s.connect_error.clear();
                    s.status = parsed;
                    if was_offline {
                        host::set_timer(TIMER_POLL, POLL_CONNECTED_MS, true);
                    }
                    // On first connect, if the bridge has no MQTT host configured yet but the
                    // launcher plugin settings do, automatically sync them once.
                    if !s.synced_once {
                        s.synced_once = true;
                        let bridge_host = text_at(&s.status, "config.mqtt_host");
                        let plugin_host = setting("mqtt_host");
                        if bridge_host.trim().is_empty() && !plugin_host.trim().is_empty() {
                            push_settings_to_bridge(s);
                        }
                    }
                } else {
                    s.bridge_online = false;
                    s.connect_error = text_at(&parsed, "error");
                    if s.connect_error.is_empty() {
                        s.connect_error = format!("Unexpected response from bridge ({})", resp.status);
                    }
                }
            }
            Ok(resp) => {
                s.bridge_online = false;
                s.connect_error = format!("Bridge returned HTTP {}", resp.status);
                host::set_timer(TIMER_POLL, POLL_DISCONNECTED_MS, true);
            }
            Err(e) => {
                s.bridge_online = false;
                s.connect_error = e;
                host::set_timer(TIMER_POLL, POLL_DISCONNECTED_MS, true);
            }
        }
        return;
    }

    if let Some((t, kind)) = s.action_ticket {
        if t == ticket {
            s.action_ticket = None;
            match result {
                Ok(resp) => {
                    let parsed = parse(&resp.body);
                    if (200..300).contains(&resp.status)
                        && parsed.get("ok").and_then(Value::as_bool) != Some(false)
                    {
                        let msg = text_at(&parsed, "message");
                        if !msg.is_empty() {
                            notify(&msg);
                        } else if kind == ReqKind::Config {
                            notify("Home Assistant bridge settings saved.");
                        }
                        s.action_error.clear();
                        poll_status(s);
                    } else {
                        let err = text_at(&parsed, "error");
                        s.action_error = if err.is_empty() {
                            format!("Bridge error (HTTP {})", resp.status)
                        } else {
                            err
                        };
                    }
                }
                Err(e) => {
                    s.action_error = e;
                    poll_status(s);
                }
            }
        }
    }
}

fn server_in_match(status: &Value, name: &str) -> bool {
    at(status, "host.servers")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|item| {
                text_at(item, "name") == name
                    && item.get("in_match").and_then(Value::as_bool).unwrap_or(false)
            })
        })
}

fn state_tone(state: &str) -> Tone {
    match state {
        "ready" => Tone::Good,
        "in_match" => Tone::Normal,
        "draining" | "starting" | "stopping" | "awaiting_approval" | "backoff" => Tone::Warn,
        "failed" | "error" => Tone::Bad,
        _ => Tone::Muted,
    }
}

fn format_uptime(secs: u64) -> String {
    let mins = secs / 60;
    if mins < 1 {
        format!("{secs} s")
    } else if mins < 60 {
        format!("{mins} min")
    } else {
        format!("{} h {} min", mins / 60, mins % 60)
    }
}

fn render_page(ui: &mut Ui, s: &PluginState) {
    let busy = s.action_ticket.is_some();

    if !s.bridge_online {
        render_bridge_setup(ui, s);
    } else {
        render_server_controls(ui, s, busy);
        render_server_table(ui, s, busy);
    }

    render_right_panel(ui, s, busy);
}

fn render_bridge_setup(ui: &mut Ui, s: &PluginState) {
    ui.card(
        0,
        "Home Assistant Bridge Required",
        "Install and run the lightweight local companion bridge so the launcher can publish server host status to Home Assistant via MQTT Auto-Discovery.",
        |c| {
            c.chip("Bridge not detected", Tone::Warn);
            c.muted(
                "Launcher plugins run in a sandbox without direct access to local server processes or MQTT sockets. The companion bridge (echovr-ha-bridge) runs silently in the background on this PC and is configured right here.",
            );
            c.value("Expected bridge URL", bridge_base_url(), true);
            c.buttons(vec![
                button("download-bridge", "Download Bridge (GitHub)").primary(),
                button("retry", "Retry Connection").enabled(s.poll_ticket.is_none()),
            ]);
            c.muted(
                "1. Download echovr-ha-bridge.exe from the latest GitHub release and run it once.\n2. Come back here — this page connects automatically.\n3. Enter your MQTT broker details on the right and press Apply & Reconnect.",
            );
            if !s.connect_error.is_empty() {
                c.muted(format!("Last check: {}", s.connect_error));
            }
            if !s.action_error.is_empty() {
                c.warn(s.action_error.clone());
            }
        },
    );
}

fn render_server_controls(ui: &mut Ui, s: &PluginState, busy: bool) {
    let host_state = text_at(&s.status, "host.state");
    let host_label = text_at(&s.status, "host.state_label");
    let backend = text_at(&s.status, "host.backend");
    let backend_label = match backend.as_str() {
        "echo_rs" => "Echo-RS (Rust Server Host)",
        "nevr" => "nEVR (Legacy Server Host)",
        _ => "Not detected",
    };
    let sup_running = at(&s.status, "host.supervisor_running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let data_found = at(&s.status, "host.data_dir_found")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let total = at(&s.status, "host.total_servers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let active = at(&s.status, "host.active_servers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let ready = at(&s.status, "host.ready_servers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let in_match = at(&s.status, "host.in_match_servers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let draining = at(&s.status, "host.draining_servers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let matches = at(&s.status, "host.total_matches")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    ui.card(
        0,
        "Server Host Status & Controls",
        "Live state of your Echo VR Server Host instances (mirrored to Home Assistant via MQTT).",
        |c| {
            c.chip(
                if host_label.is_empty() {
                    "Unknown".to_string()
                } else {
                    host_label
                },
                state_tone(&host_state),
            );
            c.value("Backend", backend_label, false);
            c.value(
                "Supervisor",
                if sup_running { "Running" } else { "Stopped" },
                false,
            );
            c.value(
                "Instances",
                format!(
                    "{active} / {total} active  ·  {ready} ready  ·  {in_match} in match  ·  {draining} queued to stop"
                ),
                false,
            );
            if backend != "echo_rs" {
                c.value("Matches hosted", matches.to_string(), false);
            }

            if !data_found {
                c.warn("Server Host data folder (config.json or servers.json) not found yet. Set up Rust Server Host or Server Host in the launcher first.");
            }
            if !s.action_error.is_empty() {
                c.warn(s.action_error.clone());
            }

            c.buttons(vec![
                button("start-all", "Start All")
                    .primary()
                    .enabled(total > 0 && !busy)
                    .hint("Start all configured server instances"),
                button("queue-shutdown-all", "Queue Shutdown (When Empty)")
                    .enabled(active > 0 && !busy)
                    .hint("Stop idle servers now and let active matches finish before shutting down"),
                button("shutdown-now-all", "Shutdown All Now")
                    .danger()
                    .enabled(active > 0 && !busy)
                    .hint("Immediately stop all server instances"),
                button("refresh", "Refresh")
                    .icon("refresh")
                    .enabled(s.poll_ticket.is_none()),
            ]);
        },
    );
}

fn render_server_table(ui: &mut Ui, s: &PluginState, busy: bool) {
    let backend = text_at(&s.status, "host.backend");
    let is_echo_rs = backend == "echo_rs";
    let servers = at(&s.status, "host.servers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let rows: Vec<Row> = servers
        .iter()
        .map(|sv| {
            let name = text_at(sv, "name");
            let state = text_at(sv, "state");
            let label = text_at(sv, "state_label");
            let port = sv.get("port").and_then(Value::as_u64).unwrap_or(0);
            let run = sv.get("run").and_then(Value::as_bool).unwrap_or(false);
            let alive = sv.get("alive").and_then(Value::as_bool).unwrap_or(false);
            let runtime = text_at(sv, "runtime");
            let session = text_at(sv, "session");
            let public_ip = text_at(sv, "public_ip");
            let matches = sv.get("matches").and_then(Value::as_u64).unwrap_or(0);
            let restarts = sv.get("restarts").and_then(Value::as_u64).unwrap_or(0);
            let uptime_s = sv.get("uptime_s").and_then(Value::as_u64).unwrap_or(0);
            let last_error = text_at(sv, "last_error");

            let mut info_parts = vec![format!("UDP {port}")];
            if !runtime.is_empty() {
                if runtime.starts_with("Echo-RS") {
                    info_parts.push(runtime);
                } else {
                    info_parts.push(format!("nEVR {runtime}"));
                }
            }

            let mut detail_parts = Vec::new();
            if alive && !session.is_empty() {
                detail_parts.push(session);
            }
            if alive && !public_ip.is_empty() {
                detail_parts.push(format!("Registered at {public_ip}:{port}"));
            }
            if alive {
                if is_echo_rs {
                    detail_parts.push(format!(
                        "{restarts} restarts · up {}",
                        format_uptime(uptime_s)
                    ));
                } else {
                    detail_parts.push(format!(
                        "{matches} matches · {restarts} restarts · up {}",
                        format_uptime(uptime_s)
                    ));
                }
            }
            if !last_error.is_empty() && matches!(state.as_str(), "failed" | "backoff") {
                detail_parts.push(last_error);
            }

            let mut btns = Vec::new();
            if !is_echo_rs {
                if !alive || !run {
                    btns.push(
                        button("start", "Start")
                            .primary()
                            .enabled(!busy)
                            .hint("Start this server instance"),
                    );
                }
                if alive && run {
                    btns.push(
                        button("drain", "Queue Stop")
                            .enabled(!busy)
                            .hint("Stop when empty / after match"),
                    );
                }
                if alive {
                    btns.push(
                        button("stop-now", "Stop Now")
                            .danger()
                            .enabled(!busy)
                            .hint("Stop this server immediately"),
                    );
                }
            }

            Row {
                key: name.clone(),
                cells: vec![
                    cell(name),
                    chip_cell(label, state_tone(&state)),
                    cell(info_parts.join(" · ")),
                ],
                detail: detail_parts.join(" · "),
                buttons: btns,
            }
        })
        .collect();

    let table_help = if is_echo_rs {
        "Each Echo-RS instance is automatically published as a sensor in Home Assistant. Use the host controls above to start, drain, or stop the Echo-RS pool."
    } else {
        "Each instance is automatically published as a sensor in Home Assistant."
    };

    ui.card(0, "Server Instances", table_help, |c| {
        c.table(
            "servers",
            rows,
            "No server instances configured yet. Configure Rust Server Host or Server Host in the launcher.",
        );
    });
}

fn render_right_panel(ui: &mut Ui, s: &PluginState, busy: bool) {
    ui.card(
        1,
        "Home Assistant (MQTT)",
        "Uses MQTT Auto-Discovery so sensors and control buttons appear automatically in Home Assistant with zero YAML.",
        |c| {
            if !s.bridge_online {
                c.chip("Bridge offline", Tone::Muted);
            } else {
                let enabled = at(&s.status, "mqtt.enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let configured = at(&s.status, "mqtt.configured")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let connected = at(&s.status, "mqtt.connected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let broker = text_at(&s.status, "mqtt.broker");
                let entities = at(&s.status, "mqtt.entities_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let last_error = text_at(&s.status, "mqtt.last_error");

                if !enabled {
                    c.chip("MQTT disabled", Tone::Muted);
                } else if !configured {
                    c.chip("Not configured", Tone::Warn);
                } else if connected {
                    c.chip("Connected to MQTT", Tone::Good);
                } else {
                    c.chip("Disconnected", Tone::Bad);
                }

                if !broker.is_empty() {
                    c.value("Broker", broker, false);
                }
                if connected {
                    c.value("HA Entities", format!("{entities} discovered"), false);
                }
                if !last_error.is_empty() && !connected {
                    c.warn(last_error);
                }

                let bridge_ver = text_at(&s.status, "bridge.version");
                if !bridge_ver.is_empty() {
                    c.value("Bridge version", format!("v{bridge_ver}"), false);
                }

                c.buttons(vec![
                    button("apply-settings", "Apply & Reconnect")
                        .primary()
                        .enabled(!busy),
                    button("republish-mqtt", "Republish Discovery")
                        .enabled(connected && !busy),
                ]);
            }
        },
    );

    ui.card(
        1,
        "MQTT Broker Settings",
        "Point this at your Home Assistant MQTT broker (for example, the Mosquitto add-on).",
        |c| {
            c.form("MQTT Broker");
        },
    );

    ui.card(
        1,
        "Discovery & Bridge Settings",
        "Device naming in Home Assistant and local companion bridge options.",
        |c| {
            c.form("Home Assistant");
            c.form("Bridge");
            if s.bridge_online {
                c.buttons(vec![
                    button("apply-settings", "Apply Settings")
                        .primary()
                        .enabled(!busy),
                    button("stop-bridge", "Stop Bridge")
                        .danger()
                        .enabled(!busy),
                ]);
            } else {
                c.button(button("download-bridge", "Download Bridge (GitHub)"));
            }
        },
    );
}
