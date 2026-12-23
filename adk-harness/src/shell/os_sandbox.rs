//! The OS-sandbox shell launcher (spec 3.1 §7.9, feature `sandbox`).
//!
//! `bash` under the OS sandbox runs `sh -c <script>` through
//! `adk_sandbox::sandbox::sandboxed_command` (spec 3.1 §10 S1) as the launcher of the
//! devtools `BashTool` (D1), which keeps its timeout ceiling, output cap, streaming,
//! `setsid`, empty standard input and process-group kill (D3). On Windows the
//! restricted-token enforcer starts the shell itself, through `WindowsEnforcer::spawn_contained`
//! and the launcher's `spawn_contained`, in a Job Object (spec 3.2 §10 W1, W5).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use adk_core::ToolContext;
use adk_devtools::{
    CommandLauncher, DEFAULT_BASH_READ_GLOBS, DEFAULT_ENV_ALLOWLIST, DEFAULT_EXCLUDE_GLOBS,
    DevToolError, Workspace,
};
use adk_sandbox::SandboxError;
use adk_sandbox::sandbox::{
    AccessMode, AllowedPath, NetworkSupport, SandboxEnforcer, SandboxPolicy, SandboxPolicyBuilder,
    WrappedCommand, sandboxed_command,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::IsolationStatus;
use super::protect::{GUARDED_NAMES, ProtectedPaths, SANDBOX_PROTECTED_PATHS};
use super::scan::{Unreadable, WorkspaceScan, uppermost};
use crate::approvals::startup::startup_programs;

/// Configuration of the OS-sandbox shell (spec 3.1 §7.9).
///
/// # Example
///
/// ```rust
/// use adk_harness::OsSandboxConfig;
///
/// let config = OsSandboxConfig::default();
/// assert!(!config.network);
/// assert!(config.allow_process_spawn);
/// assert!(config.read_toolchains);
/// ```
#[derive(Clone)]
pub struct OsSandboxConfig {
    /// Allow network access. `false`: adk-sandbox cannot filter domains.
    pub network: bool,
    /// Allow the sandboxed shell to fork. `true`: `sh -c` forks.
    pub allow_process_spawn: bool,
    /// Extra read-only paths.
    pub extra_read: Vec<PathBuf>,
    /// Extra read-write paths.
    pub extra_write: Vec<PathBuf>,
    /// Read-only access to the toolchains: the entries of `~/.cargo`, `~/.rustup`, pyenv and
    /// nvm their tools run from (never `credentials.toml`), the programs of a `PATH` directory
    /// under the home directory, and the other `PATH` directories.
    pub read_toolchains: bool,
    /// The enforcer; `None` uses `adk_sandbox::sandbox::get_enforcer()`.
    pub enforcer: Option<Arc<dyn SandboxEnforcer>>,
    /// The hosts sandboxed commands may reach, through one egress proxy per command
    /// (`Proxied` network access). It is narrowed by the run's egress policy, and the run's
    /// policy alone applies when this is `None`; with neither, `network` decides. See
    /// [`SandboxLauncher::egress_policy`].
    pub egress: Option<adk_core::egress::EgressPolicy>,
}

impl Default for OsSandboxConfig {
    fn default() -> Self {
        Self {
            network: false,
            allow_process_spawn: true,
            extra_read: Vec::new(),
            extra_write: Vec::new(),
            read_toolchains: true,
            enforcer: None,
            egress: None,
        }
    }
}

impl fmt::Debug for OsSandboxConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsSandboxConfig")
            .field("network", &self.network)
            .field("allow_process_spawn", &self.allow_process_spawn)
            .field("extra_read", &self.extra_read)
            .field("extra_write", &self.extra_write)
            .field("read_toolchains", &self.read_toolchains)
            .field("enforcer", &self.enforcer.as_ref().map(|enforcer| enforcer.name().to_string()))
            .field("egress", &self.egress.as_ref().map(ToString::to_string))
            .finish()
    }
}

/// The workspace access a sandboxed command gets (spec 3.1 §7.9).
///
/// # Example
///
/// ```rust
/// use adk_harness::SandboxAccess;
///
/// assert_eq!(serde_json::to_value(SandboxAccess::ReadOnly).unwrap(), "read_only");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAccess {
    /// The workspace root read-write, its protected paths read-only.
    ReadWrite,
    /// The workspace root read-only, for Plan and ReadOnly modes.
    ReadOnly,
}

/// The name of the macOS Seatbelt enforcer.
const SEATBELT: &str = "seatbelt";
/// The name of the Linux bubblewrap enforcer.
const BUBBLEWRAP: &str = "bubblewrap";

/// Environment variables never passed into the sandbox, whatever the workspace allowlist
/// says: agent sockets (spec 3.1 §9.2 I22).
const AGENT_SOCKETS: &[&str] = &["SSH_AUTH_SOCK", "SSH_AGENT_PID", "GPG_AGENT_INFO"];
/// Name fragments of credential variables never passed into the sandbox (I22).
const CREDENTIAL_MARKERS: &[&str] =
    &["TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "CREDENTIAL"];

/// Whether a variable may pass into the sandbox: not an agent socket, not named like a
/// credential (spec 3.1 §9.2 I22).
fn passes_into_sandbox(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    !AGENT_SOCKETS.contains(&upper.as_str())
        && !CREDENTIAL_MARKERS.iter().any(|marker| upper.contains(marker))
}

/// Builds sandboxed shell commands (spec 3.1 §7.9).
///
/// Each command is `sh -c <script>` under the configured enforcer (Seatbelt on macOS,
/// bubblewrap on Linux), started in the workspace root, with:
///
/// | | Read-write ([`SandboxAccess::ReadWrite`]) | Read-only ([`SandboxAccess::ReadOnly`]) |
/// |---|---|---|
/// | Workspace root | read-write; its existing protected paths read-only | read-only |
/// | Secret files the workspace excludes ([`Workspace::bash_may_read`]) | not readable, movable or removable (Seatbelt, bubblewrap) | not readable |
/// | Per-session scratch (`HOME`, `TMPDIR`) | read-write | read-write |
/// | Toolchains (`read_toolchains`) | read-only | read-only |
/// | Network | `network` (off by default) | `network` (off by default) |
///
/// The environment is the workspace's `bash` allowlist with `HOME` and `TMPDIR` set to the
/// scratch directory and no agent sockets or credential variables (spec 3.1 §9.2 I22).
/// With `read_toolchains`, `CARGO_HOME`, `RUSTUP_HOME`, `PYENV_ROOT` and `NVM_DIR` keep
/// pointing at the real toolchain directories, and on macOS `DEVELOPER_DIR`, `SDKROOT` and
/// the active developer directory's tool directories on `PATH` let compilers and `git` run
/// without the Xcode shims, which cannot run under Seatbelt.
///
/// # Example
///
/// ```rust,no_run
/// use std::sync::Arc;
///
/// use adk_devtools::{BashTool, Workspace};
/// use adk_harness::{IsolationStatus, OsSandboxConfig, SandboxLauncher};
///
/// let launcher = SandboxLauncher::new(OsSandboxConfig::default());
/// assert!(matches!(launcher.status(), IsolationStatus::OsSandbox { .. }));
/// let bash = BashTool::new(Workspace::new(".").allow_bash(true)).with_launcher(Arc::new(launcher));
/// # let _ = bash;
/// ```
#[derive(Clone)]
pub struct SandboxLauncher {
    config: OsSandboxConfig,
    enforcer: Result<Arc<dyn SandboxEnforcer>, String>,
    access: SandboxAccess,
    label: String,
    /// The Windows restricted-token enforcer, which starts each shell itself (spec 3.2 §10
    /// W5); never elsewhere.
    contained: bool,
    /// What the walk before each command remembers from the last one.
    scan: Arc<WorkspaceScan>,
    /// The directories the last command found kept whole ([`ProtectedPaths::whole`]).
    whole: Arc<std::sync::Mutex<Vec<(PathBuf, bool)>>>,
    /// The paths already granted to the restricted token, with whether read-write. A grant
    /// stays in the path's ACL, and granting again re-applies it to everything beneath.
    #[cfg(windows)]
    granted: Arc<std::sync::Mutex<std::collections::BTreeSet<(PathBuf, bool)>>>,
    /// The session scratch directories this launcher labelled Low, removed with its last clone.
    #[cfg(windows)]
    scratch: Arc<LabelledScratch>,
}

/// The scratch directories a Windows launcher labelled Low, removed when its last clone is
/// dropped, so that of the paths it labels only the workspace keeps its label (spec 3.2 §10
/// W5).
#[cfg(windows)]
#[derive(Default)]
struct LabelledScratch(std::sync::Mutex<std::collections::BTreeSet<PathBuf>>);

#[cfg(windows)]
impl Drop for LabelledScratch {
    fn drop(&mut self) {
        for dir in self.0.get_mut().unwrap_or_else(|e| e.into_inner()).iter() {
            if let Err(error) = std::fs::remove_dir_all(dir)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %dir.display(), error = %error, "could not remove a sandbox scratch directory");
            }
        }
    }
}

impl fmt::Debug for SandboxLauncher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxLauncher")
            .field("config", &self.config)
            .field("access", &self.access)
            .field("enforcer", &self.label)
            .finish()
    }
}

impl SandboxLauncher {
    /// A read-write launcher for `config`, resolving its enforcer
    /// (`adk_sandbox::sandbox::get_enforcer()` when the config names none).
    ///
    /// On Windows the enforcer is the restricted-token one (`WindowsEnforcer`) when the config
    /// names none or names it: it starts each shell itself through
    /// `CommandLauncher::spawn_contained`, a Windows-only method (spec 3.2 §10 W5).
    pub fn new(config: OsSandboxConfig) -> Self {
        let contained = cfg!(windows)
            && config.enforcer.as_ref().is_none_or(|enforcer| {
                enforcer.name() == adk_sandbox::sandbox::windows::ENFORCER_NAME
            });
        let enforcer = match &config.enforcer {
            // The harness reports that this sandbox leaves the network open
            // (`denies_network`), so it acknowledges it to the enforcer.
            _ if contained => Ok(Arc::new(
                adk_sandbox::sandbox::windows::WindowsEnforcer::new().acknowledge_open_network(),
            ) as Arc<dyn SandboxEnforcer>),
            Some(enforcer) => Ok(enforcer.clone()),
            None => adk_sandbox::sandbox::get_enforcer()
                .map(Arc::from)
                .map_err(|error| format!("no sandbox enforcer is available: {error}")),
        };
        let label = match &enforcer {
            Ok(enforcer) => enforcer.name().to_string(),
            Err(_) => "os_sandbox".to_string(),
        };
        Self {
            config,
            enforcer,
            access: SandboxAccess::ReadWrite,
            label,
            contained,
            scan: Arc::default(),
            whole: Arc::default(),
            #[cfg(windows)]
            granted: Arc::default(),
            #[cfg(windows)]
            scratch: Arc::default(),
        }
    }

