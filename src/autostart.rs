use crate::files::{FileAccess, write_file_atomically};
use crate::logo::{SVG_LOGO, build_app_icon_png};
use crate::models::Platform;
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Returns the platform-standard startup entry location for SaveVault.
pub fn default_autostart_path(platform: Platform) -> PathBuf {
    match platform {
        Platform::Linux => dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("autostart")
            .join("savevault.desktop"),
        Platform::MacOs => dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library")
            .join("LaunchAgents")
            .join("io.savevault.app.plist"),
        Platform::Windows => dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Startup")
            .join("SaveVault.cmd"),
    }
}

/// Whether SaveVault starts at login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Autostart {
    Enabled,
    Disabled,
}

/// Writes or removes the startup launcher at `target_path` for `platform`.
pub fn configure_autostart_at(
    autostart: Autostart,
    platform: Platform,
    target_path: &Path,
    exe_path: &Path,
    icon_path: Option<&Path>,
) -> Result<()> {
    if autostart == Autostart::Disabled {
        if target_path.exists() {
            fs::remove_file(target_path).with_context(|| {
                format!("Failed to remove startup entry {}", target_path.display())
            })?;
        }
        return Ok(());
    }

    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create startup directory {}", parent.display())
        })?;
    }

    let exe_str = exe_path.display().to_string();
    let contents = match platform {
        Platform::Linux => {
            let icon_line = icon_path
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "savevault".to_string());
            format!(
                "[Desktop Entry]\n\
                 Type=Application\n\
                 Version=1.0\n\
                 Name=SaveVault\n\
                 Comment=Automatic game save backup, profiles, rollback and sync\n\
                 Exec=\"{exe_str}\" --minimized\n\
                 Icon={icon_line}\n\
                 Terminal=false\n\
                 StartupNotify=false\n\
                 StartupWMClass=savevault\n\
                 X-GNOME-Autostart-enabled=true\n"
            )
        }
        Platform::MacOs => {
            let escaped = exe_str
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\">\n\
                 <dict>\n\
                   <key>Label</key>\n\
                   <string>io.savevault.app</string>\n\
                   <key>ProgramArguments</key>\n\
                   <array>\n\
                     <string>{escaped}</string>\n\
                     <string>--minimized</string>\n\
                   </array>\n\
                   <key>RunAtLoad</key>\n\
                   <true/>\n\
                 </dict>\n\
                 </plist>\n"
            )
        }
        Platform::Windows => {
            format!("@echo off\r\nstart \"\" \"{exe_str}\" --minimized\r\n")
        }
    };

    fs::write(target_path, contents).with_context(|| {
        format!("Failed to write startup entry {}", target_path.display())
    })?;
    Ok(())
}

fn resolve_launch_exe() -> Result<PathBuf> {
    // Inside an AppImage the running binary lives in a temporary mount that disappears on exit;
    // the AppImage file itself is what has to be launched.
    match std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        Some(appimage) => Ok(appimage),
        None => std::env::current_exe()
            .context("Could not determine current executable path"),
    }
}

fn write_asset(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, bytes);
}

/// Whether SaveVault has an entry in the desktop's app menu (Linux; always `Absent` elsewhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEntry {
    Present,
    Absent,
}

/// The menu entry is named after the window's app id (`savevault`), so Wayland docks and
/// taskbars show its icon for the running window.
const MENU_ENTRY_FILE: &str = "applications/savevault.desktop";
const MENU_ICON_FILES: [&str; 3] = [
    "icons/hicolor/scalable/apps/savevault.svg",
    "icons/hicolor/64x64/apps/savevault.png",
    "icons/hicolor/256x256/apps/savevault.png",
];

pub fn app_menu_entry() -> MenuEntry {
    let installed = Platform::current() == Platform::Linux
        && dirs::data_local_dir()
            .is_some_and(|data| data.join(MENU_ENTRY_FILE).is_file());
    if installed {
        MenuEntry::Present
    } else {
        MenuEntry::Absent
    }
}

