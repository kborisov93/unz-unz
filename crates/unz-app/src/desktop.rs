//! The app's icon outside its window: in the taskbar, the window switcher and the
//! start menu.
//!
//! On Linux the window carries an *app id* (`unz-unz`), and the desktop (WSLg too)
//! looks up a `.desktop` file of that name for the icon. So at every start we make
//! sure `~/.local/share/applications/unz-unz.desktop` and its icon exist, pointing
//! at this program. Windows takes the icon from the program file itself (packaging).
//!
//! WSLg is the exception: it only reads `/usr/share/applications`, so there the
//! entry has to be copied once with `sudo` (the app prints the command).

use std::sync::Arc;

pub const APP_ID: &str = "unz-unz";
const ICON_PNG: &[u8] = include_bytes!("../assets/icon-512.png");

/// The icon as pixels, for X11 (Wayland ignores it and uses the `.desktop` file).
pub fn icon() -> Option<Arc<image::RgbaImage>> {
    match image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png) {
        Ok(img) => Some(Arc::new(img.into_rgba8())),
        Err(e) => {
            log::warn!("the built-in icon is unreadable: {e}");
            None
        }
    }
}

/// Writes the `.desktop` file and icon if they're missing or out of date.
/// Failing here only costs the icon, so problems are logged, not returned.
#[cfg(target_os = "linux")]
pub fn install() {
    if let Err(e) = try_install() {
        log::warn!("could not set up the taskbar icon: {e:#}");
    }
}

#[cfg(not(target_os = "linux"))]
pub fn install() {}

#[cfg(target_os = "linux")]
fn try_install() -> anyhow::Result<()> {
    use std::path::{Path, PathBuf};

    use anyhow::Context as _;

    /// Writes `bytes` unless the file already holds exactly them; true if it wrote.
    fn write_if_changed(path: &Path, bytes: &[u8]) -> anyhow::Result<bool> {
        if std::fs::read(path).is_ok_and(|old| old == bytes) {
            return Ok(false);
        }
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))?;
        Ok(true)
    }

    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .context("no home folder")?;
    let icon = data_home.join(format!("icons/hicolor/512x512/apps/{APP_ID}.png"));
    let icon_changed = write_if_changed(&icon, ICON_PNG)?;

    // the app finds config.toml and data/ relative to the folder it starts in
    let exe = std::env::current_exe()?;
    let dir = std::env::current_dir()?;
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=unz-unz\n\
         Comment=Find the tracks from your playlists on Soulseek\n\
         Exec=\"{exe}\"\n\
         Path={dir}\n\
         Icon={icon}\n\
         StartupWMClass={APP_ID}\n\
         Categories=AudioVideo;Audio;\n\
         Terminal=false\n",
        exe = exe.display(),
        dir = dir.display(),
        icon = icon.display(),
    );
    let entry_changed = write_if_changed(
        &data_home.join(format!("applications/{APP_ID}.desktop")),
        entry.as_bytes(),
    )?;
    if icon_changed || entry_changed {
        log::info!("installed the app icon and start menu entry ({})", data_home.display());
    }
    // WSLg (Linux windows on Windows) only reads the system-wide folder, which needs
    // admin rights to write; say once per start how to copy the entry there
    let system_entry = Path::new("/usr/share/applications").join(format!("{APP_ID}.desktop"));
    if std::env::var_os("WSL_DISTRO_NAME").is_some()
        && std::fs::read(&system_entry).ok().as_deref() != Some(entry.as_bytes())
    {
        log::info!(
            "for the taskbar icon on Windows, run once: sudo cp {} {}",
            data_home.join(format!("applications/{APP_ID}.desktop")).display(),
            system_entry.display()
        );
    }
    Ok(())
}
