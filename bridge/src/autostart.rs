//! OS login autostart toggle for `echovr-ha-bridge`, controlled from the launcher plugin UI.

use anyhow::{Context, Result};

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const VALUE_NAME: &str = "EchoVRHomeAssistantBridge";

pub fn is_enabled() -> bool {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        hkcu.open_subkey(RUN_KEY)
            .ok()
            .and_then(|k| k.get_value::<String, _>(VALUE_NAME).ok())
            .is_some_and(|v| !v.trim().is_empty())
    }
    #[cfg(target_os = "linux")]
    {
        linux_desktop_path().is_some_and(|p| p.is_file())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

pub fn set_enabled(on: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .context("open HKCU Run key")?;
        if on {
            let exe = std::env::current_exe().context("resolve bridge executable path")?;
            let cmd = format!("\"{}\"", exe.display());
            key.set_value(VALUE_NAME, &cmd)
                .context("write autostart entry")?;
        } else {
            let _ = key.delete_value(VALUE_NAME);
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let Some(path) = linux_desktop_path() else {
            anyhow::bail!("could not determine ~/.config/autostart directory");
        };
        if on {
            let exe = std::env::current_exe().context("resolve bridge executable path")?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let content = format!(
                "[Desktop Entry]\nType=Application\nName=Echo VR Home Assistant Bridge\nExec=\"{}\"\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            );
            std::fs::write(&path, content)?;
        } else if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = on;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn linux_desktop_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("autostart").join("echovr-ha-bridge.desktop"))
}