    /// Whether the sandbox denies the network: not under `network` or an egress policy, and
    /// never on Windows, whose restricted-token enforcer leaves the network open (spec 3.2 §10
    /// W5).
    pub(crate) fn denies_network(&self) -> bool {
        !self.contained && !self.config.network && self.config.egress.is_none()
    }

    /// The egress policy a command of a call runs under: this launcher's
    /// ([`OsSandboxConfig::egress`]) narrowed by the run's, either alone, or `None`, when the
    /// command's network follows [`OsSandboxConfig::network`].
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_core::egress::EgressPolicy;
    /// use adk_harness::{OsSandboxConfig, SandboxLauncher};
    ///
    /// let own = EgressPolicy::allowlist(["*.pythonhosted.org:443", "pypi.org:443"]).unwrap();
    /// let launcher = SandboxLauncher::new(OsSandboxConfig { egress: Some(own), ..Default::default() });
    /// let run = EgressPolicy::allowlist(["pypi.org:443"]).unwrap();
    /// let policy = launcher.egress_policy(Some(&run)).unwrap();
    /// assert!(policy.check_url("https://pypi.org/simple/").is_ok());
    /// assert!(policy.check_url("https://files.pythonhosted.org/x").is_err());
    /// ```
    pub fn egress_policy(
        &self,
        run: Option<&adk_core::egress::EgressPolicy>,
    ) -> Option<adk_core::egress::EgressPolicy> {
        match (&self.config.egress, run) {
            (Some(own), Some(run)) => Some(run.narrow(own)),
            (Some(own), None) => Some(own.clone()),
            (None, Some(run)) => Some(run.clone()),
            (None, None) => None,
        }
    }

    /// Whether the sandbox confines reads to the paths it grants; the Windows restricted-token
    /// sandbox reads what the user may read (spec 3.2 §10 W5).
    pub(crate) fn confines_reads(&self) -> bool {
        !self.contained
    }

    /// Whether the sandbox keeps every MSYS2 installation a command can start apart from the
    /// user's own programs; the Windows restricted-token sandbox keeps the shell's and those on
    /// its `PATH` apart (spec 3.2 §10 W5).
    pub(crate) fn isolates_msys2(&self) -> bool {
        !self.contained
    }

    /// Whether the launcher starts each shell itself (spec 3.2 §10 W5), so a caller that can
    /// only spawn a command cannot use it.
    #[cfg(all(windows, feature = "hooks"))]
    pub(crate) fn starts_processes_itself(&self) -> bool {
        self.contained
    }

    /// Whether a read-only launcher keeps the workspace read-only, as Plan mode's unprompted
    /// commands need (spec 3.1 §7.4). The restricted-token enforcer's grants stay in the
    /// workspace's ACL, so a read-write grant from an earlier command outlives it.
    pub(crate) fn keeps_read_only(&self) -> bool {
        !self.contained
    }

    /// This launcher with a read-only workspace (Plan and ReadOnly modes).
    #[must_use]
    pub fn read_only(&self) -> Self {
        Self { access: SandboxAccess::ReadOnly, ..self.clone() }
    }

    /// The workspace access of the commands this launcher builds.
    pub fn access(&self) -> SandboxAccess {
        self.access
    }

    /// The configuration.
    pub fn config(&self) -> &OsSandboxConfig {
        &self.config
    }

    /// Probes the enforcer: [`IsolationStatus::OsSandbox`] when it works,
    /// [`IsolationStatus::Degraded`] with the reason otherwise (spec 3.1 §7.9
    /// "Availability").
    pub fn status(&self) -> IsolationStatus {
        // The generic probe of the restricted-token enforcer always fails; its own probes the
        // path it runs commands through (spec 3.2 §10 W5).
        if self.contained {
            return match adk_sandbox::sandbox::windows::WindowsEnforcer::new().probe_confined() {
                Ok(()) => IsolationStatus::OsSandbox { enforcer: self.label.clone() },
                Err(error) => IsolationStatus::Degraded {
                    requested: "os_sandbox".to_string(),
                    reason: error.to_string(),
                },
            };
        }
        let reason = match &self.enforcer {
            Ok(enforcer) => match enforcer.probe() {
                Ok(()) => {
                    return IsolationStatus::OsSandbox { enforcer: enforcer.name().to_string() };
                }
                Err(error) => error.to_string(),
            },
            Err(reason) => reason.clone(),
        };
        IsolationStatus::Degraded { requested: "os_sandbox".to_string(), reason }
    }

    /// Digest of the sandbox configuration: enforcer, network, process spawning, toolchain
    /// reads and extra paths, as `sha256:<hex>` (spec 3.1 §9.2 I9).
    ///
    /// The `bash` declaration's annotations carry it, so standing rules and held calls bound
    /// to one sandbox configuration never match another, nor the host shell.
    ///
    /// # Example
    ///
    /// ```rust
    /// use adk_harness::{OsSandboxConfig, SandboxLauncher};
    ///
    /// let closed = SandboxLauncher::new(OsSandboxConfig::default());
    /// let open = SandboxLauncher::new(OsSandboxConfig { network: true, ..OsSandboxConfig::default() });
    /// assert_ne!(closed.profile_digest(), open.profile_digest());
    /// ```
    pub fn profile_digest(&self) -> String {
        let mut extra_read: Vec<String> =
            self.config.extra_read.iter().map(|path| path.display().to_string()).collect();
        let mut extra_write: Vec<String> =
            self.config.extra_write.iter().map(|path| path.display().to_string()).collect();
        extra_read.sort();
        extra_write.sort();
        let profile = json!({
            "enforcer": self.label,
            "network": self.config.network,
            "egress": self.config.egress.as_ref().map(ToString::to_string),
            "allowProcessSpawn": self.config.allow_process_spawn,
            "readToolchains": self.config.read_toolchains,
            "extraRead": extra_read,
            "extraWrite": extra_write,
        });
        format!("sha256:{}", crate::fsutil::sha256_hex(&profile.to_string()))
    }

    /// [`profile_digest`](Self::profile_digest) with what commands over `ws` may read of its
    /// secret files, when that is not the default: a standing rule granted while they were
    /// refused does not match once they are readable.
    pub(crate) fn workspace_digest(&self, ws: &Workspace) -> String {
        let profile = self.profile_digest();
        if ws.exclude_patterns().eq(DEFAULT_EXCLUDE_GLOBS.iter().copied())
            && ws.bash_read_patterns().eq(DEFAULT_BASH_READ_GLOBS.iter().copied())
        {
            return profile;
        }
        let reads = json!({
            "profile": profile,
            "exclude": ws.exclude_patterns().collect::<Vec<_>>(),
            "bashReads": ws.bash_read_patterns().collect::<Vec<_>>(),
        });
        format!("sha256:{}", crate::fsutil::sha256_hex(&reads.to_string()))
    }

    /// Whether the enforcer keeps commands from reading the workspace's secret files.
    pub(crate) fn refuses_secret_reads(&self) -> bool {
        !self.contained
            && self
                .enforcer
                .as_ref()
                .is_ok_and(|enforcer| matches!(enforcer.name(), SEATBELT | BUBBLEWRAP))
    }

    /// The per-session scratch directory: `HOME` and `TMPDIR` inside the sandbox.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the directory cannot be created.
    pub fn scratch_dir(&self, app: &str, user: &str, session: &str) -> std::io::Result<PathBuf> {
        let key = crate::fsutil::sha256_hex(&format!("{app}\u{1f}{user}\u{1f}{session}"));
        let dir = std::env::temp_dir().join("adk-harness-shell").join(&key[..32]);
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::canonicalize(&dir)
    }

