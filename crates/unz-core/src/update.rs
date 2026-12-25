//! Updates from the GitHub releases.
//!
//! The downloads from the Releases page update themselves (they're built with
//! `UNZ_RELEASE_BUILD` set, see `scripts/windows-release.sh` and
//! `scripts/macos-release.sh`): the app asks GitHub for the latest release,
//! downloads the zip for its system, checks it against the published SHA-256,
//! and swaps itself out. A running program can't be overwritten, but it can be
//! renamed: on Windows `unz-unz.exe` becomes `unz-unz.old.exe` and the new one
//! takes its name; on a Mac the whole `unz-unz.app` is swapped the same way. The
//! next start runs the new one and deletes the old.
//!
//! Builds from source only say that a new version is out: replacing a program
//! someone built themselves would be wrong.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use sha2::{Digest as _, Sha256};

use crate::tagging::online::USER_AGENT;

/// Where releases are published.
pub const REPO: &str = "kborisov93/unz-unz";
/// This program's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The programs in the zip that replace their namesakes next to this one.
const PROGRAMS: [&str; 2] = ["unz-unz.exe", "unz.exe"];

/// True for the downloads from the Releases page, which can replace themselves.
pub fn self_updating() -> bool {
    option_env!("UNZ_RELEASE_BUILD").is_some() && (cfg!(windows) || cfg!(target_os = "macos"))
}

/// The release file for this system.
pub fn download_name(version: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("unz-unz-{version}-macos.zip")
    } else {
        format!("unz-unz-{version}-windows-x64.zip")
    }
}

/// The `.app` folder a Mac program runs from, if it does.
pub fn app_bundle(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
}

/// A published release newer than this program.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    /// The release's page, for its notes.
    pub page: String,
    /// What changed, as Markdown.
    pub notes: String,
    /// The zip for this system and its checksum file, when the release has them.
    pub zip: Option<String>,
    pub sha256: Option<String>,
}

/// "1.2.10" as numbers, so that 1.2.10 comes after 1.2.9. A leading "v" is fine.
fn numbers(version: &str) -> Vec<u64> {
    version
        .trim_start_matches('v')
        .split(['.', '-', '+'])
        .map_while(|part| part.parse().ok())
        .collect()
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    numbers(candidate) > numbers(current)
}

/// Reads GitHub's answer about the latest release; `None` if it isn't newer.
fn parse(json: &serde_json::Value, current: &str) -> Option<Release> {
    parse_named(json, current, download_name)
}

fn parse_named(json: &serde_json::Value, current: &str, name: fn(&str) -> String) -> Option<Release> {
    let tag = json["tag_name"].as_str()?;
    if !is_newer(tag, current) {
        return None;
    }
    let version = tag.trim_start_matches('v').to_owned();
    let asset = |name: &str| {
        json["assets"].as_array()?.iter().find_map(|a| {
            (a["name"].as_str()? == name).then(|| a["browser_download_url"].as_str().map(str::to_owned))?
        })
    };
    let zip_name = name(&version);
    Some(Release {
        page: json["html_url"].as_str().unwrap_or_default().to_owned(),
        notes: json["body"].as_str().unwrap_or_default().trim().to_owned(),
        zip: asset(&zip_name),
        sha256: asset(&format!("{zip_name}.sha256")),
        version,
    })
}

fn agent(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(seconds)))
        .user_agent(USER_AGENT)
        .build()
        .into()
}

/// Asks GitHub for the latest published release (drafts don't count).
pub fn check() -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut answer = match agent(30)
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(answer) => answer,
        Err(ureq::Error::StatusCode(404)) => return Ok(None), // nothing published yet
        Err(e) => return Err(e).context("asking GitHub for the latest version"),
    };
    let json: serde_json::Value = answer.body_mut().read_json()?;
    Ok(parse(&json, VERSION))
}

/// Downloads the release's zip, checks it, and puts it in place of this
/// program (`exe`; on a Mac, the `.app` it's in). Takes effect at the next start.
pub fn install(release: &Release, exe: &Path) -> Result<()> {
    let (Some(zip_url), Some(sha_url)) = (&release.zip, &release.sha256) else {
        bail!("version {} has no download for this system", release.version);
    };
    let agent = agent(900);
    let mut sha_text = String::new();
    agent
        .get(sha_url)
        .call()?
        .body_mut()
        .with_config()
        .limit(4096)
        .reader()
        .read_to_string(&mut sha_text)?;
    let mut zip = Vec::new();
    agent
        .get(zip_url)
        .call()
        .context("downloading the update")?
        .body_mut()
        .with_config()
        .limit(500 << 20)
        .reader()
        .read_to_end(&mut zip)?;
    match app_bundle(exe) {
        Some(app) => replace_app(&zip, &sha_text, &app),
        None => replace(&zip, &sha_text, exe.parent().context("where this program is")?),
    }
}

/// Refuses a download whose checksum doesn't match the published one.
fn verify(zip: &[u8], sha_text: &str) -> Result<()> {
    let expected = sha_text.split_whitespace().next().unwrap_or_default().to_lowercase();
    if expected != format!("{:x}", Sha256::digest(zip)) {
        bail!("the download is damaged (its checksum doesn't match); nothing was changed");
    }
    Ok(())
}

