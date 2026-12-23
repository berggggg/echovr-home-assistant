//! Home Assistant MQTT Auto-Discovery client for `echovr-ha-bridge`.
//!
//! Manages a persistent MQTT session with Last Will & Testament (`offline`),
//! publishes Home Assistant MQTT Discovery configs for the host device and each
//! configured Echo VR server instance, listens for Home Assistant button commands
//! (`start_all`, `queue_shutdown_all`, `shutdown_now_all`) and HA birth messages
//! (`homeassistant/status` -> `online`), and hot-reloads whenever the user updates
//! MQTT settings in the Echo VR Launcher UI.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rumqttc::{Client, Event, Incoming, LastWill, MqttOptions, QoS, Transport};
use serde::Serialize;
use serde_json::json;

use crate::config::{sanitize_id, Config};
use crate::server_host::HostSnapshot;
use crate::AppState;

pub const BRIDGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Live status of the MQTT connection, returned to the launcher plugin UI.
#[derive(Debug, Clone, Serialize, Default)]
pub struct MqttStatus {
    pub enabled: bool,
    pub configured: bool,
    pub connected: bool,
    pub broker: String,
    pub last_error: String,
    pub discovery_published: bool,
    pub entities_count: usize,
    pub last_publish_unix: i64,
}

/// Commands sent from the main/API threads into the MQTT manager thread.
#[derive(Debug, Clone)]
pub enum MqttCmd {
    /// Snapshot changed or periodic refresh — publish updated states (and any new server sensors).
    Publish(HostSnapshot),
    /// Config changed — tear down current connection and reconnect with new settings.
    Reload,
    /// Force re-publishing all HA discovery payloads + current state.
    Republish,
    /// Graceful shutdown (publish `offline` availability and disconnect).
    Shutdown,
}

/// Starts the background MQTT manager thread.
pub fn spawn_manager(
    app: Arc<AppState>,
    rx: std::sync::mpsc::Receiver<MqttCmd>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("mqtt-manager".into())
        .spawn(move || run_manager(app, rx))
        .expect("spawn mqtt-manager")
}

struct ActiveSession {
    cfg: Config,
    client: Client,
    stop: Arc<AtomicBool>,
    discovered_servers: BTreeSet<String>,
    discovery_sent: bool,
}

impl ActiveSession {
    fn base(&self) -> String {
        format!(
            "{}/{}",
            self.cfg.effective_base_topic(),
            self.cfg.effective_device_id()
        )
    }

    fn availability_topic(&self) -> String {
        format!("{}/availability", self.base())
    }

    fn device_json(&self) -> serde_json::Value {
        json!({
            "identifiers": [self.cfg.effective_device_id()],
            "name": self.cfg.effective_device_name(),
            "manufacturer": "berg_",
            "model": "Echo VR Server Host",
            "sw_version": BRIDGE_VERSION,
        })
    }

    fn publish_json(&self, topic: &str, payload: &serde_json::Value, retain: bool) {
        let bytes = payload.to_string().into_bytes();
        if let Err(e) = self.client.publish(topic, QoS::AtLeastOnce, retain, bytes) {
            tracing::warn!("mqtt publish {topic}: {e}");
        }
    }

    fn publish_text(&self, topic: &str, payload: &str, retain: bool) {
        if let Err(e) = self
            .client
            .publish(topic, QoS::AtLeastOnce, retain, payload.as_bytes())
        {
            tracing::warn!("mqtt publish {topic}: {e}");
        }
    }

