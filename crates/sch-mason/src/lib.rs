use anyhow::{Context, Result, bail};
use sch_core::acquire_named_lock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tracing::{info, warn};

mod archive;
mod doctor;
mod error;
mod toolchain;

pub use doctor::{DoctorReport, LspState, LspStatus, ToolchainStatus};
pub use error::MasonError;
pub use toolchain::Toolchain;
mod github_asset;
#[cfg(test)]
mod test_support;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

pub const MASON_REGISTRY_ZIP_URL: &str =
    "https://github.com/mason-org/mason-registry/releases/latest/download/registry.json.zip";
pub const MASON_REGISTRY_CHECKSUM_URL: &str =
    "https://github.com/mason-org/mason-registry/releases/latest/download/checksums.txt";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasonRegistryEntry {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    pub source: MasonSource,
    #[serde(default)]
    pub bin: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasonSource {
    pub id: String,
    #[serde(default)]
    pub asset: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPackageInfo {
    pub name: String,
    pub version: String,
    pub purl: String,
    pub bins: BTreeMap<String, String>,
    pub install_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasonStatus {
    pub mason_root: PathBuf,
    pub bin_dir: PathBuf,
    pub installed: Vec<String>,
    pub registry_cached: bool,
}

pub const INSTALL_TIMEOUT_ENV: &str = "SCHEHERAZADE_INSTALL_TIMEOUT_SECS";
const DEFAULT_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a timed-out installer gets to exit after SIGTERM before its process group is killed outright.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
/// Installer stderr kept for error messages; the rest is drained and dropped so a chatty child never blocks.
const STDERR_TAIL_BYTES: usize = 16 * 1024;

fn parse_install_timeout(raw: Option<&str>) -> Result<Duration> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_INSTALL_TIMEOUT);
    };
    match raw.trim().parse::<u64>() {
        Ok(secs) if secs > 0 => Ok(Duration::from_secs(secs)),
        _ => bail!("{INSTALL_TIMEOUT_ENV} must be a positive whole number of seconds, got '{raw}'"),
    }
}

/// Time limit shared by every step of one install (toolchain subprocesses and the release download).
struct InstallBudget<'a> {
    package: &'a str,
    limit: Duration,
    deadline: tokio::time::Instant,
}

impl InstallBudget<'_> {
    fn timed_out(&self) -> MasonError {
        MasonError::InstallTimeout {
            package: self.package.to_string(),
            secs: self.limit.as_secs_f64().ceil() as u64,
        }
    }
}

/// Keep only the last `keep` bytes of a pipe while reading it to the end.
async fn drain_tail<R: tokio::io::AsyncRead + Unpin>(reader: Option<R>, keep: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let Some(mut reader) = reader else {
        return Vec::new();
    };
    let mut tail = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => return tail,
            Ok(n) => {
                tail.extend_from_slice(&chunk[..n]);
                if tail.len() > keep {
                    tail.drain(..tail.len() - keep);
                }
            }
        }
    }
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, signal: i32) {
    // SAFETY: killpg only delivers a signal. `pgid` is the id of a process group this process created by
    // spawning the installer with `process_group(0)`, so no unrelated process is addressed.
    unsafe {
        libc::killpg(pgid as libc::pid_t, signal);
    }
}

/// Stop an installer that ran out of time: SIGTERM its process group, give it [`TERMINATE_GRACE`] to exit,
/// then SIGKILL the group and reap the direct child. Only the group this install spawned is signalled.
async fn terminate_installer(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pgid) = child.id() {
        signal_process_group(pgid, libc::SIGTERM);
        let _ = tokio::time::timeout(TERMINATE_GRACE, child.wait()).await;
        signal_process_group(pgid, libc::SIGKILL);
    }
    let _ = child.kill().await;
}

/// Default language server per language: `(language, mason package, executable)`.
pub(crate) const DEFAULT_LSPS: [(&str, &str, &str); 14] = [
    ("rust", "rust-analyzer", "rust-analyzer"),
    ("python", "pyright", "pyright-langserver"),
    (
        "typescript",
        "typescript-language-server",
        "typescript-language-server",
    ),
    (
        "tsx",
        "typescript-language-server",
        "typescript-language-server",
    ),
    (
        "javascript",
        "typescript-language-server",
        "typescript-language-server",
    ),
    (
        "jsx",
        "typescript-language-server",
        "typescript-language-server",
    ),
    ("go", "gopls", "gopls"),
    ("c", "clangd", "clangd"),
    ("cpp", "clangd", "clangd"),
    ("lua", "lua-language-server", "lua-language-server"),
    ("yaml", "yaml-language-server", "yaml-language-server"),
    ("yml", "yaml-language-server", "yaml-language-server"),
    ("json", "json-lsp", "vscode-json-language-server"),
    ("shell", "bash-language-server", "bash-language-server"),
];

pub struct MasonManager {
    pub root: PathBuf,
    install_timeout: Duration,
    /// Directories searched for installer executables (npm, python3, go, cargo); `None` means the process `PATH`.
    search_path: Option<Vec<PathBuf>>,
}

/// Spawn `path --version` and report whether it stayed up or exited cleanly. A binary that exits
/// with a failure inside the probe window (a rustup proxy whose component is missing) is not installed.
fn binary_runs(path: &Path) -> bool {
    let Ok(mut child) = std::process::Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return true;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(_) => return false,
        }
    }
}

/// `~/.cargo/bin/<tool>` entries are links to `rustup`; they exist even when the component is not installed.
fn is_rustup_proxy(path: &Path) -> bool {
    fs::canonicalize(path)
        .ok()
        .and_then(|real| real.file_name().map(|n| n == "rustup"))
        .unwrap_or(false)
}

/// First `dir/exe` that is a file and, when it is a rustup proxy, actually runs: `~/.cargo/bin/rust-analyzer`
/// exists even when the component is not installed, and must not stop the mason install from triggering.
fn find_in_dirs(exe: &str, dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    dirs.into_iter().map(|dir| dir.join(exe)).find(|candidate| {
        candidate.is_file() && (!is_rustup_proxy(candidate) || binary_runs(candidate))
    })
}

/// Actionable text for registry sources the installer cannot fetch itself (source types without an
/// installer, and GitHub packages that are built from source instead of shipping release assets).
fn unsupported_source_hint(pkg_name: &str, purl: &str) -> String {
    let route = if pkg_name == "rust-analyzer" {
        "run `rustup component add rust-analyzer`".to_string()
    } else {
        format!("install {pkg_name} with your system package manager and put it on PATH")
    };
    format!("{purl} is a source the mason installer cannot fetch; {route}")
}

impl MasonManager {
    pub fn new(root: PathBuf) -> Self {
        let install_timeout =
            parse_install_timeout(std::env::var(INSTALL_TIMEOUT_ENV).ok().as_deref())
                .unwrap_or_else(|e| {
                    warn!(
                        "{e:#}; using the default of {}s",
                        DEFAULT_INSTALL_TIMEOUT.as_secs()
                    );
                    DEFAULT_INSTALL_TIMEOUT
                });
        Self {
            root,
            install_timeout,
            search_path: None,
        }
    }

