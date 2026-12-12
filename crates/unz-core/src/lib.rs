//! Everything unz-unz does that isn't drawing the window: the database,
//! settings, title parsing, and (as the port continues) Soulseek matching,
//! downloads and the library. The desktop app in `crates/unz-app` uses it.

pub mod actions;
pub mod activity;
pub mod bandcamp;
pub mod config;
pub mod db;
pub mod fuzz;
pub mod library;
pub mod library_index;
pub mod matcher;
pub mod models;
pub mod normalize;
pub mod pipeline;
pub mod playlists;
pub mod slskd;
pub mod slskd_manager;
pub mod sources;
pub mod store;
pub mod sync;
#[cfg(test)]
mod testutil;
pub mod worker;