    fn publish_discovery(&mut self, snap: &HostSnapshot) -> usize {
        let prefix = self.cfg.effective_discovery_prefix();
        let dev_id = self.cfg.effective_device_id();
        let base = self.base();
        let avail = self.availability_topic();
        let device = self.device_json();
        let state_topic = format!("{base}/state");

        // Mark online (retained).
        self.publish_text(&avail, "online", true);

        let mut count = 0usize;

        // 1. Host-level sensors.
        let sensors = [
            (
                "host_status",
                "Server Host Status",
                "{{ value_json.state_label }}",
                "mdi:server-network",
                None,
                true,
            ),
            (
                "active_servers",
                "Active Servers",
                "{{ value_json.active_servers }}",
                "mdi:server",
                Some("measurement"),
                false,
            ),
            (
                "ready_servers",
                "Ready Servers",
                "{{ value_json.ready_servers }}",
                "mdi:check-circle-outline",
                Some("measurement"),
                false,
            ),
            (
                "in_match_servers",
                "In-Match Servers",
                "{{ value_json.in_match_servers }}",
                "mdi:gamepad-variant",
                Some("measurement"),
                false,
            ),
            (
                "draining_servers",
                "Queued for Shutdown",
                "{{ value_json.draining_servers }}",
                "mdi:timer-sand",
                Some("measurement"),
                false,
            ),
            (
                "total_matches",
                "Total Matches Hosted",
                "{{ value_json.total_matches }}",
                "mdi:trophy-outline",
                Some("total_increasing"),
                false,
            ),
        ];

        for (key, name, tmpl, icon, state_class, with_attrs) in sensors {
            let mut payload = json!({
                "name": name,
                "unique_id": format!("{dev_id}_{key}"),
                "object_id": format!("{dev_id}_{key}"),
                "state_topic": state_topic,
                "value_template": tmpl,
                "availability_topic": avail,
                "payload_available": "online",
                "payload_not_available": "offline",
                "icon": icon,
                "device": device,
            });
            if let Some(sc) = state_class {
                payload["state_class"] = json!(sc);
            }
            if with_attrs {
                payload["json_attributes_topic"] = json!(state_topic);
            }
            let topic = format!("{prefix}/sensor/{dev_id}/{key}/config");
            self.publish_json(&topic, &payload, true);
            count += 1;
        }

        // 2. Binary sensor: Supervisor Running.
        let sup_payload = json!({
            "name": "Supervisor Running",
            "unique_id": format!("{dev_id}_supervisor_running"),
            "object_id": format!("{dev_id}_supervisor_running"),
            "state_topic": state_topic,
            "value_template": "{{ 'ON' if value_json.supervisor_running else 'OFF' }}",
            "payload_on": "ON",
            "payload_off": "OFF",
            "device_class": "running",
            "availability_topic": avail,
            "payload_available": "online",
            "payload_not_available": "offline",
            "device": device,
        });
        self.publish_json(
            &format!("{prefix}/binary_sensor/{dev_id}/supervisor_running/config"),
            &sup_payload,
            true,
        );
        count += 1;

        // 3. Action buttons: Start All, Queue All for Shutdown, Shutdown All Now.
        let buttons = [
            ("start_all", "Start All Servers", "mdi:play"),
            (
                "queue_shutdown_all",
                "Queue All for Shutdown",
                "mdi:stop-circle-outline",
            ),
            ("shutdown_now_all", "Shutdown All Now", "mdi:power"),
        ];
        for (key, name, icon) in buttons {
            let payload = json!({
                "name": name,
                "unique_id": format!("{dev_id}_{key}"),
                "object_id": format!("{dev_id}_{key}"),
                "command_topic": format!("{base}/cmd/{key}"),
                "payload_press": "PRESS",
                "availability_topic": avail,
                "payload_available": "online",
                "payload_not_available": "offline",
                "icon": icon,
                "device": device,
            });
            let topic = format!("{prefix}/button/{dev_id}/{key}/config");
            self.publish_json(&topic, &payload, true);
            count += 1;
        }

        // 4. Per-server status sensors (dynamically kept in sync with servers.json).
        let current_slugs: BTreeSet<String> = snap
            .servers
            .iter()
            .map(|s| sanitize_id(&s.name))
            .filter(|s| !s.is_empty())
            .collect();

        // Clear discovery for servers removed from servers.json.
        let removed: Vec<String> = self
            .discovered_servers
            .difference(&current_slugs)
            .cloned()
            .collect();
        for slug in removed {
            let topic = format!("{prefix}/sensor/{dev_id}/server_{slug}/config");
            self.publish_text(&topic, "", true);
            self.discovered_servers.remove(&slug);
        }

        for s in &snap.servers {
            let slug = sanitize_id(&s.name);
            if slug.is_empty() {
                continue;
            }
            let srv_state_topic = format!("{base}/servers/{slug}/state");
            let payload = json!({
                "name": format!("Server {}", s.name),
                "unique_id": format!("{dev_id}_server_{slug}"),
                "object_id": format!("{dev_id}_server_{slug}"),
                "state_topic": srv_state_topic,
                "value_template": "{{ value_json.state_label }}",
                "json_attributes_topic": srv_state_topic,
                "availability_topic": avail,
                "payload_available": "online",
                "payload_not_available": "offline",
                "icon": "mdi:disc",
                "device": device,
            });
            let topic = format!("{prefix}/sensor/{dev_id}/server_{slug}/config");
            self.publish_json(&topic, &payload, true);
            self.discovered_servers.insert(slug);
            count += 1;
        }

        self.discovery_sent = true;
        count
    }