/// Adds or removes SaveVault's app-menu entry and icons under `$XDG_DATA_HOME` (Linux only).
/// Only done when the user switches it on in Settings; nothing is written on start.
pub fn set_app_menu_entry(entry: MenuEntry) -> Result<PathBuf> {
    if Platform::current() != Platform::Linux {
        anyhow::bail!("An app-menu entry is only added on Linux.");
    }
    let data = dirs::data_local_dir()
        .context("Could not find the user data folder ($XDG_DATA_HOME)")?;
    match entry {
        MenuEntry::Present => install_menu_entry_at(&data, &resolve_launch_exe()?),
        MenuEntry::Absent => remove_menu_entry_at(&data),
    }
}

fn install_menu_entry_at(data: &Path, exe: &Path) -> Result<PathBuf> {
    let png = build_app_icon_png();
    let icons: [&[u8]; 3] = [SVG_LOGO.as_bytes(), &png, &png];
    for (file, bytes) in MENU_ICON_FILES.iter().zip(icons) {
        write_file_atomically(&data.join(file), bytes, FileAccess::KeepExisting)?;
    }
    let desktop_path = data.join(MENU_ENTRY_FILE);
    write_file_atomically(
        &desktop_path,
        menu_entry_contents(exe).as_bytes(),
        FileAccess::KeepExisting,
    )?;
    Ok(desktop_path)
}

fn remove_menu_entry_at(data: &Path) -> Result<PathBuf> {
    let desktop_path = data.join(MENU_ENTRY_FILE);
    for file in MENU_ICON_FILES
        .iter()
        .map(|f| data.join(f))
        .chain([desktop_path.clone()])
    {
        if file.is_file() {
            fs::remove_file(&file)
                .with_context(|| format!("Failed to remove {}", file.display()))?;
        }
    }
    Ok(desktop_path)
}

fn menu_entry_contents(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name=SaveVault\n\
         GenericName=Game Save Manager\n\
         Comment=Automatic game save backup, profiles, rollback and sync\n\
         Exec=\"{}\"\n\
         Icon=savevault\n\
         Terminal=false\n\
         Categories=Utility;Archiving;\n\
         Keywords=game;save;backup;git;steam;gog;epic;\n\
         StartupWMClass=savevault\n",
        exe.display()
    )
}

/// Configures SaveVault to run (or stop running) automatically at login on the current platform.
pub fn set_system_autostart(autostart: Autostart) -> Result<PathBuf> {
    let platform = Platform::current();
    let target_path = default_autostart_path(platform);
    let exe_path = resolve_launch_exe()?;

    let icon_path = if autostart == Autostart::Enabled && platform == Platform::Linux {
        let icon_file = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("icons")
            .join("hicolor")
            .join("scalable")
            .join("apps")
            .join("savevault.svg");
        write_asset(&icon_file, SVG_LOGO.as_bytes());
        Some(icon_file)
    } else {
        None
    };

    configure_autostart_at(
        autostart,
        platform,
        &target_path,
        &exe_path,
        icon_path.as_deref(),
    )?;
    Ok(target_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn menu_entry_is_added_and_removed_completely() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("share");
        let exe = Path::new("/home/me/Apps/SaveVault-1.0.0-x86_64.AppImage");

        let desktop = install_menu_entry_at(&data, exe).unwrap();

        let contents = fs::read_to_string(&desktop).unwrap();
        assert!(
            contents.contains("Exec=\"/home/me/Apps/SaveVault-1.0.0-x86_64.AppImage\""),
            "{contents}"
        );
        assert!(contents.contains("Icon=savevault\n"));
        for icon in MENU_ICON_FILES {
            assert!(data.join(icon).is_file(), "{icon}");
        }

        remove_menu_entry_at(&data).unwrap();

        assert!(!desktop.exists());
        assert!(MENU_ICON_FILES.iter().all(|icon| !data.join(icon).exists()));
        remove_menu_entry_at(&data).expect("removing twice is fine");
    }
}