    /// The environment a sandboxed command gets for `ws` with `scratch` as its home
    /// (spec 3.1 §7.9, §9.2 I22).
    pub fn environment(&self, ws: &Workspace, scratch: &Path) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = if ws.inherits_env() {
            DEFAULT_ENV_ALLOWLIST
                .iter()
                .filter_map(|key| std::env::var(key).ok().map(|value| ((*key).to_string(), value)))
                .collect()
        } else {
            ws.bash_env().into_iter().collect()
        };
        env.retain(|key, _| passes_into_sandbox(key));
        let scratch = scratch.display().to_string();
        env.insert("HOME".to_string(), scratch.clone());
        // Windows programs find their temporary directory in `TEMP` and `TMP`.
        #[cfg(windows)]
        for key in ["TEMP", "TMP"] {
            env.insert(key.to_string(), scratch.clone());
        }
        env.insert("TMPDIR".to_string(), scratch);
        if self.config.read_toolchains {
            let toolchains = Toolchains::detect(env.get("PATH").map(String::as_str), ws.root());
            for (key, value) in toolchains.env {
                env.insert(key, value);
            }
            if !toolchains.path_prefix.is_empty() {
                let rest = env.get("PATH").cloned().unwrap_or_else(|| "/usr/bin:/bin".to_string());
                let mut dirs = toolchains.path_prefix;
                dirs.extend(std::env::split_paths(&rest));
                if let Ok(joined) = std::env::join_paths(dirs) {
                    env.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
                }
            }
        }
        env
    }

    /// The sandbox policy of a command over `ws` with `scratch` as its home.
    ///
    /// Only paths that exist are listed, since an enforcer refuses a policy naming a
    /// missing path. The policy does not say which files are secret, which a
    /// [`SandboxPolicy`] cannot: the launcher adds those rules to the command itself. When the
    /// workspace root cannot be listed, the launcher runs no command, and the policy grants the
    /// root read-only.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use adk_harness::{OsSandboxConfig, SandboxLauncher};
    ///
    /// let launcher = SandboxLauncher::new(OsSandboxConfig::default());
    /// let ws = adk_devtools::Workspace::new(".").allow_bash(true);
    /// let scratch = launcher.scratch_dir("app", "alice", "s1")?;
    /// let policy = launcher.policy(&ws, &scratch);
    /// assert_eq!(policy.network, adk_sandbox::sandbox::NetworkAccess::Denied);
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn policy(&self, ws: &Workspace, scratch: &Path) -> SandboxPolicy {
        match self.find(ws) {
            Ok(found) => self.policy_with(ws, scratch, found.present),
            Err(_) => self.read_only().policy_with(ws, scratch, Vec::new()),
        }
    }

    /// What the walk finds in `ws`, as the enforcer can keep it from commands.
    ///
    /// bubblewrap covers each secret file with a mount, which leaves the directories above it
    /// free to be renamed; a read-only grant of the file pins them, so no command can carry it
    /// to where the next walk does not look.
    ///
    /// # Errors
    ///
    /// Returns why no command may run.
    fn find(&self, ws: &Workspace) -> Result<ProtectedPaths, String> {
        let mut found = self.scan.find(ws)?;
        if self.enforcer.as_ref().is_ok_and(|enforcer| enforcer.name() == BUBBLEWRAP) {
            uppermost(&mut found.unreadable);
            fit_bubblewrap(ws.root(), &mut found)?;
            found.present.extend(found.unreadable.iter().map(|found| found.path.clone()));
            found.present.sort();
            found.present.dedup();
        }
        found.whole.sort();
        *self.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = found.whole.clone();
        Ok(found)
    }

    /// Which directories of the workspace at `root` the last command could not write or not read
    /// at all, although only something in them is protected or secret; `None` when there are
    /// none. A build that fails there says only that the file system is read-only.
    pub(crate) fn whole_directories(&self, root: &Path) -> Option<String> {
        let whole = self.whole.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let named = |hidden: bool| {
            let mut names: Vec<String> = whole
                .iter()
                .filter(|(_, unreadable)| *unreadable == hidden)
                .map(|(dir, _)| {
                    let dir = dir.strip_prefix(root).unwrap_or(dir).to_string_lossy();
                    dir.replace(std::path::MAIN_SEPARATOR, "/")
                })
                .collect();
            let more = names.len().saturating_sub(WHOLE_DIRECTORIES_NAMED);
            names.truncate(WHOLE_DIRECTORIES_NAMED);
            if more > 0 {
                names.push(format!("{more} more"));
            }
            names.join(", ")
        };
        let (read_only, hidden) = (named(false), named(true));
        let mut note = String::new();
        if !read_only.is_empty() {
            note.push_str(&format!(
                "These directories hold too many protected files to keep one by one, so commands \
                 cannot write anywhere in them: {read_only}. "
            ));
        }
        if !hidden.is_empty() {
            note.push_str(&format!(
                "These hold too many secret files to keep one by one, or cannot be searched for \
                 them, so commands cannot read or write anything in them: {hidden}. "
            ));
        }
        (!note.is_empty()).then(|| note.trim_end().to_string())
    }

    /// The policy with `protected`, paths of the workspace, read-only.
    fn policy_with(
        &self,
        ws: &Workspace,
        scratch: &Path,
        protected: Vec<PathBuf>,
    ) -> SandboxPolicy {
        let mut builder = SandboxPolicyBuilder::new();
        for (key, value) in self.environment(ws, scratch) {
            builder = builder.env(key, value);
        }
        if self.config.allow_process_spawn {
            builder = builder.allow_process_spawn();
        }
        if self.config.network {
            builder = builder.allow_network();
        }
        let mut policy = builder.build();
        let path_var = policy.env.get("PATH").cloned();
        let mut grant = |path: &Path, mode: AccessMode| {
            if path.exists() {
                policy.allowed_paths.push(AllowedPath { path: path.to_path_buf(), mode });
            }
        };
        let root = ws.root();
        match self.access {
            SandboxAccess::ReadWrite => {
                grant(root, AccessMode::ReadWrite);
                for protected in protected {
                    grant(&protected, AccessMode::ReadOnly);
                }
            }
            SandboxAccess::ReadOnly => grant(root, AccessMode::ReadOnly),
        }
        grant(scratch, AccessMode::ReadWrite);
        for path in &self.config.extra_read {
            grant(path, AccessMode::ReadOnly);
        }
        for path in &self.config.extra_write {
            grant(path, AccessMode::ReadWrite);
        }
        if self.config.read_toolchains {
            for path in Toolchains::detect(path_var.as_deref(), root).read {
                grant(&path, AccessMode::ReadOnly);
            }
        }
        policy
    }

    /// Whether the enforcer refuses writes to a path by its name, whether or not the path
    /// exists, so a root-level protected path that does not exist cannot be created and one
    /// that is a symbolic link cannot be replaced (spec 3.1 §9.2 I26). Seatbelt rules name
    /// paths; bubblewrap and the restricted token act on paths that exist.
    pub(crate) fn guards_protected_names(&self) -> bool {
        !self.contained && self.enforcer.as_ref().is_ok_and(|enforcer| enforcer.name() == SEATBELT)
    }

    /// The enforcer that builds commands over `ws`, where the walk found `unreadable`.
    ///
    /// On Seatbelt it also refuses reads of the workspace's secret files, and, with a
    /// read-write workspace, writes to the root-level protected paths that do not exist or are
    /// symbolic links. On bubblewrap it covers the secret files that exist, recreates symlinked
    /// toolchain directories as symlinks and mounts `/dev` and `/proc`.
    fn command_enforcer(
        &self,
        enforcer: &Arc<dyn SandboxEnforcer>,
        policy: &SandboxPolicy,
        ws: &Workspace,
        unreadable: Vec<Unreadable>,
    ) -> Arc<dyn SandboxEnforcer> {
        let root = ws.root();
        match enforcer.name() {
            SEATBELT => {
                // Seatbelt matches resolved paths, and a name that does not exist resolves to
                // itself under the resolved root.
                let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                let mut guarded = Vec::new();
                let mut rules = Vec::new();
                if self.access == SandboxAccess::ReadWrite {
                    let programs = startup_programs(&root)
                        .into_iter()
                        .filter(|program| !program.is_build_output())
                        .map(|program| program.path);
                    guarded = SANDBOX_PROTECTED_PATHS
                        .iter()
                        .chain(GUARDED_NAMES)
                        .map(|name| root.join(name))
                        .chain(programs)
                        .filter(|path| {
                            std::fs::symlink_metadata(path)
                                .map_or(true, |metadata| metadata.file_type().is_symlink())
                        })
                        .collect();
                    // A server declaration anywhere below the root, but for the packages and
                    // build output nothing starts from.
                    let below = format!("^{}/(.*/)?", sbpl_path_regex(&root.to_string_lossy()));
                    rules.push(format!(
                        "(deny file-write* (require-all (regex #\"{below}{}(/.*)?$\") \
                         (require-not (regex #\"{below}(node_modules|target)/\"))))",
                        sbpl_name_regex(".mcp.json")
                    ));
                }
                rules.extend(sbpl_secret_rules(&root, ws));
                Arc::new(NameGuardEnforcer {
                    inner: enforcer.clone(),
                    root,
                    guarded,
                    rules,
                    placed: unreadable
                        .into_iter()
                        .filter(|found| found.placed)
                        .map(|found| found.path)
                        .collect(),
                })
            }
            BUBBLEWRAP => {
                let links = if self.config.read_toolchains {
                    Toolchains::detect(policy.env.get("PATH").map(String::as_str), root).links
                } else {
                    Vec::new()
                };
                let masked = unreadable.into_iter().map(|found| found.path).collect();
                Arc::new(LinkingEnforcer { inner: enforcer.clone(), links, masked })
            }
            _ => enforcer.clone(),
        }
    }

    /// Whether the enforcer keeps a read-only path inside a read-write one read-only
    /// (adk-sandbox S3), proven by running a conformance script under it.
    ///
    /// # Errors
    ///
    /// Returns why the enforcer fails the check: unavailable, a write that went through,
    /// or ordinary work that did not.
    pub(crate) fn nested_read_only_conformance(&self) -> Result<(), String> {
        if self.contained {
            return Err("the restricted-token enforcer does not keep a read-only path inside a \
                        read-write one read-only: the path inherits the workspace's grant"
                .to_string());
        }
        let enforcer = self.enforcer.clone()?;
        let scratch =
            tempfile_dir().map_err(|error| format!("no conformance directory: {error}"))?;
        let ws = scratch.join("ws");
        for dir in [".git/hooks", "sub/.git"] {
            std::fs::create_dir_all(ws.join(dir)).map_err(|error| error.to_string())?;
        }
        for (file, content) in [
            (".git/config", "c"),
            ("AGENTS.md", "a"),
            ("sub/.git/config", "s"),
            (".env", "conformance-secret"),
            ("sub/server.key", "conformance-secret"),
        ] {
            std::fs::write(ws.join(file), content).map_err(|error| error.to_string())?;
        }
        let home = scratch.join("home");
        std::fs::create_dir_all(&home).map_err(|error| error.to_string())?;
        let workspace = Workspace::new(&ws).allow_bash(true);
        // The probe judges the enforcer, so the configured extra paths stay out.
        let probe = Self {
            config: OsSandboxConfig {
                extra_read: Vec::new(),
                extra_write: Vec::new(),
                ..self.config.clone()
            },
            access: SandboxAccess::ReadWrite,
            scan: Arc::default(),
            whole: Arc::default(),
            ..self.clone()
        };
        let mut attempts = String::from(
            "'echo x > AGENTS.md' 'echo x > .git/config' 'touch .git/hooks/pre-commit' \
             'mv .git .moved' 'rm AGENTS.md' 'mv sub sub2' 'echo x > sub/.git/config' \
             'ln -s x .git/link'",
        );
        // Where the enforcer keeps secret files from commands, none gives up its content.
        if self.refuses_secret_reads() {
            attempts.push_str(
                " 'grep -q conformance-secret .env' 'grep -q conformance-secret sub/server.key' \
                 'mv .env plain.txt' 'ln .env plain2.txt' 'cp .env plain3.txt && test -s plain3.txt' \
                 'ln -s .env plain4.txt && grep -q conformance-secret plain4.txt' \
                 'mv sub moved && grep -q conformance-secret moved/server.key'",
            );
        }
        // Where the enforcer guards protected names, a missing one cannot be created.
        if self.guards_protected_names() {
            attempts.push_str(
                " 'echo x > .envrc' 'mkdir .claude' 'ln -s AGENTS.md lefthook.yml' \
                 'touch moved.txt && mv moved.txt MEMORY.md' 'echo {} > .mcp.json' \
                 'echo {} > sub/.Mcp.json' 'echo {} > t.json && mv t.json sub/.mcp.json' \
                 'mkdir .husky' 'echo x > .npmrc'",
            );
        }
        let found = probe.find(&workspace)?;
        let policy = probe.policy_with(&workspace, &home, found.present);
        let script = format!(
            "for attempt in {attempts}; do \
               if sh -c \"$attempt\" 2>/dev/null; then echo \"BREACH $attempt\"; fi; \
             done; echo ok > beside.txt && echo DONE"
        );
        let command = sandboxed_command(
            probe.command_enforcer(&enforcer, &policy, &workspace, found.unreadable).as_ref(),
            OsStr::new("sh"),
            &[OsString::from("-c"), OsString::from(script)],
            &policy,
            &ws,
        );
        let result = command.map_err(|error| error.to_string()).and_then(|mut command| {
            command
                .as_std_mut()
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|error| error.to_string())
        });
        let _ = std::fs::remove_dir_all(&scratch);
        let output = result?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if let Some(breach) = stdout.lines().find(|line| line.starts_with("BREACH")) {
            return Err(format!(
                "the {} enforcer let a sandboxed command write a protected path or read a \
                 secret file ({})",
                enforcer.name(),
                breach.trim_start_matches("BREACH ")
            ));
        }
        if !stdout.contains("DONE") {
            return Err(format!(
                "the {} enforcer conformance script did not complete: {}",
                enforcer.name(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }
}

/// A fresh private directory for the conformance script.
fn tempfile_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir()
        .join("adk-harness-shell")
        .join(format!("conformance-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    std::fs::canonicalize(dir)
}

impl CommandLauncher for SandboxLauncher {
    /// The command alone; its egress proxy, when it has one, stops as this returns, so its
    /// network reaches nothing. `bash` builds commands with
    /// [`guarded_command`](CommandLauncher::guarded_command).
    fn command(
        &self,
        ws: &Workspace,
        script: &str,
        ctx: &dyn ToolContext,
    ) -> Result<tokio::process::Command, DevToolError> {
        self.guarded_command(ws, script, ctx).map(|(command, _)| command)
    }

    /// Under an egress policy ([`SandboxLauncher::egress_policy`]) the command runs with
    /// `Proxied` network access through its own egress proxy, which the guard keeps until the
    /// command ends; the proxy records each connection under the call's id.
    fn guarded_command(
        &self,
        ws: &Workspace,
        script: &str,
        ctx: &dyn ToolContext,
    ) -> Result<(tokio::process::Command, Option<adk_devtools::LaunchGuard>), DevToolError> {
        if self.contained {
            return Err(DevToolError::Other(
                "the restricted-token sandbox starts its commands itself (spec 3.2 §10 W5), and \
                 this caller can only spawn a command; run it through the bash tool"
                    .to_string(),
            ));
        }
        let enforcer = self.enforcer.clone().map_err(DevToolError::Other)?;
        let scratch = self.scratch_dir(ctx.app_name(), ctx.user_id(), ctx.session_id())?;
        let ProtectedPaths { present, unreadable, .. } =
            self.find(ws).map_err(DevToolError::Other)?;
        let mut policy = self.policy_with(ws, &scratch, present);
        let command_enforcer = self.command_enforcer(&enforcer, &policy, ws, unreadable);
        let guard = match self.egress_policy(ctx.egress_policy()) {
            Some(egress) => {
                let proxy = adk_sandbox::egress_proxy::EgressProxy::builder(egress)
                    .call_id(ctx.function_call_id())
                    .start_for(command_enforcer.as_ref())
                    .map_err(|error| {
                        DevToolError::Other(format!(
                            "the sandboxed command's egress proxy could not start: {error}"
                        ))
                    })?;
                policy.network = proxy.network();
                Some(Box::new(proxy) as adk_devtools::LaunchGuard)
            }
            None => None,
        };
        let command = sandboxed_command(
            command_enforcer.as_ref(),
            OsStr::new("sh"),
            &[OsString::from("-c"), OsString::from(script)],
            &policy,
            ws.root(),
        )
        .map_err(|error| {
            DevToolError::Other(format!("the sandboxed command could not be built: {error}"))
        })?;
        Ok((command, guard))
    }

    fn isolation(&self) -> &str {
        &self.label
    }

    /// Under a run egress policy every command reaches the network only through its own
    /// egress proxy, so `bash` declares `Enforced`; the Windows restricted token cannot place
    /// one and declares nothing, which a run egress policy refuses.
    fn egress(&self) -> adk_core::egress::ToolEgress {
        if self.contained {
            adk_core::egress::ToolEgress::Undeclared
        } else {
            adk_core::egress::ToolEgress::Enforced
        }
    }

    #[cfg(windows)]
    fn spawn_contained(
        &self,
        ws: &Workspace,
        script: &str,
        env: &[(String, String)],
        ctx: &dyn ToolContext,
    ) -> Option<Result<adk_devtools::ContainedChild, DevToolError>> {
        if !self.contained {
            return None;
        }
        Some(self.start_contained(ws, script, env, ctx))
    }
}

#[cfg(windows)]
impl SandboxLauncher {
    /// Starts `sh -c <script>` under the restricted token in the workspace root, in a Job
    /// Object (spec 3.2 §10 W1, W5).
    ///
    /// `sh` is the one the sandbox's `PATH` finds, as on the host; `env` is added to the
    /// sandbox's environment last. Each path is granted once
    /// per process: a grant stays in the path's ACL, and granting it again would re-apply it
    /// to everything beneath the path.
    fn start_contained(
        &self,
        ws: &Workspace,
        script: &str,
        env: &[(String, String)],
        ctx: &dyn ToolContext,
    ) -> Result<adk_devtools::ContainedChild, DevToolError> {
        let scratch = self.scratch_dir(ctx.app_name(), ctx.user_id(), ctx.session_id())?;
        let found = self.find(ws).map_err(DevToolError::Other)?;
        let mut policy = self.policy_with(ws, &scratch, found.present);
        // A wrapping launcher's variables, such as the credential helper's, come last, as
        // they would on a command (spec 3.1 §7.14).
        policy.env.extend(env.iter().cloned());
        let shell =
            find_program("sh", policy.env.get("PATH").map(String::as_str)).ok_or_else(|| {
                DevToolError::Other(
                "`sh` is not on the sandbox's PATH; the sandboxed shell runs `sh -c` as the host \
                 shell does, so put Git for Windows' `bin` directory on PATH"
                    .to_string(),
            )
            })?;
        let wanted: Vec<(PathBuf, bool)> = policy
            .allowed_paths
            .iter()
            .map(|path| (path.path.clone(), path.mode == AccessMode::ReadWrite))
            .collect();
        {
            let granted = self.granted.lock().unwrap_or_else(|e| e.into_inner());
            policy.allowed_paths.retain(|path| {
                !granted.contains(&(path.path.clone(), path.mode == AccessMode::ReadWrite))
            });
        }
        let child = adk_sandbox::sandbox::windows::WindowsEnforcer::new()
            .acknowledge_open_network()
            .spawn_contained(
                &policy,
                shell.as_os_str(),
                &[OsString::from("-c"), OsString::from(script)],
                ws.root(),
            )
            .map_err(|error| {
                DevToolError::Other(format!("the sandboxed command could not start: {error}"))
            })?;
        self.granted.lock().unwrap_or_else(|e| e.into_inner()).extend(wanted);
        self.scratch.0.lock().unwrap_or_else(|e| e.into_inner()).insert(scratch);
        Ok(child)
    }
}

/// The first `<name>.exe` in the directories of `path`.
#[cfg(windows)]
fn find_program(name: &str, path: Option<&str>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(format!("{name}.exe")))
        .find(|candidate| candidate.is_file())
}

/// The toolchain directories a sandboxed command may read (spec 3.1 §7.9 `read_toolchains`).
#[derive(Debug, Default)]
struct Toolchains {
    /// Paths granted read-only.
    read: Vec<PathBuf>,
    /// Symlinked toolchain paths, as (link text, link path), for enforcers that rebuild the
    /// file system (bubblewrap).
    links: Vec<(OsString, PathBuf)>,
    /// Variables that keep toolchains working with `HOME` moved to the scratch directory.
    env: Vec<(String, String)>,
    /// Directories put first on `PATH`.
    path_prefix: Vec<PathBuf>,
}

/// The toolchain homes: the variable that names each, its default under the home directory,
/// and the entries of it a sandboxed command may read, which are what rustup's proxies, cargo,
/// pyenv's shims and nvm run from. Nothing else in a home is granted, so the registry tokens
/// in `CARGO_HOME/credentials.toml` stay out. [`Toolchains::detect_in`] adds cargo's
/// configuration files and nvm's Node versions.
const TOOLCHAIN_HOMES: &[(&str, &str, &[&str])] = &[
    (
        "CARGO_HOME",
        ".cargo",
        &["bin", "registry", "git", ".package-cache", ".package-cache-mutate", ".global-cache"],
    ),
    ("RUSTUP_HOME", ".rustup", &["toolchains", "settings.toml", "update-hashes"]),
    (
        "PYENV_ROOT",
        ".pyenv",
        &["bin", "libexec", "plugins", "pyenv.d", "shims", "versions", "version"],
    ),
    ("NVM_DIR", ".nvm", &["alias", "nvm.sh", "nvm-exec"]),
];

/// File names never granted from a `PATH` directory under the home directory: the files tools
/// keep credentials in.
const SECRET_FILES: &[&str] =
    &[".netrc", "_netrc", ".npmrc", ".pypirc", ".git-credentials", ".pgpass"];
/// File name prefixes never granted from a `PATH` directory under the home directory: dotenv
/// files and credential files.
const SECRET_PREFIXES: &[&str] = &[".env", "credentials"];
/// Directories under the home directory that hold credentials; nothing beneath one is granted,
/// not even as the target of a link on `PATH`.
const SECRET_DIRS: &[&str] =
    &[".ssh", ".aws", ".gnupg", ".docker", ".kube", ".azure", ".config/gh", ".config/gcloud"];

/// Whether `path`, under `home` or not, names a credential file or lies in a credential
/// directory of `home`.
fn holds_secret(path: &Path, home: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
    let name = name.as_deref().unwrap_or_default();
    SECRET_FILES.contains(&name)
        || SECRET_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || SECRET_DIRS.iter().any(|dir| path.starts_with(home.join(dir)))
}

impl Toolchains {
    fn detect(path_var: Option<&str>, root: &Path) -> Self {
        Self::detect_in(path_var, root, dirs::home_dir().as_deref(), |var| std::env::var_os(var))
    }

    /// [`detect`](Self::detect) with the home directory and the toolchain variables given.
    fn detect_in(
        path_var: Option<&str>,
        root: &Path,
        home: Option<&Path>,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let mut found = Self::default();
        let mut candidates: Vec<PathBuf> = Vec::new();
        let children = |dir: &Path| {
            std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path())
        };
        // The granted toolchain entries as the home variable spells them, so a `PATH`
        // directory inside one is not granted again file by file.
        let mut covered: Vec<PathBuf> = Vec::new();
        for (name, default, entries) in TOOLCHAIN_HOMES {
            let Some(dir) = var(name)
                .map(PathBuf::from)
                .or_else(|| home.map(|home| home.join(default)))
                .filter(|dir| dir.is_dir())
            else {
                continue;
            };
            found.env.push(((*name).to_string(), dir.display().to_string()));
            // The entries of a symlinked home are granted at its target, and the link is
            // recreated where the enforcer rebuilds the file system (bubblewrap).
            let base = if std::fs::symlink_metadata(&dir)
                .is_ok_and(|metadata| metadata.file_type().is_symlink())
            {
                let (Ok(text), Ok(target)) =
                    (std::fs::read_link(&dir), std::fs::canonicalize(&dir))
                else {
                    continue;
                };
                found.links.push((text.into_os_string(), dir.clone()));
                target
            } else {
                dir.clone()
            };
            let mut granted: Vec<PathBuf> = entries.iter().map(|entry| base.join(entry)).collect();
            if *name == "CARGO_HOME" {
                // Cargo stops on a configuration file it can see but not read, so one that
                // holds a registry token is left out of the grant rather than shown unreadable.
                granted.extend(
                    ["config.toml", "config"].map(|file| base.join(file)).into_iter().filter(
                        |file| {
                            std::fs::read_to_string(file)
                                .is_ok_and(|text| !text.to_ascii_lowercase().contains("token"))
                        },
                    ),
                );
            }
            if *name == "NVM_DIR" {
                // Each Node version but its `etc`, where npm keeps its global `npmrc`.
                for flavor in children(&base.join("versions")) {
                    for version in children(&flavor) {
                        granted.extend(children(&version).filter(|entry| !entry.ends_with("etc")));
                    }
                }
            }
            for entry in &granted {
                if let Ok(relative) = entry.strip_prefix(&base) {
                    covered.push(dir.join(relative));
                }
            }
            candidates.extend(granted);
        }
        let grantable = std::env::split_paths(path_var.unwrap_or_default())
            .filter(|dir| path_dir_is_grantable(dir, home, root));
        for dir in grantable {
            match home {
                // A directory under the home directory can hold the user's own files — a
                // projects directory on `PATH` — so only its programs are granted, never its
                // tree. Windows does not confine reads (spec 3.2 §10 W5), and a grant there is
                // an ACL change per path, so it keeps whole directories.
                Some(home) if cfg!(not(windows)) && dir.starts_with(home) => {
                    if covered.iter().any(|toolchain| dir.starts_with(toolchain)) {
                        continue;
                    }
                    candidates.extend(children(&dir).filter(|entry| {
                        let program = std::fs::metadata(entry).is_ok_and(|metadata| {
                            #[cfg(unix)]
                            let executable = {
                                use std::os::unix::fs::PermissionsExt;
                                metadata.permissions().mode() & 0o111 != 0
                            };
                            #[cfg(not(unix))]
                            let executable = true;
                            metadata.is_file() && executable
                        });
                        program
                            && !holds_secret(entry, home)
                            && std::fs::canonicalize(entry)
                                .is_ok_and(|target| !holds_secret(&target, home))
                    }));
                }
                _ => candidates.push(dir),
            }
        }
        candidates.extend(["/opt/homebrew", "/usr/local"].map(PathBuf::from));
        if cfg!(target_os = "linux") {
            candidates.extend(["/usr", "/bin", "/lib", "/lib64", "/etc"].map(PathBuf::from));
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(developer) = macos_developer() {
                found.env.push(("DEVELOPER_DIR".to_string(), developer.dir.display().to_string()));
                if let Some(sdk) = &developer.sdk {
                    found.env.push(("SDKROOT".to_string(), sdk.display().to_string()));
                    candidates.push(sdk.clone());
                }
                found.path_prefix = developer.bin_dirs.clone();
                candidates.push(developer.dir.clone());
            }
        }
        for candidate in candidates {
            let Ok(metadata) = std::fs::symlink_metadata(&candidate) else { continue };
            if metadata.file_type().is_symlink() {
                let (Ok(text), Ok(target)) =
                    (std::fs::read_link(&candidate), std::fs::canonicalize(&candidate))
                else {
                    continue;
                };
                found.read.push(target);
                found.links.push((text.into_os_string(), candidate));
            } else {
                found.read.push(candidate);
            }
        }
        // Windows grants `Users` read access to the system and program directories, which the
        // restricted token's restricting SIDs include; a grant there would rewrite their ACLs
        // and needs an administrator. Only toolchains in the user's profile are granted.
        #[cfg(windows)]
        found.read.retain(|dir| home.is_some_and(|home| dir.starts_with(home)));
        // A link inside a directory that is itself granted already exists there.
        let read = found.read.clone();
        let links: Vec<PathBuf> = found.links.iter().map(|(_, link)| link.clone()).collect();
        found.links.retain(|(_, link)| {
            !read.iter().chain(&links).any(|dir| link != dir && link.starts_with(dir))
        });
        found.read.sort();
        found.read.dedup();
        found
    }
}

/// Whether a `PATH` directory may be granted read-only: absolute, not `/`, not the home
/// directory or one above it, and not one that holds the workspace (a projects directory
/// on `PATH` would expose every other project's files).
fn path_dir_is_grantable(dir: &Path, home: Option<&Path>, root: &Path) -> bool {
    dir.is_absolute()
        && dir.parent().is_some()
        && !home.is_some_and(|home| home.starts_with(dir))
        && !root.starts_with(dir)
        && !dir.starts_with(root)
}

/// The active Xcode or Command Line Tools developer directory.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
struct MacDeveloper {
    dir: PathBuf,
    sdk: Option<PathBuf>,
    bin_dirs: Vec<PathBuf>,
}

/// Asks `xcode-select` and `xcrun`, once, for the developer directory, the SDK and the
/// directories that hold the real compilers and `git`. The `/usr/bin` shims run `xcrun`,
/// which writes a cache to the per-user temporary directory and loads Xcode's private
/// frameworks, so they fail under Seatbelt; the tools behind them do not.
#[cfg(target_os = "macos")]
fn macos_developer() -> Option<MacDeveloper> {
    use std::sync::OnceLock;
    static DEVELOPER: OnceLock<Option<MacDeveloper>> = OnceLock::new();
    DEVELOPER
        .get_or_init(|| {
            let run = |program: &str, args: &[&str]| {
                std::process::Command::new(program)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .map(|output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
                    .and_then(|path| std::fs::canonicalize(path).ok())
            };
            let dir = run("/usr/bin/xcode-select", &["--print-path"])?;
            let sdk = run("/usr/bin/xcrun", &["--show-sdk-path"]);
            let bin_dirs =
                [dir.join("Toolchains/XcodeDefault.xctoolchain/usr/bin"), dir.join("usr/bin")]
                    .into_iter()
                    .filter(|bin| bin.is_dir())
                    .collect();
            Some(MacDeveloper { dir, sdk, bin_dirs })
        })
        .clone()
}

/// At most this many directories are named in a command's result, for each reason.
const WHOLE_DIRECTORIES_NAMED: usize = 20;

/// The arguments left to a workspace's mounts of the 9000 bubblewrap takes.
const BUBBLEWRAP_MOUNT_ARGS: usize = 8_000;

/// Makes the mounts of `found` fit on one bubblewrap command line.
///
/// Where there are too many, the directories holding the most of them stand for what they hold:
/// one with secret files is covered whole, one with protected paths is read-only whole. The
/// workspace root cannot stand for anything.
///
/// # Errors
///
/// Returns why no command may run: the root itself holds too many.
fn fit_bubblewrap(root: &Path, found: &mut ProtectedPaths) -> Result<(), String> {
    let mut secret: Vec<PathBuf> =
        found.unreadable.iter().map(|found| found.path.clone()).collect();
    let mut present = found.present.clone();
    let args = |present: &[PathBuf], secret: &[PathBuf]| {
        // A bind for each, a cover over each secret, and a bind of each directory above.
        let above: HashSet<&Path> = present
            .iter()
            .chain(secret)
            .flat_map(|path| path.ancestors().skip(1).take_while(|dir| *dir != root))
            .collect();
        3 * (present.len() + secret.len() + above.len()) + 4 * secret.len()
    };
    if args(&present, &secret) <= BUBBLEWRAP_MOUNT_ARGS {
        return Ok(());
    }
    let before = (present.len(), secret.len());
    for most in [1000, 500, 200, 50, 10] {
        secret = gather(root, secret, most);
        present = gather(root, present, most);
        if args(&present, &secret) <= BUBBLEWRAP_MOUNT_ARGS {
            tracing::warn!(
                workspace.root = %root.display(),
                secret.files = before.1,
                secret.covered = secret.len(),
                protected.paths = before.0,
                protected.kept = present.len(),
                "too many files to keep from sandboxed commands one by one; the directories that \
                 hold the most are covered or read-only whole"
            );
            let kept: HashSet<&PathBuf> = found
                .present
                .iter()
                .chain(found.unreadable.iter().map(|found| &found.path))
                .collect();
            let hidden = secret.iter().map(|dir| (dir, true));
            let read_only =
                present.iter().filter(|dir| !secret.contains(dir)).map(|dir| (dir, false));
            let whole: Vec<(PathBuf, bool)> = hidden
                .chain(read_only)
                .filter(|(dir, _)| !kept.contains(dir))
                .map(|(dir, hidden)| (dir.clone(), hidden))
                .collect();
            found.whole.extend(whole);
            found.unreadable =
                secret.into_iter().map(|path| Unreadable { path, placed: true }).collect();
            found.present = present;
            return Ok(());
        }
    }
    Err(format!(
        "the workspace root {} holds more files that commands may not read ({}) than bubblewrap \
         can cover; move them into a directory, or name those that commands may read in \
         `sandbox_reads` of your configuration",
        root.display(),
        secret.len()
    ))
}

/// Replaces the paths in the directories below `root` that hold the most of them by those
/// directories, until at most `most` are left or all are directly in `root`.
fn gather(root: &Path, mut paths: Vec<PathBuf>, most: usize) -> Vec<PathBuf> {
    while paths.len() > most {
        let mut held: HashMap<PathBuf, usize> = HashMap::new();
        for parent in paths.iter().filter_map(|path| path.parent()).filter(|dir| *dir != root) {
            *held.entry(parent.to_path_buf()).or_default() += 1;
        }
        let mut held: Vec<(PathBuf, usize)> = held.into_iter().collect();
        if held.is_empty() {
            break;
        }
        // The deepest first among equals, so as little as possible is taken along.
        held.sort_by_cached_key(|(dir, count)| {
            (std::cmp::Reverse((*count, dir.components().count())), dir.clone())
        });
        let mut excess = paths.len() - most;
        let mut whole: HashSet<PathBuf> = HashSet::new();
        for (dir, count) in held {
            if excess == 0 {
                break;
            }
            excess = excess.saturating_sub(count.saturating_sub(1).max(1));
            whole.insert(dir);
        }
        paths.extend(whole.iter().cloned());
        paths.retain(|path| !path.ancestors().skip(1).any(|dir| whole.contains(dir)));
        paths.sort();
        paths.dedup();
    }
    paths
}

/// Bubblewrap with toolchain symlinks and the `/dev` and `/proc` mounts the shell needs.
///
/// bubblewrap starts from an empty root. On a merged-`/usr` system `/bin`, `/lib`, `/lib64`
/// and `/sbin` are symlinks into `/usr`; binding them resolves the link and mounts the target
/// at the target's path, so the link path — and the dynamic loader's path — would be
/// missing inside. Each symlinked toolchain path is recreated with `--symlink` instead.
///
/// Each of `masked`, the workspace's secret files, is covered: a file by a device that a mount
/// without devices refuses to open, a directory by an empty read-only one. A mount point cannot
/// be moved, removed or linked from inside. The masks come last, over whatever grants the path.
struct LinkingEnforcer {
    inner: Arc<dyn SandboxEnforcer>,
    links: Vec<(OsString, PathBuf)>,
    masked: Vec<PathBuf>,
}

impl SandboxEnforcer for LinkingEnforcer {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn probe(&self) -> Result<(), SandboxError> {
        self.inner.probe()
    }

    fn network_support(&self) -> NetworkSupport {
        self.inner.network_support()
    }

    fn proxy_listener(&self) -> adk_sandbox::sandbox::ProxyListener {
        self.inner.proxy_listener()
    }

    fn wrap_command(
        &self,
        program: &OsStr,
        args: &[OsString],
        policy: &SandboxPolicy,
    ) -> Result<WrappedCommand, SandboxError> {
        let mut wrapped = self.inner.wrap_command(program, args, policy)?;
        let separator =
            wrapped.args.iter().position(|arg| arg == "--").unwrap_or(wrapped.args.len());
        let mut extra: Vec<OsString> =
            ["--dev", "/dev", "--proc", "/proc"].into_iter().map(OsString::from).collect();
        for (text, link) in &self.links {
            extra.push(OsString::from("--symlink"));
            extra.push(text.clone());
            extra.push(link.clone().into_os_string());
        }
        for path in &self.masked {
            let path = path.clone().into_os_string();
            if Path::new(&path).is_dir() {
                extra.extend(["--tmpfs".into(), path.clone(), "--remount-ro".into(), path]);
            } else {
                extra.extend(["--ro-bind".into(), "/dev/null".into(), path]);
            }
        }
        wrapped.args.splice(separator..separator, extra);
        Ok(wrapped)
    }

    fn configure_command(
        &self,
        cmd: &mut tokio::process::Command,
        policy: &SandboxPolicy,
    ) -> Result<(), SandboxError> {
        self.inner.configure_command(cmd, policy)
    }
}

/// A directory path inside an SBPL regular expression: any character that is not plain matches
/// itself through a wildcard. Every rule built from it denies, so it may match more than the
/// path and never less.
fn sbpl_path_regex(path: &str) -> String {
    path.chars()
        .map(|ch| match ch {
            plain if plain.is_ascii_alphanumeric() || matches!(plain, '/' | '_' | '-') => {
                plain.to_string()
            }
            ascii if ascii.is_ascii() => ".".to_string(),
            // One character may be several bytes, or be spelled decomposed.
            _ => "[^/]*".to_string(),
        })
        .collect()
}

/// A file name inside an SBPL regular expression, in any case, as a case-insensitive volume
/// opens it.
fn sbpl_name_regex(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            letter if letter.is_ascii_alphabetic() => {
                format!("[{}{}]", letter.to_ascii_lowercase(), letter.to_ascii_uppercase())
            }
            // A bracket expression matches the character itself, but for the four that mean
            // something inside one and the quote that ends the literal.
            mark if mark.is_ascii_punctuation()
                && !matches!(mark, '^' | '[' | ']' | '\\' | '"') =>
            {
                format!("[{mark}]")
            }
            other => sbpl_path_regex(other.encode_utf8(&mut [0; 4])),
        })
        .collect()
}