    fn publish_state(&mut self, snap: &HostSnapshot) -> usize {
        // Re-run discovery if server list membership changed or discovery hasn't been sent yet.
        let current_slugs: BTreeSet<String> = snap
            .servers
            .iter()
            .map(|s| sanitize_id(&s.name))
            .filter(|s| !s.is_empty())
            .collect();
        let mut entities_count = 10 + self.discovered_servers.len();
        if !self.discovery_sent || current_slugs != self.discovered_servers {
            entities_count = self.publish_discovery(snap);
        }

        let base = self.base();
        let state_topic = format!("{base}/state");

        let host_payload = json!({
            "backend": snap.backend,
            "state": snap.state,
            "state_label": snap.state_label,
            "supervisor_running": snap.supervisor_running,
            "total_servers": snap.total_servers,
            "active_servers": snap.active_servers,
            "ready_servers": snap.ready_servers,
            "in_match_servers": snap.in_match_servers,
            "draining_servers": snap.draining_servers,
            "starting_servers": snap.starting_servers,
            "stopping_servers": snap.stopping_servers,
            "error_servers": snap.error_servers,
            "stopped_servers": snap.stopped_servers,
            "total_matches": snap.total_matches,
            "servers_summary": snap.servers.iter().map(|s| json!({
                "name": s.name,
                "state": s.state,
                "state_label": s.state_label,
                "port": s.port,
                "run": s.run,
                "in_match": s.in_match,
                "matches": s.matches,
            })).collect::<Vec<_>>(),
            "timestamp": snap.timestamp,
        });
        self.publish_json(&state_topic, &host_payload, true);

        for s in &snap.servers {
            let slug = sanitize_id(&s.name);
            if slug.is_empty() {
                continue;
            }
            let srv_topic = format!("{base}/servers/{slug}/state");
            let srv_payload = json!({
                "name": s.name,
                "state": s.state,
                "state_label": s.state_label,
                "port": s.port,
                "run": s.run,
                "alive": s.alive,
                "in_match": s.in_match,
                "queued_shutdown": s.queued_shutdown,
                "regions": s.regions,
                "guilds": s.guilds,
                "public_ip": s.public_ip,
                "runtime": s.runtime,
                "session": s.session,
                "matches": s.matches,
                "restarts": s.restarts,
                "registrations": s.registrations,
                "uptime_s": s.uptime_s,
                "last_error": s.last_error,
            });
            self.publish_json(&srv_topic, &srv_payload, true);
        }

        entities_count
    }

    fn shutdown(self) {
        self.stop.store(true, Ordering::Relaxed);
        let avail = self.availability_topic();
        let _ = self
            .client
            .publish(&avail, QoS::AtLeastOnce, true, b"offline".to_vec());
        let _ = self.client.disconnect();
    }
}

