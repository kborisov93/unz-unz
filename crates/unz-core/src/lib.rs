//! Everything unz-unz does that isn't drawing the window: the database,
//! settings, title parsing, Soulseek matching, downloads, the library, audio
//! checks and analysis, tags and Rekordbox export. The desktop app
//! (`crates/unz-app`) and the command line (`crates/unz-cli`) use it.

pub mod actions;
pub mod activity;
pub mod analysis;
pub mod artwork;
pub mod bandcamp;
pub mod changelog;
pub mod config;
pub mod db;
pub mod decode;
pub mod fuzz;
pub mod library;
pub mod library_index;
pub mod matcher;
pub mod mcp;
pub mod models;
pub mod normalize;
pub mod own_playlists;
pub mod pipeline;
pub mod playlists;
pub mod quality;
pub mod rekordbox;
pub mod slskd;
pub mod slskd_manager;
pub mod sound;
pub mod sources;
pub mod spotify;
pub mod store;
pub mod sync;
pub mod tagging;
#[cfg(test)]
mod testutil;
pub mod update;
pub mod worker;

/// Checks a downloaded file against the SHA-256 it should have (hex, any case);
/// a file that doesn't match is deleted. For the helper programs the app
/// downloads itself (slskd, yt-dlp): a program that isn't the published one
/// must never run.
pub fn check_download(file: &std::path::Path, expected: &str) -> anyhow::Result<()> {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut std::fs::File::open(file)?, &mut hasher)?;
    let actual = format!("{:x}", hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        let _ = std::fs::remove_file(file);
        anyhow::bail!(
            "{} isn't the published file (its checksum doesn't match); it was deleted",
            file.display()
        );
    }
    Ok(())
}

/// Runs `f`; a crash (a panic) inside becomes an error like any other. For code
/// that reads files we didn't make: a damaged one shouldn't stop everything else.
pub fn no_panic<T>(f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let what = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown".into());
        Err(anyhow::anyhow!("crashed: {what}"))
    })
}

/// A `Command` for a helper program (yt-dlp, slskd). On Windows it runs without
/// a console window: the app has none, so Windows would open one for each
/// program it starts, a black window flashing up with every sync.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
