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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::config::{self, Settings, SlskdMode};
use crate::db::Database;

const RELEASES: &str = "https://github.com/slskd/slskd/releases/download";
const BIN_ROOT: &str = "data/slskd-bin";
const START_TIMEOUT_S: u64 = 120;
/// How often a running slskd is looked at.
const CHECK_EVERY: Duration = Duration::from_secs(10);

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

/// The SHA-256 of each file of the slskd version the app uses (the default
/// `[slskd] version`), as published. Checked against the downloads, so a file
/// changed after this release of unz-unz never runs. Update with the version.
const KNOWN_SHA256: &[(&str, &str)] = &[
    (
        "slskd-0.26.2-win-x64.zip",
        "ffe186ecbedce15bf19b6a690c6213c669f34acc793ef53aa92390a5cd9c48f0",
    ),
    (
        "slskd-0.26.2-win-arm64.zip",
        "9ec6903048fa6484cbda1a428302b326be163a0d901eed17988507e53a39e9cc",
    ),
    (
        "slskd-0.26.2-osx-arm64.zip",
        "18d3ebf7760cd93296b61f640c87b383b41a142cd445a04a633d3b596313ef85",
    ),
    (
        "slskd-0.26.2-osx-x64.zip",
        "1df5c0cbe3b44dd6fae78f2461b5dd3353930a3c5b4128a8309d63b6bd435d95",
    ),
    (
        "slskd-0.26.2-linux-x64.zip",
        "53102e91e0123f62d17627d5e02a24d9dcd08a165e75182c0f1d76d087510f37",
    ),
    (
        "slskd-0.26.2-linux-arm64.zip",
        "b8acb302df08f7751f2068c779380dec136882adb5af82a081cd0ead8f028a51",
    ),
    (
        "slskd-0.26.2-linux-arm.zip",
        "3b15a089d8ed207f2d4ba334972becd8ac3594c7bcdfab200bcaee0a0fa6603d",
    ),
];

/// The SHA-256 a downloaded slskd file must have: the one built in for the
/// version we use, else (another `[slskd] version` was chosen) the one GitHub
/// lists for the file. That only shows the file arrived as it was uploaded.
fn expected_sha256(version: &str, name: &str) -> Result<String> {
    if let Some((_, sha)) = KNOWN_SHA256.iter().find(|(file, _)| *file == name) {
        return Ok((*sha).to_owned());
    }
    log::warn!("slskd: no checksum built in for {name}; using the one GitHub lists");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .user_agent(crate::tagging::online::USER_AGENT)
        .build()
        .into();
    let release: Value = agent
        .get(format!(
            "https://api.github.com/repos/slskd/slskd/releases/tags/{version}"
        ))
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("asking GitHub about slskd {version}"))?
        .body_mut()
        .read_json()?;
    release["assets"]
        .as_array()
        .and_then(|assets| assets.iter().find(|a| a["name"] == name))
        .and_then(|asset| asset["digest"].as_str()?.strip_prefix("sha256:"))
        .map(str::to_owned)
        .with_context(|| format!("GitHub lists no checksum for {name}, so it can't be checked"))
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

/// The slskd we started, and which program started it (the app or `unz run`),
/// noted in slskd's folder until it's stopped.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
struct Started {
    slskd: u32,
    owner: u32,
}

fn pid_file(s: &Settings) -> PathBuf {
    s.slskd.app_dir.join("unz-managed.pid")
}

/// Stops an slskd we started that outlived the program that started it (a
/// crash, or the app ended from the Task Manager). Left running, it would pass
/// for someone else's slskd: it accepts our key, so it would be used as it is,
/// and a new Soulseek password or new shared folders would never reach it.
///
/// An slskd whose program still runs (the app while `unz run` starts) is left
/// alone, and so is anything that isn't slskd (its process id was reused).
fn stop_leftover(s: &Settings) {
    let file = pid_file(s);
    let Some(started) = fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Started>(&b).ok())
    else {
        let _ = fs::remove_file(&file);
        return;
    };
    let mut system = sysinfo::System::new();
    let (slskd, owner) = (
        sysinfo::Pid::from_u32(started.slskd),
        sysinfo::Pid::from_u32(started.owner),
    );
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[slskd, owner]), true);
    if system.process(owner).is_some() {
        return; // its program is still running and stops it itself
    }
    if let Some(process) = system.process(slskd).filter(|p| is_slskd(p.name(), p.exe())) {
        log::info!(
            "slskd: stopping the one left running last time (process {})",
            started.slskd
        );
        if process.kill() {
            process.wait();
        }
    }
    let _ = fs::remove_file(&file);
}

