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