/// The Mac way: unpacks the zip's `.app` beside the current one, moves the
/// current one aside (`unz-unz.old.app`, allowed while it runs) and puts the new
/// one in its place.
pub fn replace_app(zip: &[u8], sha_text: &str, app: &Path) -> Result<()> {
    verify(zip, sha_text)?;
    let parent = app.parent().context("where the app is")?;
    let staging = parent.join(".unz-unz-update");
    let _ = std::fs::remove_dir_all(&staging);
    zip::ZipArchive::new(std::io::Cursor::new(zip))?
        .extract(&staging)
        .with_context(|| format!("unpacking into {}", staging.display()))?;
    let new = std::fs::read_dir(&staging)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .context("the download has no app in it")?;
    let old = old_app(app);
    let _ = std::fs::remove_dir_all(&old);
    std::fs::rename(app, &old).with_context(|| format!("moving {} aside", app.display()))?;
    if let Err(e) = std::fs::rename(&new, app) {
        let _ = std::fs::rename(&old, app); // put it back
        return Err(e).with_context(|| format!("putting the new {} in place", app.display()));
    }
    let _ = std::fs::remove_dir_all(&staging);
    Ok(())
}

fn old_app(app: &Path) -> PathBuf {
    app.with_file_name("unz-unz.old.app")
}

/// Checks `zip` against the checksum file's text ("<hex>  <name>") and swaps the
/// programs in `dir`: each current one is renamed `<name>.old.exe` (allowed while
/// it runs) and the new one takes its place.
pub fn replace(zip: &[u8], sha_text: &str, dir: &Path) -> Result<()> {
    verify(zip, sha_text)?;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip))?;
    // first unpack everything beside the current programs, so a failure leaves them alone
    let mut staged = Vec::new();
    for program in PROGRAMS {
        let Some(index) = (0..archive.len()).find(|&i| {
            archive.by_index(i).is_ok_and(|f| {
                f.name()
                    .is_ok_and(|name| Path::new(name.as_ref()).file_name().is_some_and(|n| n == program))
            })
        }) else {
            continue;
        };
        let mut entry = archive.by_index(index)?;
        let new = dir.join(format!("{program}.new"));
        let mut file = std::fs::File::create(&new).with_context(|| format!("writing {}", new.display()))?;
        std::io::copy(&mut entry, &mut file)?;
        file.flush()?;
        staged.push((new, dir.join(program)));
    }
    if staged.is_empty() {
        bail!("the download has no programs in it");
    }
    // all or nothing: the app and the command line must be the same version
    let mut swapped: Vec<(&PathBuf, Option<PathBuf>)> = Vec::new();
    for (new, current) in &staged {
        if let Err(e) = swap(new, current, &mut swapped) {
            for (current, old) in swapped.iter().rev() {
                let _ = std::fs::remove_file(current);
                if let Some(old) = old {
                    let _ = std::fs::rename(old, current);
                }
            }
            for (new, _) in &staged {
                let _ = std::fs::remove_file(new);
            }
            return Err(e.context("nothing was changed"));
        }
    }
    Ok(())
}

/// Moves `current` aside and puts `new` in its place; `swapped` gets what to undo.
fn swap<'a>(new: &Path, current: &'a PathBuf, swapped: &mut Vec<(&'a PathBuf, Option<PathBuf>)>) -> Result<()> {
    let mut old = None;
    if current.exists() {
        let aside = free_old_name(current)?;
        std::fs::rename(current, &aside).with_context(|| format!("moving {} aside", current.display()))?;
        old = Some(aside);
    }
    swapped.push((current, old));
    std::fs::rename(new, current).with_context(|| format!("putting {} in place", current.display()))
}

/// What a program moved aside is called: `unz.old.exe`, then `unz.old2.exe`...
fn old_name(program: &Path, n: usize) -> PathBuf {
    program.with_extension(if n == 1 {
        "old.exe".to_owned()
    } else {
        format!("old{n}.exe")
    })
}

const OLD_NAMES: std::ops::RangeInclusive<usize> = 1..=9;

/// The first of those names that's free, or can be made free. One can't while that
/// old program still runs: an assistant keeps `unz mcp` open for days.
fn free_old_name(program: &Path) -> Result<PathBuf> {
    OLD_NAMES
        .map(|n| old_name(program, n))
        .find(|old| {
            let _ = std::fs::remove_file(old);
            !old.exists()
        })
        .with_context(|| format!("too many old versions of {} are still running", program.display()))
}

