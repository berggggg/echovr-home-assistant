//! Persistent configuration for `echovr-ha-bridge`.
//!
//! Stored in `<data_local_dir>/EchoVR_HA_Bridge/config.json` (Windows:
//! `%LOCALAPPDATA%\EchoVR_HA_Bridge\config.json`, Linux:
//! `~/.local/share/echovr-ha-bridge/config.json`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_HTTP_PORT: u16 = 24780;
pub const DEFAULT_MQTT_PORT: u16 = 1883;
pub const DEFAULT_DISCOVERY_PREFIX: &str = "homeassistant";
pub const DEFAULT_BASE_TOPIC: &str = "echovr_server_host";
pub const DEFAULT_DEVICE_NAME: &str = "Echo VR Server Host";
pub const DEFAULT_POLL_INTERVAL_S: u64 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    /// Local HTTP port for the Echo VR Launcher plugin UI (always bound to 127.0.0.1).
    pub http_port: u16,
    /// Enable MQTT connection and Home Assistant auto-discovery.
    pub mqtt_enabled: bool,
    /// MQTT broker hostname or IP (e.g. `homeassistant.local` or `192.168.1.10`).
    pub mqtt_host: String,
    /// MQTT broker port (1883 for plain TCP, 8883 for TLS).
    pub mqtt_port: u16,
    /// Optional MQTT username.
    pub mqtt_username: String,
    /// Optional MQTT password.
    pub mqtt_password: String,
    /// Use TLS when connecting to the MQTT broker.
    pub mqtt_tls: bool,
    /// Home Assistant MQTT discovery prefix (default: `homeassistant`).
    pub discovery_prefix: String,
    /// Base MQTT topic for this bridge's state and command topics.
    pub base_topic: String,
    /// Friendly device name shown in Home Assistant.
    pub device_name: String,
    /// Stable unique ID suffix for Home Assistant entities (auto-generated if empty).
    pub device_id: String,
    /// Optional explicit path to `EchoVR_Launcher(.exe)` used to spawn `--server-host`.
    pub launcher_exe: String,
    /// Last auto-detected path to `EchoVR_Launcher(.exe)` (cached so Start works when GUI is closed).
    pub detected_launcher_exe: String,
    /// Optional override for the launcher's `server-host` data folder.
    pub server_host_dir: String,
    /// How often (in seconds) to poll server-host status files (1–60).
    pub poll_interval_s: u64,
    /// Start this bridge automatically on Windows/Linux login.
    pub autostart: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http_port: DEFAULT_HTTP_PORT,
            mqtt_enabled: true,
            mqtt_host: String::new(),
            mqtt_port: DEFAULT_MQTT_PORT,
            mqtt_username: String::new(),
            mqtt_password: String::new(),
            mqtt_tls: false,
            discovery_prefix: DEFAULT_DISCOVERY_PREFIX.to_string(),
            base_topic: DEFAULT_BASE_TOPIC.to_string(),
            device_name: DEFAULT_DEVICE_NAME.to_string(),
            device_id: default_device_id(),
            launcher_exe: String::new(),
            detected_launcher_exe: String::new(),
            server_host_dir: String::new(),
            poll_interval_s: DEFAULT_POLL_INTERVAL_S,
            autostart: false,
        }
    }
}

/// Safe public view of `Config` returned by `GET /api/status` (password is never echoed back).
#[derive(Debug, Clone, Serialize)]
pub struct PublicConfig {
    pub http_port: u16,
    pub mqtt_enabled: bool,
    pub mqtt_host: String,
    pub mqtt_port: u16,
    pub mqtt_username: String,
    pub mqtt_has_password: bool,
    pub mqtt_tls: bool,
    pub discovery_prefix: String,
    pub base_topic: String,
    pub device_name: String,
    pub device_id: String,
    pub launcher_exe: String,
    pub detected_launcher_exe: String,
    pub server_host_dir: String,
    pub poll_interval_s: u64,
    pub autostart: bool,
}

impl Config {
    pub fn to_public(&self) -> PublicConfig {
        PublicConfig {
            http_port: self.http_port,
            mqtt_enabled: self.mqtt_enabled,
            mqtt_host: self.mqtt_host.clone(),
            mqtt_port: self.mqtt_port,
            mqtt_username: self.mqtt_username.clone(),
            mqtt_has_password: !self.mqtt_password.is_empty(),
            mqtt_tls: self.mqtt_tls,
            discovery_prefix: self.discovery_prefix.clone(),
            base_topic: self.base_topic.clone(),
            device_name: self.device_name.clone(),
            device_id: self.effective_device_id(),
            launcher_exe: self.launcher_exe.clone(),
            detected_launcher_exe: self.detected_launcher_exe.clone(),
            server_host_dir: self.server_host_dir.clone(),
            poll_interval_s: self.poll_interval_s.clamp(1, 60),
            autostart: self.autostart,
        }
    }

    pub fn effective_device_id(&self) -> String {
        let cleaned = sanitize_id(&self.device_id);
        if cleaned.is_empty() {
            default_device_id()
        } else {
            cleaned
        }
    }

    pub fn effective_discovery_prefix(&self) -> String {
        let p = self.discovery_prefix.trim().trim_matches('/');
        if p.is_empty() {
            DEFAULT_DISCOVERY_PREFIX.to_string()
        } else {
            p.to_string()
        }
    }

    pub fn effective_base_topic(&self) -> String {
        let t = self.base_topic.trim().trim_matches('/');
        if t.is_empty() {
            DEFAULT_BASE_TOPIC.to_string()
        } else {
            t.to_string()
        }
    }

