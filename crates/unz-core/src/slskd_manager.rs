//! Runs slskd ourselves, so neither Docker nor a config file is needed.
//!
//! In "auto" mode an slskd already answering at `[slskd] url` (e.g. the Docker one)
//! is used as is. Otherwise the official slskd release for this computer is
//! downloaded once into `data/slskd-bin/` and started in the background, bound to
//! localhost, with the Soulseek account from the settings.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::config::{self, Settings, SlskdMode};
use crate::db::Database;

const RELEASES: &str = "https://github.com/slskd/slskd/releases/download";
const BIN_ROOT: &str = "data/slskd-bin";
const START_TIMEOUT_S: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Checking,
    /// Someone else's slskd (e.g. Docker) answers; we use it as it is.
    External,
    /// The Soulseek account isn't set yet.
    NeedsSetup,
    Downloading,
    Starting,
    Running,
    Stopped,
    Error,
}

/// What the app shows about slskd.
#[derive(Debug, Clone)]
pub struct ManagerState {
    pub status: Status,
    pub message: String,
    /// e.g. running, but the Soulseek login failed
    pub warning: String,
    /// 0-1 while downloading slskd
    pub progress: f64,
}

impl ManagerState {
    pub fn ready(&self) -> bool {
        matches!(self.status, Status::External | Status::Running)
    }
}

/// The slskd release zip for this OS and CPU, e.g. `slskd-0.26.2-win-x64.zip`.
pub fn asset_name(version: &str, os: &str, arch: &str) -> Result<String> {
    let os_name = match os {
        "windows" => "win",
        "macos" => "osx",
        "linux" => "linux",
        _ => bail!("no slskd build for {os} {arch}; run slskd yourself (see README)"),
    };
    let arch_name = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "arm" => "arm",
        _ => bail!("no slskd build for {os} {arch}; run slskd yourself (see README)"),
    };
    Ok(format!("slskd-{version}-{os_name}-{arch_name}.zip"))
}

fn executable(bin_dir: &Path) -> PathBuf {
    bin_dir.join(if cfg!(windows) { "slskd.exe" } else { "slskd" })
}

fn http_port(url: &str) -> u16 {
    // "http://localhost:5030/..." -> 5030
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .and_then(|host| host.rsplit_once(':'))
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or(5030)
}

/// slskd's configuration as environment variables (nothing is written to its config file).
pub fn process_env(s: &Settings) -> HashMap<&'static str, String> {
    let absolute = |p: &Path| {
        std::path::absolute(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .display()
            .to_string()
    };
    // slskd takes a list as items separated by ";"
    let shared: Vec<String> = s.shared_dirs().iter().map(|d| absolute(d)).collect();
    HashMap::from([
        ("SLSKD_HTTP_IP_ADDRESS", "127.0.0.1".into()), // only this computer can reach the web UI / API
        ("SLSKD_HTTP_PORT", http_port(&s.slskd.url).to_string()),
        ("SLSKD_NO_HTTPS", "true".into()),
        // the main key (administrator), accepted only from this computer
        (
            "SLSKD_API_KEY",
            format!("cidr=127.0.0.1/32,::1/128;{}", s.slskd.api_key),
        ),
        ("SLSKD_USERNAME", "slskd".into()),
        ("SLSKD_PASSWORD", s.slskd.web_password.clone()),
        ("SLSKD_SLSK_USERNAME", s.soulseek.username.clone()),
        ("SLSKD_SLSK_PASSWORD", s.soulseek.password.clone()),
        ("SLSKD_SLSK_LISTEN_PORT", s.slskd.listen_port.to_string()),
        ("SLSKD_SHARED_DIR", shared.join(";")),
        // slskd scans the shared folders when it starts; the worker asks for a
        // rescan when tracks arrive. This also rescans every 6 hours, for files
        // put into the folders some other way.
        ("SLSKD_SHARE_CACHE_RETENTION", "360".into()),
        ("SLSKD_DOWNLOADS_DIR", absolute(&s.slskd.downloads_dir)),
        ("SLSKD_NO_LOGO", "true".into()),
        ("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1".into()), // Linux without libicu
    ])
}

