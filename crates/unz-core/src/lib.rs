//! Everything unz-unz does that isn't drawing the window: the database,
//! settings, title parsing, Soulseek matching, downloads, the library, audio
//! checks and analysis, tags and Rekordbox export. The desktop app
//! (`crates/unz-app`) and the command line (`crates/unz-cli`) use it.

pub mod actions;
pub mod activity;
pub mod analysis;
pub mod artwork;
pub mod bandcamp;
pub mod config;
pub mod db;
pub mod decode;
pub mod fuzz;
pub mod library;
pub mod library_index;
pub mod matcher;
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