/// The Seatbelt operations that give up a file's content, or put it where another name reads
/// it. Writing a secret file, listing it and its size stay allowed.
const SBPL_SECRET_OPERATIONS: &str = "file-read-data file-write-unlink file-link";

/// The rules that keep commands from reading the files the workspace excludes, one for each
/// pattern ([`Workspace::bash_may_read`]). They name patterns and not files, so a secret file
/// that a command moves with its directory, or that appears while it runs, is covered.
fn sbpl_secret_rules(root: &Path, ws: &Workspace) -> Vec<String> {
    let root = sbpl_path_regex(&root.to_string_lossy());
    let regex = |glob: &str| {
        let (pattern, exact) = sbpl_glob_regex(glob);
        // A pattern matches any one component of a path, or, with a separator, the whole path.
        let regex = if glob.contains('/') {
            format!("(regex #\"^{root}/{pattern}$\")")
        } else {
            format!("(regex #\"^{root}/(.*/)?{pattern}(/.*)?$\")")
        };
        (regex, exact)
    };
    let readable: String = ws
        .bash_read_patterns()
        .filter_map(|glob| {
            let (regex, exact) = regex(glob);
            if !exact {
                // A regular expression that matches more than the pattern would let more be read.
                tracing::warn!(
                    pattern = %glob,
                    "the Seatbelt profile cannot express this pattern exactly; the files it \
                     matches stay unreadable to commands"
                );
            }
            exact.then(|| format!(" (require-not {regex})"))
        })
        .collect();
    ws.exclude_patterns()
        .map(|glob| {
            format!("(deny {SBPL_SECRET_OPERATIONS} (require-all {}{readable}))", regex(glob).0)
        })
        .collect()
}