#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    Ok,
    /// Some slskd is there but rejects the key.
    Unauthorized,
    Down,
}

/// Is an slskd answering at `url`, and does it accept `api_key`? Also returns its
/// `/application` answer when it does.
pub fn probe(url: &str, api_key: &str) -> (Probe, Option<Value>) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(3)))
        .http_status_as_error(false)
        .build()
        .into();
    let key = if api_key.is_empty() { "-" } else { api_key };
    let answer = agent
        .get(format!("{}/api/v0/application", url.trim_end_matches('/')))
        .header("X-API-Key", key)
        .call();
    match answer {
        Ok(mut r) if r.status() == 200 => (Probe::Ok, r.body_mut().read_json().ok()),
        Ok(r) if matches!(r.status().as_u16(), 401 | 403) => (Probe::Unauthorized, None),
        _ => (Probe::Down, None),
    }
}

/// A random text for passwords and keys: 32 hex digits from the system's secure random source.
fn random_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Owns the slskd process when unz-unz runs it. Shared between the thread that
/// starts slskd and the window that shows its state.
pub struct SlskdManager {
    db: Database,
    base: Settings,
    state: Mutex<ManagerState>,
    child: Mutex<Option<Child>>,
}

impl SlskdManager {
    pub fn new(db: Database, base: Settings) -> Arc<SlskdManager> {
        Arc::new(SlskdManager {
            db,
            base,
            state: Mutex::new(ManagerState {
                status: Status::Checking,
                message: String::new(),
                warning: String::new(),
                progress: 0.0,
            }),
            child: Mutex::new(None),
        })
    }

    pub fn state(&self) -> ManagerState {
        self.state.lock().unwrap().clone()
    }

    pub fn ready(&self) -> bool {
        self.state().ready()
    }

    fn settings(&self) -> Result<Settings> {
        self.base.with_overrides(&self.db.connect()?)
    }

    fn set(&self, status: Status, message: impl Into<String>) {
        let message = message.into();
        if !message.is_empty() {
            if status == Status::Error {
                log::warn!("slskd: {message}");
            } else {
                log::info!("slskd: {message}");
            }
        }
        let mut state = self.state.lock().unwrap();
        state.status = status;
        state.message = message;
    }

    /// Called once at startup (on a background thread: it may download slskd first):
    /// use a running slskd, or start our own.
    pub fn run(&self) {
        if let Err(e) = self.run_inner() {
            self.set(Status::Error, format!("{e:#}"));
        }
    }

    fn run_inner(&self) -> Result<()> {
        let s = self.settings()?;
        if s.slskd.mode != SlskdMode::Managed {
            match probe(&s.slskd.url, &s.slskd.api_key).0 {
                Probe::Ok => {
                    self.set(Status::External, format!("using the slskd at {}", s.slskd.url));
                    return Ok(());
                }
                Probe::Unauthorized => bail!("an slskd at {} rejects unz's API key ([slskd] api_key)", s.slskd.url),
                Probe::Down if s.slskd.mode == SlskdMode::External => {
                    bail!("no slskd at {}; start it, or set [slskd] mode = \"auto\"", s.slskd.url)
                }
                Probe::Down => {}
            }
        }
        self.start()
    }

    /// Starts our own slskd (downloading it first if needed) and waits until it answers.
    pub fn start(&self) -> Result<()> {
        let mut child = self.child.lock().unwrap();
        if let Some(c) = child.as_mut()
            && c.try_wait()?.is_none()
        {
            return Ok(()); // already running
        }
        let s = self.settings()?;
        if s.soulseek.username.is_empty() || s.soulseek.password.is_empty() {
            self.set(Status::NeedsSetup, "enter your Soulseek account in the settings");
            return Ok(());
        }
        let s = self.ensure_secrets(s)?;
        let exe = self.ensure_binary(&s.slskd.version)?;
        *child = Some(self.spawn(&exe, &s)?);
        drop(child); // wait_ready checks the child itself
        self.wait_ready(&s)
    }