fn start_session(app: Arc<AppState>, cfg: Config) -> Option<ActiveSession> {
    if !cfg.mqtt_configured() {
        let mut st = app.mqtt_status.lock().unwrap();
        *st = MqttStatus {
            enabled: cfg.mqtt_enabled,
            configured: false,
            connected: false,
            broker: String::new(),
            last_error: if cfg.mqtt_enabled {
                "Enter your MQTT broker host in Home Assistant settings.".into()
            } else {
                "MQTT integration is disabled.".into()
            },
            discovery_published: false,
            entities_count: 0,
            last_publish_unix: 0,
        };
        return None;
    }

    let dev_id = cfg.effective_device_id();
    let client_id = format!("{dev_id}_{}", std::process::id());
    let mut opts = MqttOptions::new(client_id, cfg.mqtt_host.trim(), cfg.mqtt_port);
    opts.set_keep_alive(Duration::from_secs(30));
    opts.set_clean_session(true);
    if !cfg.mqtt_username.trim().is_empty() {
        opts.set_credentials(cfg.mqtt_username.trim(), &cfg.mqtt_password);
    }
    if cfg.mqtt_tls {
        opts.set_transport(Transport::tls_with_default_config());
    }

    let base = format!("{}/{}", cfg.effective_base_topic(), dev_id);
    let avail_topic = format!("{base}/availability");
    opts.set_last_will(LastWill::new(
        avail_topic.clone(),
        "offline",
        QoS::AtLeastOnce,
        true,
    ));

    let broker_label = format!(
        "{}://{}:{}",
        if cfg.mqtt_tls { "mqtts" } else { "mqtt" },
        cfg.mqtt_host.trim(),
        cfg.mqtt_port
    );

    {
        let mut st = app.mqtt_status.lock().unwrap();
        st.enabled = true;
        st.configured = true;
        st.connected = false;
        st.broker = broker_label.clone();
        st.last_error = "Connecting...".into();
        st.discovery_published = false;
    }

    let (client, mut connection) = Client::new(opts, 64);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_loop = stop.clone();
    let app_loop = app.clone();
    let client_loop = client.clone();
    let cmd_filter = format!("{base}/cmd/+");
    let ha_birth_topic = format!("{}/status", cfg.effective_discovery_prefix());
    let base_prefix = format!("{base}/cmd/");

    std::thread::Builder::new()
        .name("mqtt-eventloop".into())
        .spawn(move || {
            for notification in connection.iter() {
                if stop_loop.load(Ordering::Relaxed) {
                    break;
                }
                match notification {
                    Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                        tracing::info!("MQTT connected to {broker_label}");
                        if let Ok(mut st) = app_loop.mqtt_status.lock() {
                            st.connected = true;
                            st.last_error.clear();
                        }
                        let _ = client_loop.subscribe(&cmd_filter, QoS::AtLeastOnce);
                        let _ = client_loop.subscribe(&ha_birth_topic, QoS::AtLeastOnce);
                        let _ = app_loop.mqtt_tx.send(MqttCmd::Republish);
                    }
                    Ok(Event::Incoming(Incoming::Publish(p))) => {
                        let topic = p.topic.as_str();
                        let payload = String::from_utf8_lossy(&p.payload).trim().to_string();
                        if topic == ha_birth_topic {
                            if payload.eq_ignore_ascii_case("online") {
                                tracing::info!("Home Assistant came online; republishing MQTT discovery");
                                let _ = app_loop.mqtt_tx.send(MqttCmd::Republish);
                            }
                        } else if let Some(cmd) = topic.strip_prefix(&base_prefix) {
                            handle_mqtt_command(&app_loop, cmd, &payload);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if stop_loop.load(Ordering::Relaxed) {
                            break;
                        }
                        let err_msg = format!("{e}");
                        tracing::warn!("MQTT error ({broker_label}): {err_msg}");
                        if let Ok(mut st) = app_loop.mqtt_status.lock() {
                            st.connected = false;
                            st.last_error = err_msg;
                        }
                        std::thread::sleep(Duration::from_secs(5));
                    }
                }
            }
            tracing::info!("MQTT event loop exited for {broker_label}");
        })
        .expect("spawn mqtt-eventloop");

    Some(ActiveSession {
        cfg,
        client,
        stop,
        discovered_servers: BTreeSet::new(),
        discovery_sent: false,
    })
}

fn handle_mqtt_command(app: &Arc<AppState>, cmd: &str, _payload: &str) {
    tracing::info!("received Home Assistant MQTT command: {cmd}");
    let res = match cmd {
        "start_all" => app.action_start_all().map(|_| ()),
        "queue_shutdown_all" => app.action_queue_shutdown_all().map(|_| ()),
        "shutdown_now_all" => app.action_shutdown_now_all().map(|_| ()),
        other => {
            tracing::warn!("ignoring unknown MQTT command '{other}'");
            Ok(())
        }
    };
    if let Err(e) = res {
        tracing::error!("MQTT command '{cmd}' failed: {e:#}");
    }
    // Immediately refresh snapshot and push updated state back to HA.
    app.refresh_and_publish();
}

fn run_manager(app: Arc<AppState>, rx: std::sync::mpsc::Receiver<MqttCmd>) {
    let initial_cfg = app.config.lock().unwrap().clone();
    let mut session = start_session(app.clone(), initial_cfg);

    while let Ok(cmd) = rx.recv() {
        match cmd {
            MqttCmd::Shutdown => {
                if let Some(s) = session.take() {
                    s.shutdown();
                }
                break;
            }
            MqttCmd::Reload => {
                if let Some(s) = session.take() {
                    s.shutdown();
                }
                let cfg = app.config.lock().unwrap().clone();
                session = start_session(app.clone(), cfg);
            }
            MqttCmd::Republish => {
                if let Some(s) = session.as_mut() {
                    let snap = app.snapshot.lock().unwrap().clone();
                    let n = s.publish_discovery(&snap);
                    s.publish_state(&snap);
                    update_publish_status(&app.mqtt_status, n, true);
                }
            }
            MqttCmd::Publish(snap) => {
                if let Some(s) = session.as_mut() {
                    let connected = app.mqtt_status.lock().unwrap().connected;
                    if connected {
                        let n = s.publish_state(&snap);
                        update_publish_status(&app.mqtt_status, n, s.discovery_sent);
                    }
                }
            }
        }
    }
}

fn update_publish_status(status: &Mutex<MqttStatus>, entities: usize, discovery: bool) {
    if let Ok(mut st) = status.lock() {
        st.entities_count = entities;
        st.discovery_published = discovery;
        st.last_publish_unix = crate::server_host::now_unix();
    }
}