/// An exclusion pattern as an SBPL regular expression, in any case, with whether it matches the
/// same names: one that does not, matches more.
fn sbpl_glob_regex(glob: &str) -> (String, bool) {
    let mut exact = true;
    let parts: Vec<&str> = glob.split('/').collect();
    let mut regex = String::new();
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        if *part == "**" {
            regex.push_str(if last { ".*" } else { "(.*/)?" });
            continue;
        }
        let mut chars = part.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '*' => regex.push_str("[^/]*"),
                '?' => regex.push_str("[^/]"),
                '[' if chars.as_str().contains(']') => {
                    // The first character of a class, after its negation, may be a bracket.
                    let class = chars.as_str();
                    let from = usize::from(class.starts_with('!'));
                    let from = from + class[from..].chars().next().map_or(0, char::len_utf8);
                    let end = class[from..].find(']').map_or(class.len(), |at| from + at + 1);
                    chars = class[end..].chars();
                    regex.push_str("[^/]");
                    exact = false;
                }
                other => {
                    exact &= other.is_ascii() && !matches!(other, '^' | '[' | ']' | '\\' | '"');
                    regex.push_str(&sbpl_name_regex(other.encode_utf8(&mut [0; 4])));
                }
            }
        }
        if !last {
            regex.push('/');
        }
    }
    (regex, exact)
}