    /// Stops our slskd, if we started one.
    pub fn stop(&self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
            if self.state().status != Status::External {
                self.set(Status::Stopped, "");
            }
        }
    }

    /// After the Soulseek account or the library folder changed. Leaves an external slskd alone.
    pub fn restart(&self) -> Result<()> {
        if self.state().status == Status::External {
            return Ok(());
        }
        self.stop();
        self.start()
    }

    fn ensure_secrets(&self, s: Settings) -> Result<Settings> {
        let conn = self.db.connect()?;
        let mut changed = false;
        if s.slskd.api_key.is_empty() {
            config::save(&conn, "slskd.api_key", random_token().into())?;
            changed = true;
        }
        if s.slskd.web_password.is_empty() {
            config::save(&conn, "slskd.web_password", random_token()[..16].into())?;
            changed = true;
        }
        if changed { self.settings() } else { Ok(s) }
    }

    fn ensure_binary(&self, version: &str) -> Result<PathBuf> {
        let name = asset_name(version, std::env::consts::OS, std::env::consts::ARCH)?;
        let root = Path::new(BIN_ROOT);
        let bin_dir = root.join(name.trim_end_matches(".zip"));
        let exe = executable(&bin_dir);
        if exe.is_file() {
            return Ok(exe);
        }
        self.set(
            Status::Downloading,
            format!("downloading the Soulseek client ({name}, about 55 MB; only once)"),
        );
        fs::create_dir_all(root)?;
        let part = root.join(format!("{name}.part"));
        self.download(&format!("{RELEASES}/{version}/{name}"), &part)
            .with_context(|| format!("could not download {name}"))?;

        // unpack next to the final folder, then rename: a half-unpacked slskd is never used
        let tmp = root.join(format!("{name}.tmp"));
        let _ = fs::remove_dir_all(&tmp);
        let unpacked = File::open(&part)
            .map_err(anyhow::Error::from)
            .and_then(|f| Ok(zip::ZipArchive::new(f)?.extract(&tmp)?));
        let _ = fs::remove_file(&part);
        unpacked.with_context(|| format!("the downloaded {name} is damaged; it will be fetched again next start"))?;
        if !executable(&tmp).is_file() {
            let _ = fs::remove_dir_all(&tmp);
            bail!("{name} has no slskd program in it");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(executable(&tmp), fs::Permissions::from_mode(0o755))?;
        }
        let _ = fs::remove_dir_all(&bin_dir);
        fs::rename(&tmp, &bin_dir)?;
        self.state.lock().unwrap().progress = 1.0;
        Ok(exe)
    }

    /// Downloads `url` to `dest`, updating the progress shown in the app.
    fn download(&self, url: &str, dest: &Path) -> Result<()> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(120)))
            .build()
            .into();
        let mut answer = agent.get(url).call()?;
        let total: f64 = answer
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(0.0);
        let mut reader = answer.body_mut().with_config().limit(500 << 20).reader();
        let mut file = File::create(dest)?;
        let mut buffer = vec![0u8; 1 << 16];
        let mut done = 0.0;
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            file.write_all(&buffer[..n])?;
            done += n as f64;
            if total > 0.0 {
                self.state.lock().unwrap().progress = done / total;
            }
        }
        Ok(())
    }

    fn spawn(&self, exe: &Path, s: &Settings) -> Result<Child> {
        let app_dir = std::path::absolute(&s.slskd.app_dir)?;
        fs::create_dir_all(&app_dir)?;
        fs::create_dir_all(crate::library::expand_home(&s.library_dir.to_string_lossy()))?;
        let log_file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(app_dir.join("unz-managed.log"))?;
        let exe = std::path::absolute(exe)?;
        let child = crate::command(&exe)
            .arg("--app-dir")
            .arg(&app_dir)
            .current_dir(exe.parent().unwrap())
            .envs(process_env(s))
            .stdin(Stdio::null())
            .stdout(log_file.try_clone()?)
            .stderr(log_file)
            .spawn()
            .with_context(|| format!("starting {}", exe.display()))?;
        self.set(Status::Starting, "starting the Soulseek client");
        Ok(child)
    }

    fn exited(&self) -> bool {
        match self.child.lock().unwrap().as_mut() {
            Some(child) => child.try_wait().ok().flatten().is_some(),
            None => true,
        }
    }

    fn wait_ready(&self, s: &Settings) -> Result<()> {
        let log = Path::new(&s.slskd.app_dir).join("unz-managed.log");
        for _ in 0..START_TIMEOUT_S {
            if self.exited() {
                bail!("slskd stopped right away; see {}", log.display());
            }
            if probe(&s.slskd.url, &s.slskd.api_key).0 == Probe::Ok {
                self.set(Status::Running, "Soulseek client running");
                self.check_login(s);
                return Ok(());
            }
            thread::sleep(Duration::from_secs(1));
        }
        bail!("slskd did not start within {START_TIMEOUT_S}s; see {}", log.display())
    }

    /// Logging in takes a few seconds after the start; a wrong password shows up here.
    fn check_login(&self, s: &Settings) {
        self.state.lock().unwrap().warning.clear();
        let mut last_state = "?".to_string();
        for _ in 0..30 {
            if let (Probe::Ok, Some(app)) = probe(&s.slskd.url, &s.slskd.api_key) {
                if app["server"]["isLoggedIn"].as_bool() == Some(true) {
                    log::info!("slskd: logged in to Soulseek as {}", s.soulseek.username);
                    return;
                }
                if let Some(state) = app["server"]["state"].as_str() {
                    last_state = state.into();
                }
            }
            thread::sleep(Duration::from_secs(1));
        }
        let warning = format!(
            "the Soulseek client is running but could not log in as {} (state: {last_state}). \
             The name may be taken with another password: check the settings.",
            s.soulseek.username
        );
        log::warn!("slskd: {warning}");
        self.state.lock().unwrap().warning = warning;
    }
}