/// Is this process one of the slskd programs we download?
fn is_slskd(name: &std::ffi::OsStr, exe: Option<&Path>) -> bool {
    let ours = || {
        let root = dunce::canonicalize(BIN_ROOT).ok()?;
        Some(dunce::canonicalize(exe?).ok()?.starts_with(root))
    };
    // the program file can be unknown (not allowed to look); the name then decides
    ours().unwrap_or_else(|| name.to_string_lossy().to_lowercase().starts_with("slskd"))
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
    /// Held while slskd is being started, which can take minutes (it may be
    /// downloaded first). Not `child`: stopping mustn't wait for that.
    starting: Mutex<()>,
    /// The program is ending: start nothing any more.
    closing: AtomicBool,
}

/// How slskd is doing, as seen by the thread that watches over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    Fine,
    /// Nothing to watch: no account yet, stopped on purpose, or just starting.
    Idle,
    /// Someone else's slskd doesn't answer (it may be restarting).
    Silent,
    /// Ours ended, or it couldn't be started.
    Down,
}

/// Decides when to start slskd again: right away the first time, then after 30 s,
/// 1 min, 2 min... up to half an hour, so one that can't start (or can't be
/// downloaded) isn't tried all the time. Ten good minutes forget the past.
#[derive(Debug, Default)]
struct Watch {
    silent: u32,
    tries: u32,
    next: Option<Instant>,
    well_since: Option<Instant>,
}

impl Watch {
    /// Looks someone else's slskd may miss before it counts as gone.
    const SILENT_LOOKS: u32 = 3;

    fn restart_due(&mut self, health: Health, now: Instant) -> bool {
        match health {
            Health::Idle => {
                self.silent = 0;
                return false;
            }
            Health::Fine => {
                (self.silent, self.next) = (0, None);
                let since = *self.well_since.get_or_insert(now);
                if now.duration_since(since) >= Duration::from_secs(600) {
                    self.tries = 0;
                }
                return false;
            }
            Health::Silent => {
                self.silent += 1;
                if self.silent < Self::SILENT_LOOKS {
                    return false;
                }
            }
            Health::Down => {}
        }
        self.well_since = None;
        let wait = match self.tries {
            0 => 0,
            n => (30u64 << (n - 1).min(6)).min(1800),
        };
        if now < *self.next.get_or_insert(now + Duration::from_secs(wait)) {
            return false;
        }
        self.tries += 1;
        (self.silent, self.next) = (0, None);
        true
    }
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
            starting: Mutex::new(()),
            closing: AtomicBool::new(false),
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

    /// Finds or starts slskd on a thread of its own (it may be downloaded first),
    /// and then watches over it: one that ends, stops answering or couldn't be
    /// started (no internet yet) is started again.
    pub fn watch(self: &Arc<Self>) {
        // a weak handle: the thread must not keep the manager (and slskd) alive
        let manager = Arc::downgrade(self);
        let watching = move || {
            if let Some(m) = manager.upgrade() {
                m.run();
            }
            let mut watch = Watch::default();
            loop {
                thread::sleep(CHECK_EVERY);
                let Some(m) = manager.upgrade().filter(|m| !m.closing()) else {
                    return;
                };
                if watch.restart_due(m.health(), Instant::now()) {
                    log::info!("slskd: starting it again");
                    m.run();
                }
            }
        };
        thread::Builder::new()
            .name("slskd-manager".into())
            .spawn(watching)
            .expect("starting the slskd thread");
    }

    fn health(&self) -> Health {
        let answers = || {
            self.settings()
                .is_ok_and(|s| probe(&s.slskd.url, &s.slskd.api_key).0 == Probe::Ok)
        };
        match self.state().status {
            Status::Running if self.child_running() => Health::Fine,
            Status::Running | Status::Error => Health::Down,
            Status::External if answers() => Health::Fine,
            Status::External => Health::Silent,
            // no account for our own, but someone else's came up (Docker takes a while)
            Status::NeedsSetup if self.base.slskd.mode != SlskdMode::Managed && answers() => Health::Down,
            _ => Health::Idle,
        }
    }