    pub fn effective_device_name(&self) -> String {
        let n = self.device_name.trim();
        if n.is_empty() {
            DEFAULT_DEVICE_NAME.to_string()
        } else {
            n.to_string()
        }
    }

    pub fn mqtt_configured(&self) -> bool {
        self.mqtt_enabled && !self.mqtt_host.trim().is_empty() && self.mqtt_port > 0
    }

    pub fn load() -> Self {
        load_from(&config_path())
    }

    pub fn save(&self) -> Result<()> {
        save_to(&config_path(), self)
    }
}

/// Incoming partial update from `POST /api/config`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ConfigPatch {
    pub mqtt_enabled: Option<bool>,
    pub mqtt_host: Option<String>,
    pub mqtt_port: Option<u16>,
    pub mqtt_username: Option<String>,
    /// Empty string leaves an existing password intact unless `clear_mqtt_password` is true.
    pub mqtt_password: Option<String>,
    pub clear_mqtt_password: Option<bool>,
    pub mqtt_tls: Option<bool>,
    pub discovery_prefix: Option<String>,
    pub base_topic: Option<String>,
    pub device_name: Option<String>,
    pub device_id: Option<String>,
    pub launcher_exe: Option<String>,
    pub server_host_dir: Option<String>,
    pub poll_interval_s: Option<u64>,
    pub autostart: Option<bool>,
}

impl Config {
    /// Applies a patch from the launcher plugin UI, normalizing fields.
    pub fn apply_patch(&mut self, p: ConfigPatch) {
        if let Some(v) = p.mqtt_enabled {
            self.mqtt_enabled = v;
        }
        if let Some(v) = p.mqtt_host {
            self.mqtt_host = v.trim().to_string();
        }
        if let Some(v) = p.mqtt_port {
            if v > 0 {
                self.mqtt_port = v;
            }
        }
        if let Some(v) = p.mqtt_username {
            self.mqtt_username = v.trim().to_string();
        }
        if p.clear_mqtt_password == Some(true) {
            self.mqtt_password.clear();
        } else if let Some(v) = p.mqtt_password {
            if !v.is_empty() {
                self.mqtt_password = v;
            }
        }
        if let Some(v) = p.mqtt_tls {
            self.mqtt_tls = v;
        }
        if let Some(v) = p.discovery_prefix {
            let trimmed = v.trim().trim_matches('/');
            self.discovery_prefix = if trimmed.is_empty() {
                DEFAULT_DISCOVERY_PREFIX.to_string()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = p.base_topic {
            let trimmed = v.trim().trim_matches('/');
            self.base_topic = if trimmed.is_empty() {
                DEFAULT_BASE_TOPIC.to_string()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = p.device_name {
            let trimmed = v.trim();
            self.device_name = if trimmed.is_empty() {
                DEFAULT_DEVICE_NAME.to_string()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = p.device_id {
            let cleaned = sanitize_id(&v);
            self.device_id = if cleaned.is_empty() {
                default_device_id()
            } else {
                cleaned
            };
        }
        if let Some(v) = p.launcher_exe {
            self.launcher_exe = v.trim().to_string();
        }
        if let Some(v) = p.server_host_dir {
            self.server_host_dir = v.trim().to_string();
        }
        if let Some(v) = p.poll_interval_s {
            self.poll_interval_s = v.clamp(1, 60);
        }
        if let Some(v) = p.autostart {
            self.autostart = v;
        }
    }
}

pub fn data_dir() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(std::env::temp_dir);
    if cfg!(windows) {
        base.join("EchoVR_HA_Bridge")
    } else {
        base.join("echovr-ha-bridge")
    }
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn log_path() -> PathBuf {
    data_dir().join("bridge.log")
}

pub fn load_from(path: &Path) -> Config {
    let mut cfg: Config = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if cfg.device_id.trim().is_empty() {
        cfg.device_id = default_device_id();
    }
    cfg.poll_interval_s = cfg.poll_interval_s.clamp(1, 60);
    cfg
}

pub fn save_to(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let part = path.with_extension("json.part");
    let text = serde_json::to_string_pretty(cfg)?;
    std::fs::write(&part, &text).with_context(|| format!("write {}", part.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&part, path).with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

/// Sanitizes an identifier into lowercase ASCII alphanumeric + underscores.
pub fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn default_device_id() -> String {
    let host = sysinfo::System::host_name().unwrap_or_else(|| "pc".to_string());
    let slug = sanitize_id(&host);
    if slug.is_empty() {
        "echovr_host".to_string()
    } else {
        format!("echovr_{slug}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_id_works() {
        assert_eq!(sanitize_id("My Server-01!"), "my_server_01");
        assert_eq!(sanitize_id("  echo-1  "), "echo_1");
        assert_eq!(sanitize_id("___"), "");
    }

    #[test]
    fn patch_preserves_password_unless_cleared() {
        let mut cfg = Config {
            mqtt_password: "secret".into(),
            ..Default::default()
        };
        cfg.apply_patch(ConfigPatch {
            mqtt_host: Some("192.168.1.5".into()),
            mqtt_password: Some(String::new()),
            ..Default::default()
        });
        assert_eq!(cfg.mqtt_host, "192.168.1.5");
        assert_eq!(cfg.mqtt_password, "secret");

        cfg.apply_patch(ConfigPatch {
            clear_mqtt_password: Some(true),
            ..Default::default()
        });
        assert!(cfg.mqtt_password.is_empty());
    }
}