impl Drop for SlskdManager {
    /// Closing the app stops the slskd it started.
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_names() {
        assert_eq!(
            asset_name("0.26.2", "windows", "x86_64").unwrap(),
            "slskd-0.26.2-win-x64.zip"
        );
        assert_eq!(
            asset_name("0.26.2", "macos", "aarch64").unwrap(),
            "slskd-0.26.2-osx-arm64.zip"
        );
        assert_eq!(
            asset_name("0.26.2", "linux", "x86_64").unwrap(),
            "slskd-0.26.2-linux-x64.zip"
        );
        assert!(asset_name("0.26.2", "freebsd", "x86_64").is_err());
    }

    fn env_shared(s: &Settings) -> Vec<String> {
        let env = process_env(s);
        env["SLSKD_SHARED_DIR"]
            .split(';')
            .map(|d| d.replace('\\', "/"))
            .collect()
    }

    #[test]
    fn environment_for_slskd() {
        let mut s = Settings::default();
        s.slskd.url = "http://localhost:5031".into();
        s.slskd.api_key = "k".into();
        s.soulseek.username = "someone".into();
        let env = process_env(&s);
        assert_eq!(env["SLSKD_HTTP_PORT"], "5031");
        assert_eq!(env["SLSKD_HTTP_IP_ADDRESS"], "127.0.0.1");
        assert_eq!(env["SLSKD_API_KEY"], "cidr=127.0.0.1/32,::1/128;k");
        assert_eq!(env["SLSKD_SLSK_USERNAME"], "someone");
        assert!(Path::new(&env["SLSKD_DOWNLOADS_DIR"]).is_absolute());
        // the library is shared unless other folders are chosen
        s.library_dir = "/music/new".into();
        assert_eq!(env_shared(&s), ["/music/new"]);
        s.soulseek.shared_dirs = vec!["/music/new".into(), "/old/collection".into()];
        assert_eq!(env_shared(&s), ["/music/new", "/old/collection"]);
        assert_eq!(http_port("http://127.0.0.1"), 5030);
    }

    #[test]
    fn nothing_listening_is_down() {
        assert_eq!(probe("http://127.0.0.1:9", "k").0, Probe::Down);
    }
}