    fn closing(&self) -> bool {
        self.closing.load(Ordering::Relaxed)
    }

    /// Uses a running slskd, or starts our own.
    fn run(&self) {
        if let Err(e) = self.run_inner()
            && !self.closing()
        {
            self.set(Status::Error, format!("{e:#}"));
        }
    }

    fn run_inner(&self) -> Result<()> {
        let s = self.settings()?;
        if self.child_running() {
            // ours, from an earlier try: it may only have been slow
            if probe(&s.slskd.url, &s.slskd.api_key).0 == Probe::Ok {
                self.set(Status::Running, "Soulseek client running");
                return Ok(());
            }
            self.stop();
        }
        self.set(Status::Checking, "");
        stop_leftover(&s);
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
        let _starting = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        if self.child_running() {
            return Ok(());
        }
        let s = self.settings()?;
        if s.soulseek.username.is_empty() || s.soulseek.password.is_empty() {
            self.set(Status::NeedsSetup, "enter your Soulseek account in the settings");
            return Ok(());
        }
        let s = self.ensure_secrets(s)?;
        let exe = self.ensure_binary(&s.slskd.version)?;
        let s = self.settings()?; // again: they may have changed during the download
        {
            let mut child = self.child.lock().unwrap();
            if self.closing() {
                return Ok(());
            }
            *child = Some(self.spawn(&exe, &s)?);
        }
        self.wait_ready(&s)
    }

    /// Stops our slskd for good, because the program ends. Doesn't wait for one
    /// that's just being downloaded or started.
    pub fn shut_down(&self) {
        self.closing.store(true, Ordering::Relaxed);
        self.stop();
    }

    /// Stops our slskd, if we started one.
    pub fn stop(&self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(s) = self.settings() {
                let _ = fs::remove_file(pid_file(&s));
            }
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
        let started = self.start();
        if let Err(e) = &started
            && !self.closing()
        {
            self.set(Status::Error, format!("{e:#}")); // shown, and tried again later
        }
        started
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
        let checked = expected_sha256(version, &name).and_then(|sha| crate::check_download(&part, &sha));
        if let Err(e) = checked {
            let _ = fs::remove_file(&part);
            return Err(e.context(format!("{name} was not installed")));
        }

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
            if self.closing() {
                bail!("the program is closing");
            }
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
        let started = Started {
            slskd: child.id(),
            owner: std::process::id(),
        };
        if let Err(e) = fs::write(pid_file(s), serde_json::to_vec(&started)?) {
            log::warn!("slskd: could not note its process id: {e}");
        }
        self.set(Status::Starting, "starting the Soulseek client");
        Ok(child)
    }

