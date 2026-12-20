//! Localhost-only HTTP JSON API (`127.0.0.1:<port>`) consumed by the Echo VR Launcher
//! Schema 2 plugin (`home-assistant`).
//!
//! Endpoints:
//! - `GET  /api/status`                 -> bridge version, MQTT status, server host snapshot, public config
//! - `POST /api/config`                 -> update MQTT/bridge settings, save, reload MQTT & autostart
//! - `POST /api/actions/start-all`      -> start all configured servers & ensure supervisor runs
//! - `POST /api/actions/queue-shutdown` -> set `run=false` on all servers (wait until matches finish)
//! - `POST /api/actions/shutdown-now`   -> set `run=false` + send `stop-now` to all servers immediately
//! - `POST /api/actions/server`         -> `{ "name": "...", "action": "start|queue_shutdown|stop_now|restart" }`
//! - `POST /api/mqtt/republish`         -> force re-publishing Home Assistant MQTT Auto-Discovery
//! - `POST /api/bridge/stop`            -> gracefully stop the companion bridge

use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::autostart;
use crate::config::ConfigPatch;
use crate::mqtt::{MqttCmd, BRIDGE_VERSION};
use crate::AppState;

const MAX_BODY_BYTES: usize = 256 * 1024;

pub fn bind(port: u16) -> anyhow::Result<Server> {
    let addr = format!("127.0.0.1:{port}");
    Server::http(&addr).map_err(|e| anyhow::anyhow!("bind http://{addr}: {e}"))
}

pub fn serve(server: Server, app: Arc<AppState>) {
    tracing::info!("local HTTP API listening on http://{}", server.server_addr());
    for req in server.incoming_requests() {
        if app.shutting_down.load(Ordering::Relaxed) {
            let _ = respond_json(req, 503, &json!({ "ok": false, "error": "bridge stopping" }));
            break;
        }
        handle(req, &app);
        if app.shutting_down.load(Ordering::Relaxed) {
            break;
        }
    }
}

fn handle(mut req: Request, app: &Arc<AppState>) {
    let method = req.method().clone();
    let raw_url = req.url().to_string();
    let path = raw_url.split('?').next().unwrap_or(&raw_url);

    let result: Result<(u16, Value), (u16, String)> = match (method, path) {
        (Method::Get, "/api/status") | (Method::Get, "/api/health") => {
            app.refresh_snapshot_only();
            let cfg = app.config.lock().unwrap().to_public();
            let mqtt = app.mqtt_status.lock().unwrap().clone();
            let host = app.snapshot.lock().unwrap().clone();
            Ok((
                200,
                json!({
                    "ok": true,
                    "bridge": {
                        "name": "echovr-ha-bridge",
                        "version": BRIDGE_VERSION,
                        "platform": std::env::consts::OS,
                        "pid": std::process::id(),
                        "autostart": autostart::is_enabled(),
                    },
                    "mqtt": mqtt,
                    "host": host,
                    "config": cfg,
                }),
            ))
        }
        (Method::Post, "/api/config") => match read_json::<ConfigPatch>(&mut req) {
            Ok(patch) => match apply_config(app, patch) {
                Ok(pub_cfg) => Ok((200, json!({ "ok": true, "config": pub_cfg }))),
                Err(e) => Err((500, format!("{e:#}"))),
            },
            Err(e) => Err((400, e)),
        },
        (Method::Post, "/api/actions/start-all") => match app.action_start_all() {
            Ok(names) => {
                app.refresh_and_publish();
                Ok((
                    200,
                    json!({
                        "ok": true,
                        "message": format!("Started {} server(s).", names.len()),
                        "servers": names,
                    }),
                ))
            }
            Err(e) => Err((400, format!("{e:#}"))),
        },
        (Method::Post, "/api/actions/queue-shutdown") => match app.action_queue_shutdown_all() {
            Ok(names) => {
                app.refresh_and_publish();
                Ok((
                    200,
                    json!({
                        "ok": true,
                        "message": format!("Queued {} server(s) to shut down when empty.", names.len()),
                        "servers": names,
                    }),
                ))
            }
            Err(e) => Err((400, format!("{e:#}"))),
        },
        (Method::Post, "/api/actions/shutdown-now") => match app.action_shutdown_now_all() {
            Ok(names) => {
                app.refresh_and_publish();
                Ok((
                    200,
                    json!({
                        "ok": true,
                        "message": format!("Shutting down {} server(s) immediately.", names.len()),
                        "servers": names,
                    }),
                ))
            }
            Err(e) => Err((400, format!("{e:#}"))),
        },
        (Method::Post, "/api/actions/server") => {
            #[derive(Deserialize)]
            struct Req {
                name: String,
                action: String,
            }
            match read_json::<Req>(&mut req) {
                Ok(body) => match app.action_server(&body.name, &body.action) {
                    Ok(()) => {
                        app.refresh_and_publish();
                        Ok((
                            200,
                            json!({
                                "ok": true,
                                "message": format!("{}: {}", body.name, body.action),
                            }),
                        ))
                    }
                    Err(e) => Err((400, format!("{e:#}"))),
                },
                Err(e) => Err((400, e)),
            }
        }
        (Method::Post, "/api/mqtt/republish") => {
            let _ = app.mqtt_tx.send(MqttCmd::Republish);
            Ok((
                200,
                json!({ "ok": true, "message": "Republishing Home Assistant MQTT discovery." }),
            ))
        }
        (Method::Post, "/api/bridge/stop") => {
            app.shutting_down.store(true, Ordering::Relaxed);
            let _ = app.mqtt_tx.send(MqttCmd::Shutdown);
            Ok((200, json!({ "ok": true, "message": "Stopping bridge." })))
        }
        _ => Err((404, format!("unknown endpoint {path}"))),
    };

    match result {
        Ok((code, body)) => {
            let _ = respond_json(req, code, &body);
        }
        Err((code, msg)) => {
            let _ = respond_json(req, code, &json!({ "ok": false, "error": msg }));
        }
    }
}

fn apply_config(
    app: &Arc<AppState>,
    patch: ConfigPatch,
) -> anyhow::Result<crate::config::PublicConfig> {
    let want_autostart = patch.autostart;
    let pub_cfg = {
        let mut cfg = app.config.lock().unwrap();
        cfg.apply_patch(patch);
        if let Some(on) = want_autostart {
            if let Err(e) = autostart::set_enabled(on) {
                tracing::warn!("autostart toggle failed: {e:#}");
            }
            cfg.autostart = autostart::is_enabled();
        }
        cfg.save()?;
        cfg.to_public()
    };
    let _ = app.mqtt_tx.send(MqttCmd::Reload);
    app.refresh_and_publish();
    Ok(pub_cfg)
}

fn read_json<T: for<'de> Deserialize<'de>>(req: &mut Request) -> Result<T, String> {
    let mut buf = Vec::new();
    let reader = req.as_reader();
    let mut limited = std::io::Read::take(reader, (MAX_BODY_BYTES + 1) as u64);
    std::io::Read::read_to_end(&mut limited, &mut buf).map_err(|e| format!("read body: {e}"))?;
    if buf.len() > MAX_BODY_BYTES {
        return Err("request body too large".into());
    }
    if buf.is_empty() {
        return serde_json::from_str("{}").map_err(|e| format!("invalid JSON: {e}"));
    }
    serde_json::from_slice(&buf).map_err(|e| format!("invalid JSON: {e}"))
}

fn respond_json(req: Request, status: u16, body: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..])
        .unwrap();
    let resp = Response::from_string(text)
        .with_status_code(StatusCode(status))
        .with_header(header);
    req.respond(resp)
}