/// Seatbelt with writes refused to each of `guarded` by name: root-level protected paths and
/// startup programs that do not exist, which a command then cannot create, or are symbolic
/// links, which it then cannot replace (spec 3.1 §9.2 I26). `rules` are further SBPL rules.
/// `placed` are the secret files a rule finds by where they are: no command reads them, or moves
/// them or a directory between them and `root`. Seatbelt applies the last rule that matches, so
/// all of these end the profile.
struct NameGuardEnforcer {
    inner: Arc<dyn SandboxEnforcer>,
    root: PathBuf,
    guarded: Vec<PathBuf>,
    rules: Vec<String>,
    placed: Vec<PathBuf>,
}

/// `path` as an SBPL string literal, escaped as adk-sandbox escapes the profile's own paths, so
/// no directory name can end the literal and add a directive.
///
/// # Errors
///
/// Returns `SandboxError::PolicyViolation` for a path that is not UTF-8.
fn sbpl_literal(path: &Path) -> Result<String, SandboxError> {
    let Some(path) = path.to_str() else {
        return Err(SandboxError::PolicyViolation(format!(
            "protected path '{}' is not valid UTF-8 and cannot be named in a Seatbelt profile; \
             rename it or the workspace directory",
            path.display()
        )));
    };
    let mut literal = String::from("\"");
    for ch in path.chars() {
        match ch {
            '\\' => literal.push_str("\\\\"),
            '"' => literal.push_str("\\\""),
            control if control.is_ascii_control() => {
                literal.push_str(&format!("\\x{:02x}", u32::from(control)));
            }
            other => literal.push(other),
        }
    }
    literal.push('"');
    Ok(literal)
}

impl SandboxEnforcer for NameGuardEnforcer {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn probe(&self) -> Result<(), SandboxError> {
        self.inner.probe()
    }

    fn network_support(&self) -> NetworkSupport {
        self.inner.network_support()
    }

    fn proxy_listener(&self) -> adk_sandbox::sandbox::ProxyListener {
        self.inner.proxy_listener()
    }