    /// Limit for one whole install (default 10 minutes, overridable with `SCHEHERAZADE_INSTALL_TIMEOUT_SECS`).
    pub fn with_install_timeout(mut self, limit: Duration) -> Self {
        self.install_timeout = limit;
        self
    }

    /// Search `dirs` instead of the process `PATH` for installer executables; the installers run with that `PATH`.
    pub fn with_search_path(mut self, dirs: Vec<PathBuf>) -> Self {
        self.search_path = Some(dirs);
        self
    }

    fn search_dirs(&self) -> Vec<PathBuf> {
        match &self.search_path {
            Some(dirs) => dirs.clone(),
            None => std::env::var_os("PATH")
                .map(|p| std::env::split_paths(&p).collect())
                .unwrap_or_default(),
        }
    }

    /// Absolute path of `tool` once [`Toolchain::check`] has proven it exists.
    fn tool_program(&self, tool: Toolchain) -> PathBuf {
        toolchain::find_executable(tool.executable(), &self.search_dirs())
            .unwrap_or_else(|| PathBuf::from(tool.executable()))
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    pub fn packages_dir(&self) -> PathBuf {
        self.root.join("packages")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.root.join("staging")
    }

    pub fn registry_cache_path(&self) -> PathBuf {
        self.root
            .join("registries")
            .join("github")
            .join("mason-org")
            .join("mason-registry")
            .join("registry.json")
    }

    pub fn mason_el_index_path(&self) -> PathBuf {
        self.packages_dir().join("index")
    }

    pub fn default_lsp_for_lang(lang: &str) -> Option<(&'static str, &'static str)> {
        DEFAULT_LSPS
            .iter()
            .find(|(l, _, _)| *l == lang)
            .map(|(_, package, exe)| (*package, *exe))
    }

    /// Only list packages that have a valid `mason-receipt.json` (never half-staged dirs).
    pub fn status(&self) -> MasonStatus {
        let mut installed = Vec::new();
        if let Ok(entries) = fs::read_dir(self.packages_dir()) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir()
                    && p.join("mason-receipt.json").is_file()
                    && let Some(name) = e.file_name().to_str()
                {
                    installed.push(name.to_string());
                }
            }
        }
        installed.sort();
        MasonStatus {
            mason_root: self.root.clone(),
            bin_dir: self.bin_dir(),
            installed,
            registry_cached: self.registry_cache_path().exists(),
        }
    }

    pub fn find_existing_binary(&self, exe: &str) -> Option<PathBuf> {
        let mason_bin = self.bin_dir().join(exe);
        if mason_bin.exists() {
            return Some(mason_bin);
        }
        find_in_dirs(exe, self.search_dirs())
    }

    pub async fn sync_registry(&self) -> Result<Vec<MasonRegistryEntry>> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("scheherazade-mason/", env!("CARGO_PKG_VERSION")))
            .build()?;

        let zip_bytes = client
            .get(MASON_REGISTRY_ZIP_URL)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;

        if let Ok(resp) = client.get(MASON_REGISTRY_CHECKSUM_URL).send().await
            && let Ok(text) = resp.text().await
            && let Some(expected) = text
                .lines()
                .find(|l| l.contains("registry.json.zip"))
                .and_then(|l| l.split_whitespace().next())
        {
            let actual = hex::encode(Sha256::digest(&zip_bytes));
            if actual != expected {
                bail!("mason-registry SHA-256 mismatch: expected {expected}, got {actual}");
            }
        }

        let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))?;
        let mut json_str = String::new();
        archive
            .by_name("registry.json")
            .context("registry.json missing in zip")?
            .read_to_string(&mut json_str)?;

        let cache = self.registry_cache_path();
        if let Some(parent) = cache.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&cache, &json_str)?;

        let entries: Vec<MasonRegistryEntry> = serde_json::from_str(&json_str)?;
        Ok(entries)
    }

    pub async fn load_registry(&self) -> Result<Vec<MasonRegistryEntry>> {
        let cache = self.registry_cache_path();
        if cache.exists() {
            let txt = fs::read_to_string(&cache)?;
            if let Ok(entries) = serde_json::from_str::<Vec<MasonRegistryEntry>>(&txt) {
                return Ok(entries);
            }
        }
        self.sync_registry().await
    }

    pub async fn resolve_or_install_for_lang(&self, lang: &str) -> Result<PathBuf> {
        let (pkg_name, exe_name) = Self::default_lsp_for_lang(lang)
            .with_context(|| format!("no default mason LSP mapping for language '{lang}'"))?;

        if let Some(existing) = self.find_existing_binary(exe_name) {
            return Ok(existing);
        }

        info!(
            package = pkg_name,
            lang = lang,
            "auto-installing LSP via mason-registry"
        );
        let info = self.install_package(pkg_name).await?;
        if let Some(rel) = info.bins.get(exe_name) {
            let p = self.bin_dir().join(exe_name);
            if p.exists() {
                return Ok(p);
            }
            return Ok(info.install_dir.join(rel));
        }
        self.find_existing_binary(exe_name)
            .with_context(|| format!("installed {pkg_name} but binary {exe_name} not found"))
    }

    /// Run an installer command with stdin detached and stdout/stderr captured so MCP JSON-RPC stdout is NEVER polluted.
    async fn run_isolated_cmd(
        &self,
        budget: &InstallBudget<'_>,
        program: &Path,
        args: &[&str],
        envs: &[(&str, String)],
    ) -> Result<()> {
        let program_name = program.display();
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Own process group: a timeout then stops npm/go/pip together with the node/compiler children they spawn.
        #[cfg(unix)]
        cmd.process_group(0);
        if let Some(dirs) = &self.search_path {
            let joined = std::env::join_paths(dirs).context("join installer search path")?;
            cmd.env("PATH", joined);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to execute {program_name}"))?;
        let stdout = tokio::spawn(drain_tail(child.stdout.take(), 0));
        let stderr = tokio::spawn(drain_tail(child.stderr.take(), STDERR_TAIL_BYTES));
        let status = match tokio::time::timeout_at(budget.deadline, child.wait()).await {
            Ok(waited) => waited.with_context(|| format!("failed to wait for {program_name}"))?,
            Err(_) => {
                terminate_installer(&mut child).await;
                stdout.abort();
                stderr.abort();
                return Err(budget.timed_out().into());
            }
        };
        let _ = stdout.await;
        let stderr = stderr.await.unwrap_or_default();
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr);
            bail!(
                "{program_name} {:?} failed ({status}): {}",
                args,
                stderr.lines().take(5).collect::<Vec<_>>().join(" | ")
            );
        }
        Ok(())
    }

    /// Fail fast, without staging anything, when the toolchain the package's installer needs is missing.
    pub async fn preflight_package(&self, pkg_name: &str) -> Result<()> {
        let entries = self.load_registry().await?;
        let entry = entries
            .iter()
            .find(|e| e.name == pkg_name)
            .with_context(|| format!("package '{pkg_name}' not found in mason-registry"))?;
        if let Some(tool) = Toolchain::for_purl(&entry.source.id) {
            tool.check(pkg_name, &self.search_dirs()).await?;
        }
        Ok(())
    }

    /// Install a Mason package into a staging dir first, validate executables, then atomically promote
    /// under an advisory lock so concurrent installs never corrupt shared Neovim/Emacs Mason state.
    pub async fn install_package(&self, pkg_name: &str) -> Result<InstalledPackageInfo> {
        self.install_package_from(pkg_name, github_asset::GITHUB_BASE_URL)
            .await
    }

    /// [`Self::install_package`] with the host serving GitHub release downloads made explicit (tests point it
    /// at a local server).
    async fn install_package_from(
        &self,
        pkg_name: &str,
        github_base: &str,
    ) -> Result<InstalledPackageInfo> {
        let budget = InstallBudget {
            package: pkg_name,
            limit: self.install_timeout,
            deadline: tokio::time::Instant::now() + self.install_timeout,
        };
        let entries = self.load_registry().await?;
        let entry = entries
            .into_iter()
            .find(|e| e.name == pkg_name)
            .with_context(|| format!("package '{pkg_name}' not found in mason-registry"))?;

        let purl = &entry.source.id;
        let github_assets = if purl.starts_with("pkg:github/") {
            let Some(raw_assets) = &entry.source.asset else {
                bail!("{pkg_name}: {}", unsupported_source_hint(pkg_name, purl));
            };
            let assets = github_asset::parse_assets(raw_assets)
                .with_context(|| format!("{pkg_name}: {purl}"))?;
            let host = github_asset::HostTarget::current()?;
            let chosen = github_asset::select_asset(&assets, &host)
                .with_context(|| format!("{pkg_name}: {purl}"))?
                .clone();
            Some(chosen)
        } else {
            None
        };

        if let Some(tool) = Toolchain::for_purl(purl) {
            tool.check(pkg_name, &self.search_dirs()).await?;
        }

        fs::create_dir_all(self.staging_dir())?;
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir =
            self.staging_dir()
                .join(format!("{}-{}-{seq}", entry.name, std::process::id()));
        if stage_dir.exists() {
            let _ = fs::remove_dir_all(&stage_dir);
        }
        fs::create_dir_all(&stage_dir)?;

        let version = purl
            .split('@')
            .nth(1)
            .unwrap_or("latest")
            .split('?')
            .next()
            .unwrap_or("latest")
            .to_string();

        let mut bins = entry.bin.clone();
        let install_res: Result<()> = if let Some(asset) = &github_assets {
            match github_asset::GithubPurl::parse(purl) {
                Ok(parsed) => {
                    match tokio::time::timeout_at(
                        budget.deadline,
                        github_asset::install_asset(
                            github_base,
                            &parsed,
                            asset,
                            &entry.bin,
                            &stage_dir,
                        ),
                    )
                    .await
                    {
                        Ok(installed) => installed.map(|rendered| bins = rendered),
                        Err(_) => Err(budget.timed_out().into()),
                    }
                }
                Err(e) => Err(e),
            }
        } else if let Some(rest) = purl.strip_prefix("pkg:npm/") {
            let spec = rest.split('?').next().unwrap_or(rest).replace("%40", "@");
            let stage_s = stage_dir.to_string_lossy().to_string();
            self.run_isolated_cmd(
                &budget,
                &self.tool_program(Toolchain::Npm),
                &["install", "--prefix", &stage_s, &spec],
                &[],
            )
            .await
        } else if let Some(rest) = purl.strip_prefix("pkg:pypi/") {
            let spec = rest.split('?').next().unwrap_or(rest).replace('@', "==");
            let venv = stage_dir.join("venv");
            let venv_s = venv.to_string_lossy().to_string();
            self.run_isolated_cmd(
                &budget,
                &self.tool_program(Toolchain::Python),
                &["-m", "venv", &venv_s],
                &[],
            )
            .await?;
            let pip = if cfg!(windows) {
                venv.join("Scripts").join("pip.exe")
            } else {
                venv.join("bin").join("pip")
            };
            self.run_isolated_cmd(&budget, &pip, &["install", "--no-input", &spec], &[])
                .await
        } else if let Some(rest) = purl.strip_prefix("pkg:cargo/") {
            let crate_name = rest.split('@').next().unwrap_or(rest);
            let stage_s = stage_dir.to_string_lossy().to_string();
            if version != "latest" {
                self.run_isolated_cmd(
                    &budget,
                    &self.tool_program(Toolchain::Cargo),
                    &[
                        "install",
                        "--root",
                        &stage_s,
                        "--version",
                        &version,
                        crate_name,
                    ],
                    &[],
                )
                .await
            } else {
                self.run_isolated_cmd(
                    &budget,
                    &self.tool_program(Toolchain::Cargo),
                    &["install", "--root", &stage_s, crate_name],
                    &[],
                )
                .await
            }
        } else if let Some(rest) = purl.strip_prefix("pkg:golang/") {
            let mod_spec = rest.split('?').next().unwrap_or(rest);
            let gobin = stage_dir.join("bin").to_string_lossy().to_string();
            self.run_isolated_cmd(
                &budget,
                &self.tool_program(Toolchain::Go),
                &["install", mod_spec],
                &[("GOBIN", gobin)],
            )
            .await
        } else {
            Err(anyhow::anyhow!(
                "unsupported Mason PURL scheme: {}",
                unsupported_source_hint(pkg_name, purl)
            ))
        };

        if let Err(e) = install_res {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(e);
        }

        // Verify staged binaries exist before touching live packages/ or bin/
        for (bin_name, raw_target) in &bins {
            let rel_target = resolve_bin_target_path(raw_target);
            if !stage_dir.join(&rel_target).exists() {
                let _ = fs::remove_dir_all(&stage_dir);
                bail!(
                    "staged package '{pkg_name}' missing expected binary '{bin_name}' at '{rel_target}'"
                );
            }
        }

        let _lock = acquire_named_lock("mason", &self.root)?;
        fs::create_dir_all(self.packages_dir())?;
        let pkg_dir = self.packages_dir().join(&entry.name);
        let backup_dir =
            self.staging_dir()
                .join(format!("{}.bak-{}-{seq}", entry.name, std::process::id()));
        if backup_dir.exists() {
            let _ = fs::remove_dir_all(&backup_dir);
        }
        let had_existing = pkg_dir.exists();
        if had_existing {
            fs::rename(&pkg_dir, &backup_dir)?;
        }
        if let Err(e) = fs::rename(&stage_dir, &pkg_dir) {
            if had_existing {
                let _ = fs::rename(&backup_dir, &pkg_dir);
            }
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(e.into());
        }

        let info = InstalledPackageInfo {
            name: entry.name.clone(),
            version,
            purl: entry.source.id.clone(),
            bins,
            install_dir: pkg_dir.clone(),
        };
        // Call unlocked helper while holding `_lock` (prevents self-deadlock on same flock)
        if let Err(e) = self.finalize_dual_metadata_unlocked(&info) {
            let _ = fs::remove_dir_all(&pkg_dir);
            if had_existing {
                let _ = fs::rename(&backup_dir, &pkg_dir);
            }
            return Err(e);
        }
        if had_existing {
            let _ = fs::remove_dir_all(&backup_dir);
        }
        Ok(info)
    }

    /// Link executables into `bin/` (only after confirming target exists!) and atomically write BOTH
    /// `mason.nvim` (`mason-receipt.json`) and `mason.el` (`packages/index`) under shared Mason lock.
    pub fn finalize_dual_metadata(&self, info: &InstalledPackageInfo) -> Result<()> {
        let _lock = acquire_named_lock("mason", &self.root)?;
        self.finalize_dual_metadata_unlocked(info)
    }

    fn finalize_dual_metadata_unlocked(&self, info: &InstalledPackageInfo) -> Result<()> {
        fs::create_dir_all(self.bin_dir())?;
        fs::create_dir_all(&info.install_dir)?;

        // Validate every declared binary target BEFORE modifying any existing symlink or writing receipt
        let mut verified_targets = Vec::new();
        for (bin_name, raw_target) in &info.bins {
            let rel_target = resolve_bin_target_path(raw_target);
            let target_abs = info.install_dir.join(&rel_target);
            if !target_abs.exists() {
                bail!(
                    "cannot finalize '{}': target binary '{}' does not exist",
                    info.name,
                    target_abs.display()
                );
            }
            verified_targets.push((bin_name.clone(), target_abs));
        }

        // 1. Atomically replace symlinks in shared bin/
        for (bin_name, target_abs) in verified_targets {
            let link_path = self.bin_dir().join(&bin_name);
            let tmp_link = self
                .bin_dir()
                .join(format!(".{bin_name}.tmp-{}", std::process::id()));
            if tmp_link.symlink_metadata().is_ok() {
                let _ = fs::remove_file(&tmp_link);
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&target_abs, &tmp_link)?;
                fs::rename(&tmp_link, &link_path)?;
            }
            #[cfg(windows)]
            {
                let owner_path = bin_owner_path(&self.bin_dir(), &bin_name);
                let prev_owner = match fs::read_to_string(&owner_path) {
                    Ok(s) => Some(s),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => {
                        return Err(e).with_context(|| {
                            format!(
                                "failed to read existing mason owner marker '{}'",
                                owner_path.display()
                            )
                        });
                    }
                };
                let owner_tmp = self
                    .bin_dir()
                    .join(format!(".{bin_name}.owner.tmp-{}", std::process::id()));
                fs::copy(&target_abs, &tmp_link)?;
                fs::write(&owner_tmp, &info.name)?;
                // Commit owner marker first, then replace binary; roll back owner marker if binary rename fails
                fs::rename(&owner_tmp, &owner_path)?;
                if let Err(e) = fs::rename(&tmp_link, &link_path) {
                    let _ = fs::remove_file(&tmp_link);
                    let rollback_res = if let Some(old) = prev_owner {
                        fs::write(&owner_path, old)
                    } else {
                        fs::remove_file(&owner_path)
                    };
                    if let Err(rb_err) = rollback_res {
                        bail!(
                            "failed to replace mason binary '{}': {e}; additionally failed to roll back owner marker '{}': {rb_err}",
                            link_path.display(),
                            owner_path.display()
                        );
                    }
                    return Err(e.into());
                }
            }
        }

        // 2. Atomically write mason.nvim compatible mason-receipt.json
        let receipt = serde_json::json!({
            "schema_version": "1.1",
            "name": info.name,
            "primary_source": {
                "type": "registry+v1",
                "id": info.purl,
                "version": info.version
            },
            "links": {
                "bin": info.bins
            },
            "managed_by": "scheherazade"
        });
        let receipt_path = info.install_dir.join("mason-receipt.json");
        let tmp_receipt = info.install_dir.join(".mason-receipt.json.tmp");
        fs::write(&tmp_receipt, serde_json::to_string_pretty(&receipt)?)?;
        fs::rename(&tmp_receipt, &receipt_path)?;

        // 3. Atomically update mason.el compatible packages/index (Elisp prin1 hash-table)
        self.rebuild_mason_el_index(Some(info))?;
        Ok(())
    }

    /// Returns existing package metadata immediately if already installed with valid
    /// owned executable bins, otherwise installs the package from the Mason registry.
    pub async fn ensure_package(&self, pkg_name: &str) -> Result<InstalledPackageInfo> {
        validate_single_normal_name("package", pkg_name)?;
        if let Some(existing) = self.verified_installed_package(pkg_name) {
            return Ok(existing);
        }
        self.install_package(pkg_name).await
    }

    /// Refreshes the Mason registry cache and reinstalls `pkg_name` to its latest version.
    pub async fn upgrade_package(&self, pkg_name: &str) -> Result<InstalledPackageInfo> {
        validate_single_normal_name("package", pkg_name)?;
        self.sync_registry().await?;
        self.install_package(pkg_name).await
    }

    /// Uninstalls `pkg_name`, removes ONLY bin symlinks owned by `pkg_name`, and atomically
    /// rebuilds `packages/index`. Rejects invalid names or directories without a matching receipt.
    pub fn uninstall_package(&self, pkg_name: &str) -> Result<bool> {
        validate_single_normal_name("package", pkg_name)?;
        let _lock = acquire_named_lock("mason", &self.root)?;
        let pkg_dir = self.packages_dir().join(pkg_name);
        if !pkg_dir.exists() {
            return Ok(false);
        }
        let info = self.read_installed_package(pkg_name).ok_or_else(|| {
            anyhow::anyhow!(
                "refusing to uninstall '{pkg_name}': missing or unreadable mason-receipt.json"
            )
        })?;
        if info.name != pkg_name {
            bail!(
                "refusing to uninstall '{pkg_name}': receipt name '{}' does not match",
                info.name
            );
        }
        let canon_pkg = fs::canonicalize(&pkg_dir)?;
        for bin_name in info.bins.keys() {
            validate_single_normal_name("binary", bin_name)?;
            let link_path = self.bin_dir().join(bin_name);
            let Ok(meta) = link_path.symlink_metadata() else {
                continue;
            };
            // Only remove bin entry actually owned by THIS package (symlink on Unix, or owner marker on Windows)
            let owned = if meta.file_type().is_symlink() {
                is_symlink_owned_by_pkg(&link_path, &canon_pkg)
            } else {
                #[cfg(windows)]
                {
                    is_copied_bin_owned_by_pkg(&self.bin_dir(), bin_name, pkg_name)?
                }
                #[cfg(not(windows))]
                {
                    false
                }
            };
            if owned {
                fs::remove_file(&link_path).with_context(|| {
                    format!("failed to remove mason bin entry '{}'", link_path.display())
                })?;
                let owner_file = bin_owner_path(&self.bin_dir(), bin_name);
                if owner_file.exists() {
                    let _ = fs::remove_file(&owner_file);
                }
            }
        }
        fs::remove_dir_all(&pkg_dir)?;
        self.rebuild_mason_el_index(None)?;
        Ok(true)
    }

    fn verified_installed_package(&self, pkg_name: &str) -> Option<InstalledPackageInfo> {
        let info = self.read_installed_package(pkg_name)?;
        if info.name != pkg_name || info.bins.is_empty() {
            return None;
        }
        let canon_pkg = fs::canonicalize(&info.install_dir).ok()?;
        for bin_name in info.bins.keys() {
            if validate_single_normal_name("binary", bin_name).is_err() {
                return None;
            }
            let link_path = self.bin_dir().join(bin_name);
            let meta = link_path.symlink_metadata().ok()?;
            let owned = if meta.file_type().is_symlink() {
                is_symlink_owned_by_pkg(&link_path, &canon_pkg)
            } else {
                #[cfg(windows)]
                {
                    is_copied_bin_owned_by_pkg(&self.bin_dir(), bin_name, pkg_name).ok()?
                }
                #[cfg(not(windows))]
                {
                    false
                }
            };
            if !owned {
                return None;
            }
            let target_meta = fs::metadata(&link_path).ok()?;
            if !target_meta.is_file() {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if target_meta.permissions().mode() & 0o111 == 0 {
                    return None;
                }
            }
        }
        Some(info)
    }

    pub fn read_installed_package(&self, pkg_name: &str) -> Option<InstalledPackageInfo> {
        if validate_single_normal_name("package", pkg_name).is_err() {
            return None;
        }
        let install_dir = self.packages_dir().join(pkg_name);
        let receipt_path = install_dir.join("mason-receipt.json");
        let txt = fs::read_to_string(&receipt_path).ok()?;
        let val: serde_json::Value = serde_json::from_str(&txt).ok()?;
        let name = val.get("name")?.as_str()?.to_string();
        let version = val
            .pointer("/primary_source/version")
            .and_then(|v| v.as_str())
            .unwrap_or("latest")
            .to_string();
        let purl = val
            .pointer("/primary_source/id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut bins = BTreeMap::new();
        if let Some(obj) = val.pointer("/links/bin").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    bins.insert(k.clone(), s.to_string());
                }
            }
        }
        Some(InstalledPackageInfo {
            name,
            version,
            purl,
            install_dir,
            bins,
        })
    }

    fn rebuild_mason_el_index(&self, extra: Option<&InstalledPackageInfo>) -> Result<()> {
        let index_path = self.mason_el_index_path();
        let mut entries: BTreeMap<String, (String, BTreeMap<String, String>)> = BTreeMap::new();

        if let Ok(dirs) = fs::read_dir(self.packages_dir()) {
            for e in dirs.flatten() {
                let receipt_path = e.path().join("mason-receipt.json");
                if receipt_path.is_file()
                    && let Ok(txt) = fs::read_to_string(&receipt_path)
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
                {
                    let name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let ver = val
                        .pointer("/primary_source/version")
                        .and_then(|v| v.as_str())
                        .unwrap_or("latest")
                        .to_string();
                    let mut bins = BTreeMap::new();
                    if let Some(obj) = val.pointer("/links/bin").and_then(|v| v.as_object()) {
                        for (k, v) in obj {
                            if let Some(s) = v.as_str() {
                                bins.insert(k.clone(), s.to_string());
                            }
                        }
                    }
                    if !name.is_empty() {
                        entries.insert(name, (ver, bins));
                    }
                }
            }
        }
        if let Some(info) = extra {
            entries.insert(info.name.clone(), (info.version.clone(), info.bins.clone()));
        }

        let elisp = render_mason_el_index(&entries);
        let tmp_index = self
            .packages_dir()
            .join(format!(".index.tmp-{}", std::process::id()));
        fs::write(&tmp_index, elisp)?;
        fs::rename(&tmp_index, &index_path)?;
        Ok(())
    }
}

