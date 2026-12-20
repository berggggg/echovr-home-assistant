# Echo VR Home Assistant Integration

Home Assistant **MQTT Auto-Discovery** integration for the official [Echo VR Launcher](https://github.com/marshmallow-mia/EchoVR_Launcher) **Server Host**, consisting of:

1. **`home-assistant` Launcher Plugin (`plugin/`)** — A Schema 2 WebAssembly plugin that runs inside the Echo VR Launcher UI, showing live server statuses, global and per-instance controls, and all Home Assistant / MQTT settings.
2. **`echovr-ha-bridge` Companion Daemon (`bridge/`)** — A lightweight, standalone Rust background executable that reads the official launcher's `server-host` state (`servers.json`, `alive`, `servers/<name>/status.json`), controls server instances (`run`, `control`, `--server-host`), exposes a localhost-only HTTP API (`127.0.0.1:24780`) for the launcher plugin, and connects to your Home Assistant MQTT broker.

## Quick Start

1. Install the **Home Assistant** plugin in the Echo VR Launcher 
(dev code: ```kmwkp-7cytq-27nek-t34hh-dbvrp-s```)
2. Download `echovr-ha-bridge.exe` from [Releases](https://github.com/berggggg/echovr-home-assistant/releases/latest) and run it once. (It runs silently without a console window.)
3. Open the **Home Assistant** tab in the Echo VR Launcher.
4. Enter your Home Assistant MQTT broker host, port (default `1883`), and optional credentials, toggle **Start bridge with OS login** if desired, and click **Apply & Reconnect**.

## Home Assistant Entities (Auto-Discovered)

Zero YAML required — once connected to your MQTT broker, an **Echo VR Server Host** device appears automatically in Home Assistant with:

| Entity | Type | Description |
|---|---|---|
| **Server Host Status** | `sensor` | Aggregate state (`Stopped`, `Starting`, `Ready`, `In a match`, `Queued for shutdown`, `Stopping`, `Error`) + JSON attributes |
| **Active Servers** | `sensor` | Number of currently live server instances |
| **Ready Servers** | `sensor` | Number of instances registered and waiting for a match |
| **In-Match Servers** | `sensor` | Number of instances currently hosting a match |
| **Queued for Shutdown** | `sensor` | Number of in-match instances draining (will stop once empty) |
| **Total Matches Hosted** | `sensor` | Cumulative matches hosted across all instances |
| **Supervisor Running** | `binary_sensor` | Whether `EchoVR_Launcher --server-host` is running |
| **Server `<name>`** | `sensor` *(per instance)* | Live state + attributes (`port`, `run`, `public_ip`, `runtime`, `session`, `matches`, `restarts`, `uptime_s`, `last_error`) |
| **Start All Servers** | `button` | Sets `run = true` on all configured instances and starts the supervisor if needed |
| **Queue All for Shutdown** | `button` | Sets `run = false` on all instances — idle servers stop immediately, in-match servers finish their match then stop |
| **Shutdown All Now** | `button` | Sets `run = false` and sends `stop-now` to all instances immediately |

## Building from Source

Prerequisites:
- Rust stable toolchain (`rustup`)
- `rustup target add wasm32-unknown-unknown`
- `wasm-tools` (`cargo install wasm-tools`)

```powershell
.\build.ps1
```

Outputs are placed in `release/`:
- `echovr-ha-bridge.exe` (Windows companion daemon)
- `home-assistant-<version>.zip` (ready to upload to a launcher dev folder or catalogue)
- `plugins.json` (dev-folder catalogue snippet with exact SHA-256)