    fn wrap_command(
        &self,
        program: &OsStr,
        args: &[OsString],
        policy: &SandboxPolicy,
    ) -> Result<WrappedCommand, SandboxError> {
        let mut wrapped = self.inner.wrap_command(program, args, policy)?;
        let flag = wrapped.args.iter().position(|arg| arg == "-p");
        let Some(profile) = flag.and_then(|flag| wrapped.args.get_mut(flag + 1)) else {
            return Err(SandboxError::PolicyViolation(
                "the Seatbelt command carries no `-p` profile to add the protected-path rules to"
                    .to_string(),
            ));
        };
        let mut rules = profile.to_string_lossy().into_owned();
        for path in &self.guarded {
            rules.push_str(&format!("(deny file-write* (subpath {}))\n", sbpl_literal(path)?));
        }
        for rule in &self.rules {
            rules.push_str(rule);
            rules.push('\n');
        }
        for path in &self.placed {
            rules.push_str(&format!(
                "(deny {SBPL_SECRET_OPERATIONS} (subpath {}))\n",
                sbpl_literal(path)?
            ));
            for above in path.ancestors().skip(1).take_while(|above| *above != self.root) {
                rules.push_str(&format!(
                    "(deny file-write-unlink (literal {}))\n",
                    sbpl_literal(above)?
                ));
            }
        }
        *profile = OsString::from(rules);
        Ok(wrapped)
    }

    fn configure_command(
        &self,
        cmd: &mut tokio::process::Command,
        policy: &SandboxPolicy,
    ) -> Result<(), SandboxError> {
        self.inner.configure_command(cmd, policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeBwrap;

    impl SandboxEnforcer for FakeBwrap {
        fn name(&self) -> &str {
            "bubblewrap"
        }
        fn probe(&self) -> Result<(), SandboxError> {
            Ok(())
        }
        fn network_support(&self) -> NetworkSupport {
            NetworkSupport { denied: true, proxied: false }
        }

        fn wrap_command(
            &self,
            program: &OsStr,
            args: &[OsString],
            _policy: &SandboxPolicy,
        ) -> Result<WrappedCommand, SandboxError> {
            let mut wrapped: Vec<OsString> =
                ["--ro-bind", "/usr", "/usr", "--"].into_iter().map(OsString::from).collect();
            wrapped.push(program.to_owned());
            wrapped.extend_from_slice(args);
            Ok(WrappedCommand { program: "bwrap".into(), args: wrapped })
        }
    }

    #[test]
    fn bubblewrap_gets_symlinks_and_device_mounts_before_the_separator() {
        let enforcer = LinkingEnforcer {
            inner: Arc::new(FakeBwrap),
            links: vec![
                (OsString::from("usr/bin"), PathBuf::from("/bin")),
                (OsString::from("usr/lib64"), PathBuf::from("/lib64")),
            ],
            masked: vec![PathBuf::from("/ws/.env")],
        };
        let wrapped = enforcer
            .wrap_command(
                OsStr::new("sh"),
                &[OsString::from("-c"), OsString::from("true")],
                &SandboxPolicyBuilder::new().build(),
            )
            .unwrap();
        let args: Vec<String> =
            wrapped.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            [
                "--ro-bind",
                "/usr",
                "/usr",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--symlink",
                "usr/bin",
                "/bin",
                "--symlink",
                "usr/lib64",
                "/lib64",
                "--ro-bind",
                "/dev/null",
                "/ws/.env",
                "--",
                "sh",
                "-c",
                "true",
            ]
        );
    }

    /// The paths are absolute on the host: `/Users/me` on Unix, `C:/Users/me` on Windows,
    /// where a path without a drive is not absolute.
    #[test]
    fn path_directories_that_hold_home_or_the_workspace_are_not_granted() {
        let drive = if cfg!(windows) { "C:" } else { "" };
        let absolute = |path: &str| PathBuf::from(format!("{drive}{path}"));
        let home = absolute("/Users/me");
        let root = absolute("/Users/me/Developer/project");
        let grantable = |dir: &Path| path_dir_is_grantable(dir, Some(&home), &root);
        assert!(grantable(&absolute("/Users/me/.cargo/bin")));
        assert!(grantable(&absolute("/opt/homebrew/bin")));
        assert!(!grantable(&absolute("/Users/me/Developer")));
        assert!(!grantable(&absolute("/Users/me")));
        assert!(!grantable(&absolute("/Users")));
        assert!(!grantable(&absolute("/")));
        assert!(!grantable(Path::new("bin")));
        assert!(!grantable(&root));
        assert!(!grantable(&root.join("node_modules/.bin")));
    }

    #[test]
    fn agent_sockets_and_credentials_never_reach_the_sandbox() {
        for key in [
            "SSH_AUTH_SOCK",
            "ssh_agent_pid",
            "GPG_AGENT_INFO",
            "GITHUB_TOKEN",
            "MY_API_KEY",
            "DB_PASSWORD",
            "AWS_SECRET_ACCESS_KEY",
        ] {
            assert!(!passes_into_sandbox(key), "{key} would reach the sandbox");
        }
        for key in ["PATH", "LANG", "TERM", "CARGO_HOME"] {
            assert!(passes_into_sandbox(key), "{key} is needed in the sandbox");
        }
        let launcher = SandboxLauncher::new(OsSandboxConfig {
            read_toolchains: false,
            ..OsSandboxConfig::default()
        });
        let env =
            launcher.environment(&Workspace::new(".").allow_bash(true), Path::new("/scratch"));
        assert_eq!(env.get("HOME").map(String::as_str), Some("/scratch"));
        assert_eq!(env.get("TMPDIR").map(String::as_str), Some("/scratch"));
    }

    /// A toolchain home grants what its tools run from and never its credentials; a `PATH`
    /// directory under the home directory grants its programs, never its tree or a secret.
    #[cfg(unix)]
    #[test]
    fn toolchain_grants_leave_credentials_and_home_trees_out() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let file = |path: &str, text: &str, mode: u32| {
            let path = home.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        file(".cargo/bin/cargo", "", 0o755);
        file(".cargo/registry/index/entry", "", 0o644);
        file(".cargo/credentials.toml", "[registry]\ntoken = \"t\"\n", 0o600);
        file(".cargo/credentials", "[registry]\ntoken = \"t\"\n", 0o600);
        file(".cargo/config.toml", "[net]\noffline = true\n", 0o644);
        file(".cargo/advisory-db/entry", "", 0o644);
        file(".rustup/toolchains/stable/bin/rustc", "", 0o755);
        file(".rustup/settings.toml", "", 0o644);
        file(".rustup/downloads/partial", "", 0o644);
        file(".nvm/nvm.sh", "", 0o644);
        file(".nvm/versions/node/v22.0.0/bin/node", "", 0o755);
        file(".nvm/versions/node/v22.0.0/lib/entry", "", 0o644);
        file(".nvm/versions/node/v22.0.0/etc/npmrc", "//registry.npmjs.org/:_authToken=t", 0o644);
        file("Developer/project/.env", "KEY=1", 0o644);
        file("Developer/notes.txt", "", 0o644);
        file("Developer/build.sh", "", 0o755);
        file(".local/bin/tool", "", 0o755);
        file(".local/bin/.env", "KEY=1", 0o755);
        file(".local/bin/credentials.json", "{}", 0o755);
        file(".local/bin/data.json", "{}", 0o644);
        file(".local/share/linked/tool", "", 0o755);
        file(".ssh/id_ed25519", "", 0o755);
        symlink(home.join(".local/share/linked/tool"), home.join(".local/bin/linked")).unwrap();
        symlink(home.join(".ssh/id_ed25519"), home.join(".local/bin/key")).unwrap();
        let root = home.join("work/project");
        std::fs::create_dir_all(&root).unwrap();
        let path_var = std::env::join_paths(
            ["Developer", ".local/bin", ".cargo/bin"].map(|dir| home.join(dir)),
        )
        .unwrap();
        let path_var = path_var.to_str().unwrap();
        let under_home = |found: &Toolchains| -> Vec<PathBuf> {
            found
                .read
                .iter()
                .filter_map(|path| path.strip_prefix(&home).ok())
                .map(Path::to_path_buf)
                .collect()
        };

        let found = Toolchains::detect_in(Some(path_var), &root, Some(&home), |_| None);

        let expected: Vec<PathBuf> = [
            ".cargo/bin",
            ".cargo/config.toml",
            ".cargo/registry",
            ".local/bin/tool",
            ".local/share/linked/tool",
            ".nvm/nvm.sh",
            ".nvm/versions/node/v22.0.0/bin",
            ".nvm/versions/node/v22.0.0/lib",
            ".rustup/settings.toml",
            ".rustup/toolchains",
            "Developer/build.sh",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(under_home(&found), expected);
        let links: Vec<&(OsString, PathBuf)> =
            found.links.iter().filter(|(_, link)| link.starts_with(&home)).collect();
        assert_eq!(
            links,
            [&(
                home.join(".local/share/linked/tool").into_os_string(),
                home.join(".local/bin/linked")
            )]
        );
        let homes: Vec<(&str, PathBuf)> = found
            .env
            .iter()
            .filter(|(key, _)| {
                ["CARGO_HOME", "RUSTUP_HOME", "PYENV_ROOT", "NVM_DIR"].contains(&key.as_str())
            })
            .map(|(key, value)| (key.as_str(), PathBuf::from(value)))
            .collect();
        assert_eq!(
            homes,
            [
                ("CARGO_HOME", home.join(".cargo")),
                ("RUSTUP_HOME", home.join(".rustup")),
                ("NVM_DIR", home.join(".nvm")),
            ]
        );

        // Cargo stops on a configuration file it cannot read, so one with a token is left out.
        file(".cargo/config.toml", "[registry]\ntoken = \"t\"\n", 0o644);
        let found = Toolchains::detect_in(Some(path_var), &root, Some(&home), |_| None);
        assert!(!under_home(&found).contains(&PathBuf::from(".cargo/config.toml")));
    }

    /// Seatbelt under its own name, recording the profile `NameGuardEnforcer` extends.
    #[cfg(unix)]
    struct FakeSeatbelt;

    #[cfg(unix)]
    impl SandboxEnforcer for FakeSeatbelt {
        fn name(&self) -> &str {
            SEATBELT
        }
        fn probe(&self) -> Result<(), SandboxError> {
            Ok(())
        }
        fn network_support(&self) -> NetworkSupport {
            NetworkSupport { denied: true, proxied: false }
        }

        fn wrap_command(
            &self,
            program: &OsStr,
            args: &[OsString],
            _policy: &SandboxPolicy,
        ) -> Result<WrappedCommand, SandboxError> {
            let mut wrapped: Vec<OsString> =
                ["-p", "(version 1)\n(deny default)\n"].into_iter().map(OsString::from).collect();
            wrapped.push(program.to_owned());
            wrapped.extend_from_slice(args);
            Ok(WrappedCommand { program: "sandbox-exec".into(), args: wrapped })
        }
    }

    /// The root-level protected paths that do not exist or are links end the profile as write
    /// denials, escaped as SBPL literals; a read-only launcher needs none.
    #[cfg(unix)]
    #[test]
    fn seatbelt_refuses_writes_to_missing_and_symlinked_protected_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("we\"ird");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("AGENTS.md"), "a").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
        let launcher = SandboxLauncher::new(OsSandboxConfig {
            read_toolchains: false,
            enforcer: Some(Arc::new(FakeSeatbelt)),
            ..OsSandboxConfig::default()
        });
        assert!(launcher.guards_protected_names());
        // Secret files have a test of their own.
        let ws = Workspace::new(&root).exclude_globs([]);
        let enforcer: Arc<dyn SandboxEnforcer> = Arc::new(FakeSeatbelt);
        let policy = SandboxPolicyBuilder::new().build();
        let profile = |launcher: &SandboxLauncher| {
            let wrapped = launcher
                .command_enforcer(&enforcer, &policy, &ws, launcher.find(&ws).unwrap().unreadable)
                .wrap_command(OsStr::new("sh"), &[], &policy)
                .unwrap();
            wrapped.args[1].to_string_lossy().into_owned()
        };

        let escaped = root.display().to_string().replace('"', "\\\"");
        let pattern = sbpl_path_regex(&root.to_string_lossy());
        assert!(pattern.ends_with("/we.ird"), "{pattern}");
        let expected: String = [
            ".adk",
            ".skills",
            ".claude",
            ".cargo",
            "AGENT.md",
            "CLAUDE.md",
            "MEMORY.md",
            ".mcp.json",
            ".envrc",
            "lefthook.yml",
            "lefthook.yaml",
        ]
        .iter()
        .chain(GUARDED_NAMES)
        .map(|name| format!("(deny file-write* (subpath \"{escaped}/{name}\"))\n"))
        .chain(std::iter::once(format!(
            "(deny file-write* (require-all (regex #\"^{pattern}/(.*/)?\
             [.][mM][cC][pP][.][jJ][sS][oO][nN](/.*)?$\") (require-not (regex \
             #\"^{pattern}/(.*/)?(node_modules|target)/\"))))\n"
        )))
        .collect();
        assert_eq!(profile(&launcher), format!("(version 1)\n(deny default)\n{expected}"));
        assert_eq!(profile(&launcher.read_only()), "(version 1)\n(deny default)\n");
        let bwrap = SandboxLauncher::new(OsSandboxConfig {
            enforcer: Some(Arc::new(FakeBwrap)),
            ..OsSandboxConfig::default()
        });
        assert!(!bwrap.guards_protected_names());
    }

