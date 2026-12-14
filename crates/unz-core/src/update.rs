//! Updates from the GitHub releases.
//!
//! The Windows zip from the Releases page updates itself (it's built with
//! `UNZ_RELEASE_BUILD` set, see `scripts/windows-release.sh`): the app asks GitHub
//! for the latest release, downloads its zip, checks it against the published
//! SHA-256, and swaps the programs. A running program can't be overwritten on
//! Windows, but it can be renamed: `unz-unz.exe` becomes `unz-unz.old.exe` and the
//! new one takes its name. The next start runs it and deletes the old one.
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

/// True for the Windows zip from the Releases page, which can replace itself.
pub fn self_updating() -> bool {
    option_env!("UNZ_RELEASE_BUILD").is_some() && cfg!(windows)
}

/// A published release newer than this program.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    /// The release's page, for its notes.
    pub page: String,
    /// The Windows zip and its checksum file, when the release has them.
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
    let zip_name = format!("unz-unz-{version}-windows-x64.zip");
    Some(Release {
        page: json["html_url"].as_str().unwrap_or_default().to_owned(),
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

/// Downloads the release's zip, checks it, and puts its programs in place of
/// those in `dir`. Takes effect at the next start.
pub fn install(release: &Release, dir: &Path) -> Result<()> {
    let (Some(zip_url), Some(sha_url)) = (&release.zip, &release.sha256) else {
        bail!("version {} has no Windows download", release.version);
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
    replace(&zip, &sha_text, dir)
}

/// Checks `zip` against the checksum file's text ("<hex>  <name>") and swaps the
/// programs in `dir`: each current one is renamed `<name>.old.exe` (allowed while
/// it runs) and the new one takes its place.
pub fn replace(zip: &[u8], sha_text: &str, dir: &Path) -> Result<()> {
    let expected = sha_text.split_whitespace().next().unwrap_or_default().to_lowercase();
    let actual = format!("{:x}", Sha256::digest(zip));
    if expected != actual {
        bail!("the download is damaged (its checksum doesn't match); nothing was changed");
    }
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
    for (new, current) in staged {
        if current.exists() {
            let old = old_name(&current);
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&current, &old).with_context(|| format!("moving {} aside", current.display()))?;
        }
        std::fs::rename(&new, &current).with_context(|| format!("putting {} in place", current.display()))?;
    }
    Ok(())
}

fn old_name(program: &Path) -> PathBuf {
    program.with_extension("old.exe")
}

/// Deletes the programs an update moved aside (at startup, once they've stopped).
pub fn tidy(dir: &Path) {
    for program in PROGRAMS {
        let _ = std::fs::remove_file(old_name(&dir.join(program)));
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
            "assets": [
                {"name": "unz-unz-0.2.0-windows-x64.zip", "browser_download_url": "https://example.org/z"},
                {"name": "unz-unz-0.2.0-windows-x64.zip.sha256", "browser_download_url": "https://example.org/s"},
            ],
        });
        let release = parse(&answer, "0.1.0").unwrap();
        assert_eq!(release.version, "0.2.0");
        assert_eq!(release.zip.as_deref(), Some("https://example.org/z"));
        assert_eq!(release.sha256.as_deref(), Some("https://example.org/s"));
        assert_eq!(parse(&answer, "0.2.0"), None);
    }

    fn zip_with(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in files {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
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
        tidy(dir.path());
        assert!(!dir.path().join("unz-unz.old.exe").exists());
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
}