    /// Is the slskd we started running?
    fn child_running(&self) -> bool {
        match self.child.lock().unwrap().as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn wait_ready(&self, s: &Settings) -> Result<()> {
        let log = Path::new(&s.slskd.app_dir).join("unz-managed.log");
        for _ in 0..START_TIMEOUT_S {
            if !self.child_running() {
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
            if !self.child_running() {
                return; // stopped meanwhile
            }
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

    #[test]
    fn every_download_of_the_default_version_has_a_checksum() {
        let version = Settings::default().slskd.version;
        for (os, arch) in [
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("linux", "arm"),
        ] {
            let name = asset_name(&version, os, arch).unwrap();
            assert!(
                KNOWN_SHA256.iter().any(|(file, sha)| *file == name && sha.len() == 64),
                "no checksum for {name}: update KNOWN_SHA256 with [slskd] version"
            );
        }
    }

    #[test]
    fn a_download_that_does_not_match_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.zip");
        fs::write(&file, b"hello").unwrap();
        // sha256("hello")
        let right = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        crate::check_download(&file, &right.to_uppercase()).unwrap();
        assert!(file.exists());
        assert!(crate::check_download(&file, &right.replace('2', "3")).is_err());
        assert!(!file.exists());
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

    /// A process that runs until it's stopped, called `name`. A link, not a copy:
    /// a program just written can't start while other tests start processes
    /// ("text file busy"), and the process is named after the link. The shell, not
    /// `sleep`: on some systems `sleep` is one program with many names, which ends
    /// at once under a name it doesn't know. It waits for input that never comes.
    #[cfg(unix)]
    fn long_running(dir: &Path, name: &str) -> Child {
        let program = dir.join(name);
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        let mut child = std::process::Command::new(&program)
            .args(["-c", "read -r _"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(still_running(&mut child), "the stand-in for slskd ended by itself");
        child
    }

    #[test]
    fn slskd_is_started_again_with_growing_pauses() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut w = Watch::default();
        assert!(!w.restart_due(Health::Fine, at(0)));
        // it ended: again at once, then after 30 s, then 60 s
        let due: Vec<u64> = (1..=20)
            .map(|i| i * 10)
            .filter(|&s| w.restart_due(Health::Down, at(s)))
            .collect();
        assert_eq!(due, [10, 50, 120]);
        // without internet for a day: every half hour, not more
        let tries = (21..=8640).filter(|i| w.restart_due(Health::Down, at(i * 10))).count();
        assert!((45..55).contains(&tries), "{tries}");
        // ten good minutes later it's at once again
        for i in 0..=60 {
            assert!(!w.restart_due(Health::Fine, at(90_000 + i * 10)));
        }
        assert!(w.restart_due(Health::Down, at(90_700)));
    }

    #[test]
    fn someone_elses_slskd_may_restart_in_peace() {
        let now = Instant::now();
        let mut w = Watch::default();
        assert!(!w.restart_due(Health::Silent, now));
        assert!(!w.restart_due(Health::Silent, now));
        assert!(!w.restart_due(Health::Fine, now)); // back
        assert!(!w.restart_due(Health::Silent, now));
        assert!(!w.restart_due(Health::Silent, now));
        assert!(w.restart_due(Health::Silent, now)); // really gone
        assert!(!w.restart_due(Health::Idle, now));
    }

    /// The id of a program that has already ended.
    #[cfg(unix)]
    fn ended() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        child.id()
    }

    #[cfg(unix)]
    fn note(s: &Settings, slskd: &Child, owner: u32) {
        let started = Started {
            slskd: slskd.id(),
            owner,
        };
        fs::write(pid_file(s), serde_json::to_vec(&started).unwrap()).unwrap();
    }

    #[cfg(unix)]
    fn still_running(child: &mut Child) -> bool {
        child.try_wait().unwrap().is_none()
    }

    #[test]
    #[cfg(unix)]
    fn an_slskd_left_running_by_a_crash_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.slskd.app_dir = dir.path().to_path_buf();
        let mut slskd = long_running(dir.path(), "slskd");
        note(&s, &slskd, ended());
        stop_leftover(&s);
        // stopped: it was killed, or already collected by the wait after the kill
        // (here it is this test's child; a real leftover isn't anyone's)
        const NO_CHILD: i32 = 10; // ECHILD
        match slskd.wait() {
            Ok(status) => assert!(!status.success(), "slskd should have been stopped"),
            Err(e) => assert_eq!(e.raw_os_error(), Some(NO_CHILD), "{e}"),
        }
        assert!(!pid_file(&s).exists());
    }

    #[test]
    #[cfg(unix)]
    fn an_slskd_whose_program_still_runs_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.slskd.app_dir = dir.path().to_path_buf();
        let mut slskd = long_running(dir.path(), "slskd");
        note(&s, &slskd, std::process::id()); // e.g. the app, while `unz run` starts
        stop_leftover(&s);
        assert!(still_running(&mut slskd));
        assert!(pid_file(&s).exists(), "it's still that program's to stop");
        slskd.kill().unwrap();
        slskd.wait().unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn a_reused_process_id_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.slskd.app_dir = dir.path().to_path_buf();
        let mut other = long_running(dir.path(), "something-else");
        note(&s, &other, ended());
        stop_leftover(&s);
        assert!(still_running(&mut other));
        assert!(!pid_file(&s).exists());
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn nothing_listening_is_down() {
        assert_eq!(probe("http://127.0.0.1:9", "k").0, Probe::Down);
    }
}