/// Deletes what an update moved aside (at startup, once it has stopped).
pub fn tidy(exe: &Path) {
    if let Some(app) = app_bundle(exe) {
        let _ = std::fs::remove_dir_all(old_app(&app));
    } else if let Some(dir) = exe.parent() {
        for program in PROGRAMS {
            for n in OLD_NAMES {
                let _ = std::fs::remove_file(old_name(&dir.join(program), n));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_versions_as_numbers() {
        assert!(is_newer("v0.1.10", "0.1.9"));
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }

    #[test]
    fn finds_the_windows_download_of_a_newer_release() {
        let answer = json!({
            "tag_name": "v0.2.0",
            "html_url": "https://example.org/releases/v0.2.0",
            "body": "### New\n- A thing\n",
            "assets": [
                {"name": "unz-unz-0.2.0-windows-x64.zip", "browser_download_url": "https://example.org/z"},
                {"name": "unz-unz-0.2.0-windows-x64.zip.sha256", "browser_download_url": "https://example.org/s"},
            ],
        });
        let windows = |v: &str| format!("unz-unz-{v}-windows-x64.zip");
        let release = parse_named(&answer, "0.1.0", windows).unwrap();
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.notes, "### New\n- A thing");
        assert_eq!(release.zip.as_deref(), Some("https://example.org/z"));
        assert_eq!(release.sha256.as_deref(), Some("https://example.org/s"));
        assert_eq!(parse_named(&answer, "0.2.0", windows), None);
    }

    fn zip_with(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in files {
            writer
                // as `ditto` packs a Mac app: the programs executable
                .start_file(*name, zip::write::SimpleFileOptions::default().unix_permissions(0o755))
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn swaps_the_programs_and_keeps_the_old_ones_aside() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("unz-unz.exe"), "old app")?;
        std::fs::write(dir.path().join("unz.exe"), "old cli")?;
        let zip = zip_with(&[
            ("unz-unz-0.2.0-windows-x64/unz-unz.exe", b"new app"),
            ("x/unz.exe", b"new cli"),
        ]);
        let sha = format!("{:x}  unz-unz-0.2.0-windows-x64.zip\n", Sha256::digest(&zip));
        replace(&zip, &sha, dir.path())?;
        assert_eq!(std::fs::read_to_string(dir.path().join("unz-unz.exe"))?, "new app");
        assert_eq!(std::fs::read_to_string(dir.path().join("unz.exe"))?, "new cli");
        assert_eq!(std::fs::read_to_string(dir.path().join("unz-unz.old.exe"))?, "old app");
        tidy(&dir.path().join("unz-unz.exe"));
        assert!(!dir.path().join("unz-unz.old.exe").exists());
        Ok(())
    }

    #[test]
    fn swaps_a_mac_app() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let app = dir.path().join("unz-unz.app");
        std::fs::create_dir_all(app.join("Contents/MacOS"))?;
        std::fs::write(app.join("Contents/MacOS/unz-unz"), "old")?;
        let zip = zip_with(&[
            ("unz-unz.app/Contents/MacOS/unz-unz", b"new"),
            ("unz-unz.app/Contents/Info.plist", b"x"),
        ]);
        let sha = format!("{:x}  unz-unz-0.2.0-macos.zip", Sha256::digest(&zip));
        let exe = app.join("Contents/MacOS/unz-unz");
        assert_eq!(app_bundle(&exe).as_deref(), Some(app.as_path()));
        replace_app(&zip, &sha, &app)?;
        assert_eq!(std::fs::read_to_string(&exe)?, "new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&exe)?.permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "the new program must stay executable: {mode:o}");
        }
        assert!(dir.path().join("unz-unz.old.app/Contents/MacOS/unz-unz").exists());
        assert!(!dir.path().join(".unz-unz-update").exists());
        tidy(&exe);
        assert!(!dir.path().join("unz-unz.old.app").exists());
        Ok(())
    }

    #[test]
    fn a_damaged_download_changes_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("unz-unz.exe"), "old app")?;
        let zip = zip_with(&[("unz-unz.exe", b"new app")]);
        let wrong = format!("{:x}  x.zip", Sha256::digest(b"something else"));
        assert!(replace(&zip, &wrong, dir.path()).is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join("unz-unz.exe"))?, "old app");
        Ok(())
    }

    #[test]
    fn an_old_program_still_running_does_not_split_the_versions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        for name in PROGRAMS {
            std::fs::write(dir.path().join(name), "v1")?;
        }
        let zip = zip_with(&[("unz-unz.exe", b"v2"), ("unz.exe", b"v2")]);
        let sha = format!("{:x}  x.zip", Sha256::digest(&zip));
        // a folder can't be deleted like a file either, as a running program on Windows
        let running = |n: usize| {
            let old = old_name(&dir.path().join("unz.exe"), n);
            std::fs::create_dir_all(old).unwrap();
        };
        running(1);
        replace(&zip, &sha, dir.path())?;
        assert_eq!((read("unz-unz.exe"), read("unz.exe")), ("v2".into(), "v2".into()));
        assert_eq!(read("unz.old2.exe"), "v1");

        // no name left at all: both stay as they are
        std::fs::remove_file(dir.path().join("unz.old2.exe"))?;
        OLD_NAMES.for_each(running);
        for name in PROGRAMS {
            std::fs::write(dir.path().join(name), "v1")?;
        }
        assert!(replace(&zip, &sha, dir.path()).is_err());
        assert_eq!((read("unz-unz.exe"), read("unz.exe")), ("v1".into(), "v1".into()));
        assert!(!dir.path().join("unz-unz.exe.new").exists());
        Ok(())
    }
}
