//! The rows of the database, as Rust types.
//!
//! The schema is the one the earlier Python version created (see `db.rs`), so
//! a `data/unz.db` from that version opens as it is.

use chrono::NaiveDateTime;

/// Generates an enum whose variants are stored in the database as text.
///
/// `as_str` and `parse` are written out once here instead of by hand for every
/// enum. A `macro_rules!` macro is pattern matching on code: `$name`, `$variant`
/// and `$text` are filled in from each use below.
macro_rules! text_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $($(#[$vdoc])* $variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The text stored in the database.
            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }

            /// The variant for a database value; `None` for anything unknown.
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some($name::$variant),)+ _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

text_enum! {
    /// Where a list of tracks comes from.
    SourceKind {
        /// A playlist or a single video.
        Youtube = "youtube",
        /// Likes or a set.
        Soundcloud = "soundcloud",
        BandcampWishlist = "bandcamp_wishlist",
        /// A public playlist or album (the first 100 tracks; see `spotify`).
        Spotify = "spotify",
    }
}

text_enum! {
    /// Where a track is on its way from "wanted" to "in the library".
    TrackStatus {
        New = "new",
        Searching = "searching",
        Matched = "matched",
        NeedsReview = "needs_review",
        NotFound = "not_found",
        Downloading = "downloading",
        Downloaded = "downloaded",
        Imported = "imported",
        /// A matching file already exists in the library or a scanned folder.
        InLibrary = "in_library",
        Failed = "failed",
        Ignored = "ignored",
    }
}

text_enum! {
    DownloadState {
        Queued = "queued",
        InProgress = "in_progress",
        Succeeded = "succeeded",
        Failed = "failed",
        Cancelled = "cancelled",
    }
}

impl TrackStatus {
    /// How the status is shown to people.
    pub fn label(self) -> &'static str {
        match self {
            TrackStatus::New => "new",
            TrackStatus::Searching => "searching",
            TrackStatus::Matched => "matched",
            TrackStatus::NeedsReview => "needs review",
            TrackStatus::NotFound => "not found",
            TrackStatus::Downloading => "downloading",
            TrackStatus::Downloaded => "downloaded",
            TrackStatus::Imported => "imported",
            TrackStatus::InLibrary => "in library",
            TrackStatus::Failed => "failed",
            TrackStatus::Ignored => "ignored",
        }
    }

    /// True when the track's file is on disk.
    pub fn has_file(self) -> bool {
        matches!(self, TrackStatus::Imported | TrackStatus::InLibrary)
    }
}

/// A list we follow: a playlist, likes, a wishlist.
#[derive(Debug, Clone)]
pub struct Source {
    pub id: i64,
    pub kind: SourceKind,
    pub url: String,
    pub name: Option<String>,
    pub enabled: bool,
    /// Library subfolder (or absolute path) for this source's tracks.
    pub folder: Option<String>,
    pub last_synced_at: Option<NaiveDateTime>,
    pub created_at: NaiveDateTime,
}

impl Source {
    /// The name, or the URL when the source has none yet.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.url)
    }
}

/// One piece of music we want, deduplicated across sources by `key`.
#[derive(Debug, Clone)]
pub struct Track {
    pub id: i64,
    /// Normalized `artist|title|mix`, see `normalize::track_key`.
    pub key: String,
    pub artist: String,
    pub title: String,
    pub mix: Option<String>,
    pub duration_s: Option<f64>,
    pub artwork_url: Option<String>,
    /// track | set | release (see `normalize`).
    pub kind: String,
    pub status: TrackStatus,
    pub search_override: Option<String>,
    pub local_path: Option<String>,
    pub force_download: bool,
    pub error: Option<String>,
    pub file_format: Option<String>,
    pub file_bitrate: Option<i64>,
    pub file_bit_depth: Option<i64>,
    pub file_sample_rate: Option<i64>,
    pub file_size: Option<i64>,
    pub file_duration_s: Option<f64>,
    pub soulseek_user: Option<String>,
    pub soulseek_path: Option<String>,
    pub imported_at: Option<NaiveDateTime>,
    /// How the file sounds: "good", "transparent" (a fake you can't hear) or
    /// "audible" (see `quality::Grade`); `None` until checked.
    pub quality_grade: Option<String>,
    /// The hunt for a better version: "upgrading", "recheck" or "exhausted".
    pub quality_search: Option<String>,
    /// You said to put it on sticks even though it sounds bad.
    pub quality_accepted: bool,
    pub attempts: i64,
    pub next_attempt_at: Option<NaiveDateTime>,
    pub created_at: NaiveDateTime,
    pub updated_at: NaiveDateTime,
}

impl Track {
    /// The file sounds bad and no better one has been found (yet): it stays off
    /// USB sticks unless accepted.
    pub fn flagged(&self) -> bool {
        self.quality_grade.as_deref() == Some("audible")
            && !matches!(self.quality_search.as_deref(), Some("upgrading" | "recheck"))
    }

    /// Looking for a better version right now.
    pub fn upgrading(&self) -> bool {
        matches!(self.quality_search.as_deref(), Some("upgrading" | "recheck"))
    }

    /// Kept off USB sticks: it sounds bad and you haven't accepted it.
    pub fn held_back(&self) -> bool {
        self.quality_grade.as_deref() == Some("audible") && !self.quality_accepted
    }

    /// "Title (Mix)", the way DJs write it.
    pub fn full_title(&self) -> String {
        match &self.mix {
            Some(mix) => format!("{} ({mix})", self.title),
            None => self.title.clone(),
        }
    }

    /// e.g. "FLAC 16/44.1" or "MP3 320"; empty when there is no file.
    pub fn quality(&self) -> String {
        let Some(format) = &self.file_format else {
            return String::new();
        };
        let format = format.to_uppercase();
        match (self.file_bit_depth, self.file_sample_rate, self.file_bitrate) {
            (Some(bits), Some(rate), _) => format!("{format} {bits}/{}", rate as f64 / 1000.0),
            (_, _, Some(kbps)) => format!("{format} {kbps}"),
            _ => format,
        }
    }
}