fn validate_single_normal_name(kind: &str, name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('.') {
        bail!("invalid mason {kind} name: '{name}'");
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => bail!("invalid mason {kind} name: '{name}'"),
    }
}

fn is_symlink_owned_by_pkg(link_path: &Path, canon_pkg: &Path) -> bool {
    let Ok(target) = fs::read_link(link_path) else {
        return false;
    };
    let resolved = if target.is_absolute() {
        target
    } else {
        link_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(target)
    };
    fs::canonicalize(&resolved)
        .map(|c| c.starts_with(canon_pkg))
        .unwrap_or(false)
}

fn bin_owner_path(bin_dir: &Path, bin_name: &str) -> PathBuf {
    bin_dir.join(format!(".{bin_name}.owner"))
}

#[cfg(windows)]
fn is_copied_bin_owned_by_pkg(bin_dir: &Path, bin_name: &str, pkg_name: &str) -> Result<bool> {
    let owner_path = bin_owner_path(bin_dir, bin_name);
    match fs::read_to_string(&owner_path) {
        Ok(s) => Ok(s.trim() == pkg_name),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| {
            format!(
                "failed to read mason owner marker '{}'",
                owner_path.display()
            )
        }),
    }
}

fn resolve_bin_target_path(raw: &str) -> String {
    if let Some(exe) = raw.strip_prefix("npm:") {
        format!("node_modules/.bin/{exe}")
    } else if let Some(exe) = raw.strip_prefix("pypi:") {
        format!("venv/bin/{exe}")
    } else if let Some(exe) = raw.strip_prefix("cargo:") {
        format!("bin/{exe}")
    } else if let Some(exe) = raw.strip_prefix("golang:") {
        format!("bin/{exe}")
    } else {
        raw.to_string()
    }
}

