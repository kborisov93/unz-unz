//! Pictures built into the program: the logo, and icons. GPUI Kit embeds about
//! 100 icons for its own components; the few extra Lucide icons we use are
//! listed here, so only those are built in.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        ListMusic,
        Music,
        Library,
        Rss,
        Download,
        AudioLines,
        X,
        House,
        RefreshCw,
        Usb,
        ArrowLeft,
        ExternalLink,
        FolderOpen,
        Ban,
        Play,
        Pause,
        ChevronDown,
        ChevronRight,
        Settings,
        Plus,
        Trash,
        Search,
        LayoutDashboard,
        Inbox,
        Save,
        KeyRound,
        CirclePause,
        Maximize2,
        Minimize2,
        Columns3,
        TriangleAlert,
        Check,
        Tag,
        ChevronUp,
        Disc3,
        List,
        AudioWaveform,
        Sparkles,
        ThumbsUp,
        ThumbsDown,
        CircleCheck,
        Image,
        Volume1,
        Volume2,
        VolumeX,
        ListPlus,
        ListStart,
        GripVertical,
        ArrowUp,
        ArrowDown,
        ArrowUpDown,
        Pencil,
        Hourglass
    ]
);

/// The logo: Chili's nose. `include_bytes!` copies the file into the program when it's
/// compiled, so the app needs no files next to it. Made from a photo by a script; see
/// `assets/README.md`.
pub const LOGO: &str = "logo.png";
const LOGO_BYTES: &[u8] = include_bytes!("../assets/logo.png");

/// Our pictures first, then GPUI Kit's own.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(LOGO_BYTES)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
