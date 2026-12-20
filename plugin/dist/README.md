# Home Assistant (Echo VR Launcher Plugin)

Connects the official Echo VR Launcher's **Server host** to **Home Assistant** using **MQTT Auto-Discovery**.

## What it provides in Home Assistant

A single **Echo VR Server Host** device is created automatically (no YAML required) with:

- **Sensors:**
  - `Server Host Status` (`Stopped`, `Starting`, `Ready`, `In a match`, `Queued for shutdown`, `Stopping`, `Error`) with full JSON attributes
  - `Active Servers`, `Ready Servers`, `In-Match Servers`, `Queued for Shutdown`, `Total Matches Hosted`
  - `Supervisor Running` (binary sensor)
  - One sensor per configured server instance (`Server <name>`) with live state, port, nEVR version, registered address, matches, restarts, and uptime
- **Control Buttons:**
  - **Start All Servers** — sets all servers to run and starts `EchoVR_Launcher --server-host` if needed
  - **Queue All for Shutdown** — stops idle instances immediately and lets active matches finish cleanly before shutting down
  - **Shutdown All Now** — stops all server instances immediately

## Setup

1. Install this plugin in the Echo VR Launcher.
2. Download and run `echovr-ha-bridge.exe` from GitHub Releases (the plugin prompts with a one-click download button when the bridge isn't running).
3. Enter your Home Assistant MQTT broker host, port, and credentials right in the plugin's UI and press **Apply & Reconnect**.