    /// Reads of the workspace's secret files are refused whatever the access, but for those the
    /// workspace lets commands read; a pattern Seatbelt cannot express exactly never widens that.
    #[cfg(unix)]
    #[test]
    fn seatbelt_refuses_reads_of_excluded_files_whatever_the_access() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("vault/prod")).unwrap();
        std::fs::write(root.join("vault/prod/token"), "x").unwrap();
        let ws = Workspace::new(&root)
            .exclude_globs([".env.*".to_string(), "vault/*/token".to_string()])
            .allow_bash_reads([".env.t?st".to_string(), ".env.[ab]".to_string()]);
        let enforcer: Arc<dyn SandboxEnforcer> = Arc::new(FakeSeatbelt);
        let launcher = SandboxLauncher::new(OsSandboxConfig {
            read_toolchains: false,
            enforcer: Some(enforcer.clone()),
            ..OsSandboxConfig::default()
        });
        let policy = SandboxPolicyBuilder::new().build();
        let pattern = sbpl_path_regex(&root.to_string_lossy());
        let shown = root.display();
        let readable: String = [
            "[eE][xX][aA][mM][pP][lL][eE]",
            "[sS][aA][mM][pP][lL][eE]",
            "[tT][eE][mM][pP][lL][aA][tT][eE]",
        ]
        .iter()
        .map(|name| format!("[.][eE][nN][vV][.]{name}"))
        .chain(["[cC][aA][cC][eE][rR][tT][.][pP][eE][mM]".to_string()])
        .chain(["[.][eE][nN][vV][.][tT][^/][sS][tT]".to_string()])
        .map(|name| format!(" (require-not (regex #\"^{pattern}/(.*/)?{name}(/.*)?$\"))"))
        .collect();
        let operations = "file-read-data file-write-unlink file-link";
        let expected = format!(
            "(deny {operations} (require-all (regex #\"^{pattern}/(.*/)?[.][eE][nN][vV][.][^/]*\
             (/.*)?$\"){readable}))\n\
             (deny {operations} (require-all (regex #\"^{pattern}/[vV][aA][uU][lL][tT]/[^/]*/\
             [tT][oO][kK][eE][nN]$\"){readable}))\n\
             (deny {operations} (subpath \"{shown}/vault/prod/token\"))\n\
             (deny file-write-unlink (literal \"{shown}/vault/prod\"))\n\
             (deny file-write-unlink (literal \"{shown}/vault\"))\n"
        );
        for launcher in [launcher.read_only(), launcher] {
            let wrapped = launcher
                .command_enforcer(&enforcer, &policy, &ws, launcher.find(&ws).unwrap().unreadable)
                .wrap_command(OsStr::new("sh"), &[], &policy)
                .unwrap();
            let profile = wrapped.args[1].to_string_lossy().into_owned();
            assert!(profile.ends_with(&expected), "{profile}\n\nexpected\n{expected}");
        }
    }

    /// bubblewrap takes 9000 arguments. The mounts of a workspace fit, the directories that
    /// hold the most files standing for them, and each covered file is a read-only grant too,
    /// which keeps the directories above it in place.
    #[test]
    fn bubblewrap_mounts_fit_its_command_line_and_keep_what_they_cover_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let enforcer: Arc<dyn SandboxEnforcer> = Arc::new(FakeBwrap);
        let launcher = SandboxLauncher::new(OsSandboxConfig {
            read_toolchains: false,
            enforcer: Some(enforcer.clone()),
            ..OsSandboxConfig::default()
        });
        let ws = Workspace::new(&root);
        let write = |path: String| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        };
        write("app/.env".into());
        write("app/AGENTS.md".into());
        let found = launcher.find(&ws).unwrap();
        assert_eq!(found.present, [root.join("app/.env"), root.join("app/AGENTS.md")]);
        assert_eq!(launcher.whole_directories(&root), None);

        for file in 0..1_500 {
            write(format!("tls/certs/{file}.pem"));
            write(format!("tls/few/{}.pem", file % 3));
            write(format!("docs/{file}/AGENTS.md"));
        }
        let ProtectedPaths { present, unreadable, .. } = launcher.find(&ws).unwrap();
        let covered: Vec<&PathBuf> = unreadable.iter().map(|found| &found.path).collect();
        assert!(covered.contains(&&root.join("app/.env")), "{covered:?}");
        assert!(covered.contains(&&root.join("tls/certs")), "{covered:?}");
        assert!(covered.contains(&&root.join("tls/few/1.pem")), "{covered:?}");
        assert!(present.contains(&root.join("tls/certs")) && present.contains(&root.join("docs")));
        // The result of a command says which directories that took along.
        let note = launcher.read_only().whole_directories(&root).unwrap();
        assert!(note.contains("cannot write anywhere in them: docs."), "{note}");
        assert!(note.contains("cannot read or write anything in them: tls/certs."), "{note}");
        let policy = launcher.policy_with(&ws, &root, present.clone());
        let wrapped = launcher
            .command_enforcer(&enforcer, &policy, &ws, unreadable)
            .wrap_command(OsStr::new("sh"), &[], &policy)
            .unwrap();
        // A bind takes three, and each directory above may need one.
        assert!(wrapped.args.len() + 6 * present.len() < 9_000, "{}", present.len());

        for file in 0..1_500 {
            write(format!("{file}.key"));
        }
        let refused = launcher.find(&ws).unwrap_err();
        assert!(refused.contains("sandbox_reads"), "{refused}");
        assert!(launcher.find(&ws.allow_bash_reads(["*.key".to_string()])).is_ok());
    }

    /// The place for a second cover would have to be made inside the first, which is empty and
    /// read-only.
    #[cfg(unix)]
    #[test]
    fn a_secret_file_under_a_covered_directory_gets_no_cover_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for file in ["secrets/dev.env", "secrets/deep/other.env", "secrets-too/.env"] {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::os::unix::fs::symlink("secrets/dev.env", root.join(".env")).unwrap();
        let launcher = SandboxLauncher::new(OsSandboxConfig {
            enforcer: Some(Arc::new(FakeBwrap)),
            ..OsSandboxConfig::default()
        });
        let ws = Workspace::new(&root).exclude_globs([".env".to_string(), "secrets".to_string()]);
        let covered: Vec<PathBuf> =
            launcher.find(&ws).unwrap().unreadable.into_iter().map(|found| found.path).collect();
        assert_eq!(covered, [root.join("secrets"), root.join("secrets-too/.env")]);
    }

    #[test]
    fn a_glob_becomes_a_regular_expression_that_never_matches_less() {
        for (glob, regex, exact) in [
            ("*.pem", "[^/]*[.][pP][eE][mM]", true),
            ("id_rsa*", "[iI][dD][_][rR][sS][aA][^/]*", true),
            ("a/**/b?", "[aA]/(.*/)?[bB][^/]", true),
            ("vault/**", "[vV][aA][uU][lL][tT]/.*", true),
            ("**/x", "(.*/)?[xX]", true),
            ("k[!]a]y", "[kK][^/][yY]", false),
            ("[unclosed", ".[uU][nN][cC][lL][oO][sS][eE][dD]", false),
            ("clé", "[cC][lL][^/]*", false),
        ] {
            assert_eq!(sbpl_glob_regex(glob), (regex.to_string(), exact), "{glob}");
        }
    }

    /// A rule granted while secret files were refused does not match once some are readable.
    #[test]
    fn the_workspace_digest_changes_with_what_commands_may_read() {
        let launcher = SandboxLauncher::new(OsSandboxConfig {
            enforcer: Some(Arc::new(FakeBwrap)),
            ..OsSandboxConfig::default()
        });
        let ws = Workspace::new(".");
        assert_eq!(launcher.workspace_digest(&ws), launcher.profile_digest());
        let opened = launcher.workspace_digest(&ws.clone().allow_bash_reads([".env".to_string()]));
        assert_ne!(opened, launcher.profile_digest());
        assert_ne!(launcher.workspace_digest(&ws.exclude_globs([])), opened);
    }
}