pub fn render_mason_el_index(
    entries: &BTreeMap<String, (String, BTreeMap<String, String>)>,
) -> String {
    let mut data_parts = Vec::new();
    for (name, (version, bins)) in entries {
        let bin_alist: Vec<String> = bins
            .iter()
            .map(|(k, v)| format!("(\"{}\" . \"{}\")", escape_elisp(k), escape_elisp(v)))
            .collect();
        data_parts.push(format!(
            "\"{}\" (:name \"{}\" :version \"{}\" :bin ({}))",
            escape_elisp(name),
            escape_elisp(name),
            escape_elisp(version),
            bin_alist.join(" ")
        ));
    }
    format!(
        "#s(hash-table size 65 test equal rehash-size 1.5 rehash-threshold 0.8125 data ({}))\n",
        data_parts.join(" ")
    )
}

fn escape_elisp(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::test_support::{script, script_spawn_guard};

    #[test]
    fn dual_metadata_writes_nvim_receipt_and_mason_el_index_and_preserves_existing_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf());
        let pkg_dir = mgr.packages_dir().join("pyright");
        let exe_dir = pkg_dir.join("node_modules").join(".bin");
        fs::create_dir_all(&exe_dir).unwrap();
        let fake_bin = exe_dir.join("pyright-langserver");
        fs::write(&fake_bin, "#!/bin/sh\necho ok\n").unwrap();

        let mut bins = BTreeMap::new();
        bins.insert("pyright-langserver".into(), "npm:pyright-langserver".into());
        let info = InstalledPackageInfo {
            name: "pyright".into(),
            version: "1.1.390".into(),
            purl: "pkg:npm/pyright@1.1.390".into(),
            bins: bins.clone(),
            install_dir: pkg_dir.clone(),
        };
        mgr.finalize_dual_metadata(&info).unwrap();

        assert!(pkg_dir.join("mason-receipt.json").exists());
        assert!(mgr.bin_dir().join("pyright-langserver").exists());

        // Attempting to finalize a broken package with missing binary MUST fail & preserve existing symlink
        let mut bad_bins = BTreeMap::new();
        bad_bins.insert("pyright-langserver".into(), "npm:missing-binary".into());
        let bad_info = InstalledPackageInfo {
            name: "pyright".into(),
            version: "2.0.0".into(),
            purl: "pkg:npm/pyright@2.0.0".into(),
            bins: bad_bins,
            install_dir: pkg_dir.clone(),
        };
        assert!(mgr.finalize_dual_metadata(&bad_info).is_err());
        assert!(mgr.bin_dir().join("pyright-langserver").exists());

        let el_index = fs::read_to_string(mgr.mason_el_index_path()).unwrap();
        assert!(el_index.starts_with("#s(hash-table"));
        assert!(el_index.contains("\"pyright\""));
        assert!(el_index.contains(":version \"1.1.390\""));
    }

    #[tokio::test]
    async fn ensure_and_uninstall_updates_bins_and_elisp_index() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf());
        let pkg_dir = mgr.packages_dir().join("ruff");
        let bin_target = pkg_dir.join("bin/ruff");
        fs::create_dir_all(bin_target.parent().unwrap()).unwrap();
        fs::write(&bin_target, "#!/bin/sh\necho ruff\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin_target, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut bins = BTreeMap::new();
        bins.insert("ruff".into(), "cargo:ruff".into());
        let info = InstalledPackageInfo {
            name: "ruff".into(),
            version: "0.8.0".into(),
            purl: "pkg:cargo/ruff@0.8.0".into(),
            bins,
            install_dir: pkg_dir.clone(),
        };
        mgr.finalize_dual_metadata(&info).unwrap();

        // ensure_package hits local cache without network when executable is owned & valid
        let ensured = mgr.ensure_package("ruff").await.unwrap();
        assert_eq!(ensured.name, "ruff");
        assert_eq!(ensured.version, "0.8.0");
        assert!(mgr.bin_dir().join("ruff").exists());

        // uninstall_package removes symlink, package dir, and removes entry from Elisp index
        assert!(mgr.uninstall_package("ruff").unwrap());
        assert!(!mgr.bin_dir().join("ruff").exists());
        assert!(!pkg_dir.exists());
        assert!(!mgr.uninstall_package("ruff").unwrap());
        let el_index = fs::read_to_string(mgr.mason_el_index_path()).unwrap();
        assert!(!el_index.contains("\"ruff\""));

        // P1-01: Rejects reserved `.`, `..`, path traversal, and receipt-less directories
        assert!(mgr.uninstall_package(".").is_err());
        assert!(mgr.uninstall_package("..").is_err());
        assert!(mgr.uninstall_package("../escape").is_err());
        assert!(mgr.ensure_package("a/b").await.is_err());

        let orphan_dir = mgr.packages_dir().join("orphan");
        fs::create_dir_all(&orphan_dir).unwrap();
        fs::write(orphan_dir.join("keep.txt"), "keep").unwrap();
        assert!(mgr.uninstall_package("orphan").is_err());
        assert!(orphan_dir.join("keep.txt").exists());

        // P1-02: Uninstalling pkg_a must NOT delete a bin symlink owned by pkg_b
        let pkg_b_dir = mgr.packages_dir().join("pkg-b");
        let bin_b = pkg_b_dir.join("bin/shared-tool");
        fs::create_dir_all(bin_b.parent().unwrap()).unwrap();
        fs::write(&bin_b, "#!/bin/sh\necho b\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin_b, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut bins_b = BTreeMap::new();
        bins_b.insert("shared-tool".into(), "cargo:shared-tool".into());
        mgr.finalize_dual_metadata(&InstalledPackageInfo {
            name: "pkg-b".into(),
            version: "1.0.0".into(),
            purl: "pkg:cargo/pkg-b@1.0.0".into(),
            bins: bins_b,
            install_dir: pkg_b_dir.clone(),
        })
        .unwrap();

        // pkg_a claims the same bin name in its receipt, but bin/shared-tool points to pkg-b
        let pkg_a_dir = mgr.packages_dir().join("pkg-a");
        fs::create_dir_all(&pkg_a_dir).unwrap();
        fs::write(
            pkg_a_dir.join("mason-receipt.json"),
            r#"{"name":"pkg-a","primary_source":{"id":"pkg:cargo/pkg-a@1.0.0","version":"1.0.0"},"links":{"bin":{"shared-tool":"bin/shared-tool"}}}"#,
        )
        .unwrap();
        assert!(mgr.uninstall_package("pkg-a").unwrap());
        assert!(
            mgr.bin_dir().join("shared-tool").exists(),
            "uninstalling pkg-a must preserve symlink owned by pkg-b"
        );
    }

    #[cfg(unix)]
    #[test]
    fn runnable_probe_rejects_a_proxy_that_exits_with_failure() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let healthy = script(dir.path(), "healthy-lsp", "exit 0");
        let broken = script(
            dir.path(),
            "broken-proxy",
            "echo 'component not installed' >&2; exit 1",
        );
        assert!(binary_runs(&healthy));
        assert!(
            !binary_runs(&broken),
            "a rustup-style proxy without its component must not count as installed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn runnable_probe_treats_a_long_running_server_as_installed() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let server = script(dir.path(), "stdio-lsp", "sleep 30");
        let started = std::time::Instant::now();
        assert!(binary_runs(&server), "a server waiting on stdio is healthy");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn rustup_proxy_is_recognised_through_symlinks_only() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let rustup = script(dir.path(), "rustup", "exit 0");
        let proxy = dir.path().join("rust-analyzer");
        std::os::unix::fs::symlink(&rustup, &proxy).unwrap();
        assert!(is_rustup_proxy(&proxy));
        let plain = script(dir.path(), "pyright-langserver", "exit 0");
        assert!(!is_rustup_proxy(&plain));
    }

    #[test]
    fn unsupported_source_hint_names_a_working_install_route() {
        let hint = unsupported_source_hint("rust-analyzer", "pkg:github/rust-lang/rust-analyzer@1");
        assert!(
            hint.contains("rustup component add rust-analyzer"),
            "{hint}"
        );
        let other = unsupported_source_hint("terraform-ls", "pkg:generic/hashicorp/terraform-ls@1");
        assert!(other.contains("PATH"), "{other}");
        assert!(!other.contains("rustup"), "{other}");
        assert!(
            !other.contains("does not download yet"),
            "stale wording: {other}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn path_search_skips_a_rustup_proxy_whose_component_is_missing() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let rustup = script(&bin, "rustup", "echo 'component not installed' >&2; exit 1");
        let proxy = bin.join("rust-analyzer");
        std::os::unix::fs::symlink(&rustup, &proxy).unwrap();
        assert_eq!(
            find_in_dirs("rust-analyzer", [bin.clone()]),
            None,
            "a dead proxy must not count as installed"
        );

        let real = dir.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let working = script(&real, "rust-analyzer", "exit 0");
        assert_eq!(find_in_dirs("rust-analyzer", [bin, real]), Some(working));
    }

    fn registry_with(mgr: &MasonManager, entries: serde_json::Value) {
        let cache = mgr.registry_cache_path();
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        fs::write(&cache, serde_json::to_vec(&entries).unwrap()).unwrap();
    }

    fn host_label() -> String {
        github_asset::HostTarget::current()
            .unwrap()
            .candidates()
            .remove(0)
    }

    #[tokio::test]
    async fn github_asset_install_has_the_same_shape_as_other_installs() {
        let base = test_support::serve(vec![(
            "/LuaLS/lua-language-server/releases/download/3.19.4/lls-3.19.4.tar.gz".into(),
            200,
            test_support::tar_gz(&[
                ("bin/lls", b"#!/bin/sh\necho lls\n", 0o644),
                ("main.lua", b"x", 0o644),
            ]),
        )])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf());
        registry_with(
            &mgr,
            serde_json::json!([{
                "name": "lua-language-server",
                "source": {
                    "id": "pkg:github/LuaLS/lua-language-server@3.19.4",
                    "asset": [{"target": host_label(), "file": "lls-{{version}}.tar.gz:libexec/", "bin": "exec:libexec/bin/lls"}]
                },
                "bin": {"lua-language-server": "{{source.asset.bin}}"}
            }]),
        );

        let info = mgr
            .install_package_from("lua-language-server", &base)
            .await
            .unwrap();
        assert_eq!(info.version, "3.19.4");
        assert_eq!(
            info.bins.get("lua-language-server").map(String::as_str),
            Some("libexec/bin/lls")
        );
        let link = mgr.bin_dir().join("lua-language-server");
        assert!(link.exists(), "bin link missing");
        assert_eq!(
            fs::canonicalize(&link).unwrap(),
            fs::canonicalize(info.install_dir.join("libexec/bin/lls")).unwrap()
        );
        assert!(info.install_dir.join("mason-receipt.json").exists());
        assert!(mgr.read_installed_package("lua-language-server").is_some());
        assert!(
            mgr.ensure_package("lua-language-server").await.is_ok(),
            "an installed github package must verify as installed"
        );
        assert_eq!(
            fs::read_dir(mgr.staging_dir()).unwrap().count(),
            0,
            "staging must be empty after promote"
        );
    }

    #[tokio::test]
    async fn failed_github_install_leaves_no_package_link_or_staging() {
        let base = test_support::serve(vec![]).await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf());
        registry_with(
            &mgr,
            serde_json::json!([{
                "name": "clangd",
                "source": {"id": "pkg:github/clangd/clangd@23.1.0",
                           "asset": [{"target": host_label(), "file": "clangd-{{version}}.zip", "bin": "clangd_{{version}}/bin/clangd"}]},
                "bin": {"clangd": "{{source.asset.bin}}"}
            }]),
        );
        let err = format!(
            "{:#}",
            mgr.install_package_from("clangd", &base).await.unwrap_err()
        );
        assert!(
            err.contains("clangd-23.1.0.zip") && err.contains("404"),
            "{err}"
        );
        assert!(!mgr.packages_dir().join("clangd").exists());
        assert!(!mgr.bin_dir().join("clangd").exists());
        assert_eq!(fs::read_dir(mgr.staging_dir()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn github_package_without_a_matching_platform_names_host_and_targets() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf());
        registry_with(
            &mgr,
            serde_json::json!([{
                "name": "winonly",
                "source": {"id": "pkg:github/o/winonly@v1",
                           "asset": [{"target": "win_arm64", "file": "w.zip", "bin": "w.exe"}]},
                "bin": {"winonly": "{{source.asset.bin}}"}
            }]),
        );
        let err = format!(
            "{:#}",
            mgr.install_package_from("winonly", "http://127.0.0.1:1")
                .await
                .unwrap_err()
        );
        assert!(err.contains("win_arm64"), "{err}");
        assert!(
            err.contains(&host_label()) || err.contains("host target"),
            "{err}"
        );
        assert_eq!(
            fs::read_dir(mgr.staging_dir())
                .map(|d| d.count())
                .unwrap_or(0),
            0
        );
    }

    #[tokio::test]
    async fn sources_that_remain_unsupported_give_a_manual_install_hint() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf());
        registry_with(
            &mgr,
            serde_json::json!([
                {"name": "gemtool", "source": {"id": "pkg:gem/gemtool@1"}, "bin": {"gemtool": "gem:gemtool"}},
                {"name": "built-from-source", "source": {"id": "pkg:github/o/built@v1", "build": {"run": "make"}}, "bin": {"built": "built"}}
            ]),
        );
        for pkg in ["gemtool", "built-from-source"] {
            let err = mgr
                .install_package_from(pkg, "http://127.0.0.1:1")
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("PATH"), "{pkg}: {err}");
            assert!(!err.contains("does not download yet"), "{pkg}: {err}");
        }
        assert_eq!(
            fs::read_dir(mgr.staging_dir())
                .map(|d| d.count())
                .unwrap_or(0),
            0
        );
    }

    #[tokio::test]
    async fn missing_toolchain_fails_before_staging_with_a_typed_actionable_error() {
        let dir = tempfile::tempdir().unwrap();
        let no_tools = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf())
            .with_search_path(vec![no_tools.path().to_path_buf()]);
        registry_with(
            &mgr,
            serde_json::json!([
                {"name": "npm-lsp", "source": {"id": "pkg:npm/npm-lsp@1.0.0"}, "bin": {"npm-lsp": "npm:npm-lsp"}},
                {"name": "pyright", "source": {"id": "pkg:pypi/pyright@1.1.0"}, "bin": {"pyright": "pypi:pyright"}},
                {"name": "gopls", "source": {"id": "pkg:golang/golang.org/x/tools/gopls@v0.1.0"}, "bin": {"gopls": "golang:gopls"}},
                {"name": "ruff", "source": {"id": "pkg:cargo/ruff@1.0.0"}, "bin": {"ruff": "cargo:ruff"}}
            ]),
        );
        for (pkg, tool) in [
            ("npm-lsp", "npm"),
            ("pyright", "python3"),
            ("gopls", "go"),
            ("ruff", "cargo"),
        ] {
            let err = mgr.install_package(pkg).await.unwrap_err();
            match err.downcast_ref::<MasonError>() {
                Some(MasonError::MissingToolchain {
                    package,
                    tool: missing,
                    hint,
                }) => {
                    assert_eq!(package, pkg);
                    assert_eq!(*missing, tool, "{pkg}");
                    assert!(!hint.is_empty());
                }
                other => panic!("{pkg}: expected MissingToolchain, got {other:?} / {err:#}"),
            }
        }
        assert!(
            fs::read_dir(mgr.staging_dir())
                .map(|d| d.count())
                .unwrap_or(0)
                == 0,
            "a failed preflight must not stage anything"
        );
    }

    #[tokio::test]
    async fn github_assets_install_without_any_toolchain_on_the_search_path() {
        let base = test_support::serve(vec![(
            "/o/r/releases/download/v1/tool-bin".into(),
            200,
            b"#!/bin/sh\n".to_vec(),
        )])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let no_tools = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf())
            .with_search_path(vec![no_tools.path().to_path_buf()]);
        registry_with(
            &mgr,
            serde_json::json!([{
                "name": "tool", "source": {"id": "pkg:github/o/r@v1",
                "asset": [{"target": host_label(), "file": "tool-bin", "bin": "tool-bin"}]},
                "bin": {"tool": "{{source.asset.bin}}"}
            }]),
        );
        mgr.install_package_from("tool", &base).await.unwrap();
    }

    #[test]
    fn install_timeout_setting_defaults_to_ten_minutes_and_rejects_nonsense() {
        assert_eq!(
            parse_install_timeout(None).unwrap(),
            Duration::from_secs(600)
        );
        assert_eq!(
            parse_install_timeout(Some(" 2 ")).unwrap(),
            Duration::from_secs(2)
        );
        for bad in ["0", "-5", "abc", "", "1.5"] {
            let err = parse_install_timeout(Some(bad)).unwrap_err().to_string();
            assert!(
                err.contains("SCHEHERAZADE_INSTALL_TIMEOUT_SECS"),
                "{bad}: {err}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    fn pid_alive(pid: u32) -> bool {
        Path::new(&format!("/proc/{pid}")).exists()
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::await_holding_lock)] // the spawn guard must span the whole fake-installer run
    #[tokio::test]
    async fn a_slow_installer_is_killed_with_its_children_and_staging_is_removed() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let fake = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        // The fake npm forks a grandchild like real npm does (node, postinstall scripts) and then blocks.
        script(
            fake.path(),
            "npm",
            &format!("sleep 300 &\necho $! > {p}\nwait", p = pids.display()),
        );
        let bystander = std::process::Command::new("sleep")
            .arg("300")
            .spawn()
            .unwrap();
        let mgr = MasonManager::new(dir.path().join("mason"))
            .with_search_path(vec![
                fake.path().to_path_buf(),
                "/usr/bin".into(),
                "/bin".into(),
            ])
            .with_install_timeout(Duration::from_secs(1));
        registry_with(
            &mgr,
            serde_json::json!([{"name": "slow-lsp", "source": {"id": "pkg:npm/slow-lsp@1.0.0"}, "bin": {"slow-lsp": "npm:slow-lsp"}}]),
        );

        let started = std::time::Instant::now();
        let err = mgr.install_package("slow-lsp").await.unwrap_err();
        let elapsed = started.elapsed();

        match err.downcast_ref::<MasonError>() {
            Some(MasonError::InstallTimeout { package, secs }) => {
                assert_eq!((package.as_str(), *secs), ("slow-lsp", 1));
            }
            other => panic!("expected InstallTimeout, got {other:?} / {err:#}"),
        }
        assert!(
            elapsed < Duration::from_secs(8),
            "timeout did not fire promptly: {elapsed:?}"
        );
        assert_eq!(
            fs::read_dir(mgr.staging_dir()).unwrap().count(),
            0,
            "staging dir must be removed"
        );
        assert!(!mgr.packages_dir().join("slow-lsp").exists());

        let grandchild: u32 = fs::read_to_string(&pids).unwrap().trim().parse().unwrap();
        let mut gone = false;
        for _ in 0..50 {
            if !pid_alive(grandchild) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            gone,
            "the installer's child process {grandchild} survived the timeout"
        );
        assert!(pid_alive(bystander.id()), "an unrelated process was killed");
        let mut bystander = bystander;
        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }

    #[tokio::test]
    async fn a_stalled_github_download_times_out_and_leaves_no_staging() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf())
            .with_install_timeout(Duration::from_secs(1));
        registry_with(
            &mgr,
            serde_json::json!([{
                "name": "stalled", "source": {"id": "pkg:github/o/r@v1",
                "asset": [{"target": host_label(), "file": "tool", "bin": "tool"}]},
                "bin": {"stalled": "{{source.asset.bin}}"}
            }]),
        );
        let started = std::time::Instant::now();
        let err = mgr
            .install_package_from("stalled", &base)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<MasonError>(),
                Some(MasonError::InstallTimeout { .. })
            ),
            "{err:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_eq!(fs::read_dir(mgr.staging_dir()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn preflight_package_checks_the_toolchain_without_installing() {
        let dir = tempfile::tempdir().unwrap();
        let no_tools = tempfile::tempdir().unwrap();
        let mgr = MasonManager::new(dir.path().to_path_buf())
            .with_search_path(vec![no_tools.path().to_path_buf()]);
        registry_with(
            &mgr,
            serde_json::json!([
                {"name": "npm-lsp", "source": {"id": "pkg:npm/npm-lsp@1.0.0"}, "bin": {"npm-lsp": "npm:npm-lsp"}},
                {"name": "clangd", "source": {"id": "pkg:github/clangd/clangd@1", "asset": []}, "bin": {"clangd": "x"}}
            ]),
        );
        let err = mgr.preflight_package("npm-lsp").await.unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<MasonError>(),
                Some(MasonError::MissingToolchain { tool: "npm", .. })
            ),
            "{err:#}"
        );
        mgr.preflight_package("clangd").await.unwrap();
        let unknown = mgr.preflight_package("nope").await.unwrap_err().to_string();
        assert!(unknown.contains("not found in mason-registry"), "{unknown}");
        assert!(
            !mgr.staging_dir().exists(),
            "preflight must not stage anything"
        );
    }
}
