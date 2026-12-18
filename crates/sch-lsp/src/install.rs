//! Non-blocking first use of a language server. When the server binary is missing, the install runs as a
//! background task (single-flight per package, bounded by a global permit count) and the caller gets a typed
//! [`LspInstalling`] error to retry on instead of a request that blocks past the MCP client's tool timeout.
//!
//! Ported from mason.nvim: one install per package at a time (`lua/mason-core/package/init.lua:124`
//! "Package is already installing", `local_semaphore` at :115), a global concurrency limit
//! (`max_concurrent_installers = 4`, `lua/mason/settings.lua:27`, enforced by `global_semaphore` in
//! `lua/mason-core/installer/InstallRunner.lua:17,200-213`).

use anyhow::{Result, anyhow, bail};
use sch_mason::MasonManager;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use thiserror::Error;
use tokio::sync::Semaphore;
use tracing::{info, warn};

pub const INSTALL_MODE_ENV: &str = "SCHEHERAZADE_LSP_INSTALL";
/// mason.nvim's `max_concurrent_installers`.
pub const DEFAULT_MAX_CONCURRENT_INSTALLS: usize = 4;
/// Guess for how long a first install takes when none has completed in this process yet.
const DEFAULT_INSTALL_ESTIMATE_SECS: u64 = 30;
const MIN_RETRY_SECS: u64 = 3;
const UNKNOWN_RETRY_FLOOR_SECS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    /// Install inline and make the caller wait (CLI use, `lsp-gateway`).
    Blocking,
    /// Install in a background task and answer the caller with [`LspInstalling`] (MCP use).
    Background,
}

impl InstallMode {
    pub fn parse(raw: Option<&str>) -> Result<Self> {
        match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("background") => Ok(Self::Background),
            Some("blocking") => Ok(Self::Blocking),
            Some(other) => {
                bail!("{INSTALL_MODE_ENV} must be 'background' or 'blocking', got '{other}'")
            }
        }
    }

    pub fn from_env() -> Self {
        Self::parse(std::env::var(INSTALL_MODE_ENV).ok().as_deref()).unwrap_or_else(|e| {
            warn!("{e:#}; using background installs");
            Self::Background
        })
    }
}

/// The language server is being installed; retry the call after `retry_in_secs`.
#[derive(Debug, Clone, Error)]
#[error("installing {package}; retry in ~{retry_in_secs} s")]
pub struct LspInstalling {
    pub package: String,
    pub started_at: SystemTime,
    pub retry_in_secs: u64,
}

/// A background install ended in failure; reported to the next caller, which then starts a fresh attempt.
#[derive(Debug, Clone, Error)]
#[error("background install of {package} failed: {message}")]
pub struct LspInstallFailed {
    pub package: String,
    pub message: String,
}

/// Seconds until the next retry is worthwhile: the remainder of the previous install's duration when one is
/// known, otherwise a default guess, never below a small floor.
pub fn retry_estimate_secs(elapsed: Duration, previous: Option<Duration>) -> u64 {
    match previous {
        Some(prev) => prev.saturating_sub(elapsed).as_secs().max(MIN_RETRY_SECS),
        None => DEFAULT_INSTALL_ESTIMATE_SECS
            .saturating_sub(elapsed.as_secs())
            .max(UNKNOWN_RETRY_FLOOR_SECS),
    }
}

enum Flight {
    Running {
        started: Instant,
        started_at: SystemTime,
    },
    Failed {
        message: String,
    },
}

#[derive(Default)]
struct State {
    flights: HashMap<String, Flight>,
    /// How long each package took the last time it installed in this process.
    durations: HashMap<String, Duration>,
}

pub struct BackgroundInstaller {
    mason: Arc<MasonManager>,
    state: Arc<Mutex<State>>,
    permits: Arc<Semaphore>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl BackgroundInstaller {
    pub fn new(mason: Arc<MasonManager>, max_concurrent: usize) -> Self {
        Self {
            mason,
            state: Arc::new(Mutex::new(State::default())),
            permits: Arc::new(Semaphore::new(max_concurrent.max(1))),
        }
    }

    pub fn is_running(&self, package: &str) -> bool {
        matches!(
            lock(&self.state).flights.get(package),
            Some(Flight::Running { .. })
        )
    }

    fn installing(state: &State, package: &str) -> Option<Result<LspInstalling>> {
        match state.flights.get(package)? {
            Flight::Running {
                started,
                started_at,
            } => Some(Ok(LspInstalling {
                package: package.to_string(),
                started_at: *started_at,
                retry_in_secs: retry_estimate_secs(
                    started.elapsed(),
                    state.durations.get(package).copied(),
                ),
            })),
            Flight::Failed { message } => Some(Err(LspInstallFailed {
                package: package.to_string(),
                message: message.clone(),
            }
            .into())),
        }
    }

    /// Join the install of `package`, starting it when none is running. `Ok` is the in-flight install to wait
    /// for; `Err` is a failure to report: a toolchain missing from the host (checked before anything is started
    /// whenever the registry is already cached) or the previous attempt's failure, which is reported once.
    pub async fn request(&self, package: &str) -> Result<LspInstalling> {
        {
            let mut state = lock(&self.state);
            if let Some(existing) = Self::installing(&state, package) {
                if matches!(state.flights.get(package), Some(Flight::Failed { .. })) {
                    state.flights.remove(package);
                }
                return existing;
            }
        }
        if self.mason.registry_cache_path().exists() {
            self.mason.preflight_package(package).await?;
        }
        let mut state = lock(&self.state);
        if let Some(existing) = Self::installing(&state, package) {
            return existing;
        }
        let started = Instant::now();
        let started_at = SystemTime::now();
        state.flights.insert(
            package.to_string(),
            Flight::Running {
                started,
                started_at,
            },
        );
        let previous = state.durations.get(package).copied();
        drop(state);
        info!(package, "starting background language server install");
        self.spawn_install(package.to_string(), started);
        Ok(LspInstalling {
            package: package.to_string(),
            started_at,
            retry_in_secs: retry_estimate_secs(Duration::ZERO, previous),
        })
    }

    fn spawn_install(&self, package: String, started: Instant) {
        let mason = Arc::clone(&self.mason);
        let state = Arc::clone(&self.state);
        let permits = Arc::clone(&self.permits);
        tokio::spawn(async move {
            let outcome: Result<()> = async {
                let _permit = permits
                    .acquire_owned()
                    .await
                    .map_err(|e| anyhow!("install queue closed: {e}"))?;
                let worker = {
                    let mason = Arc::clone(&mason);
                    let package = package.clone();
                    tokio::spawn(async move { mason.ensure_package(&package).await })
                };
                worker
                    .await
                    .map_err(|e| anyhow!("installer task panicked: {e}"))?
                    .map(|_| ())
            }
            .await;
            let mut state = lock(&state);
            match outcome {
                Ok(()) => {
                    info!(
                        package,
                        secs = started.elapsed().as_secs(),
                        "background language server install finished"
                    );
                    state.durations.insert(package.clone(), started.elapsed());
                    state.flights.remove(&package);
                }
                Err(e) => {
                    warn!(package, "background language server install failed: {e:#}");
                    state.flights.insert(
                        package,
                        Flight::Failed {
                            message: format!("{e:#}"),
                        },
                    );
                }
            }
        });
    }
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)] // the spawn guard must span the fake installer runs
mod tests {
    use super::*;
    use crate::test_support::{fake_npm, mason_with, spawn_guard};
    use serde_json::json;
    use std::fs;
    use std::path::Path;

    async fn wait_until_idle(installer: &BackgroundInstaller, package: &str) {
        for _ in 0..200 {
            if !installer.is_running(package) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("install of {package} never finished");
    }

    fn runs(counter: &Path) -> usize {
        fs::read_to_string(counter)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    #[test]
    fn install_mode_defaults_to_background_and_rejects_unknown_values() {
        assert_eq!(InstallMode::parse(None).unwrap(), InstallMode::Background);
        assert_eq!(
            InstallMode::parse(Some("background")).unwrap(),
            InstallMode::Background
        );
        assert_eq!(
            InstallMode::parse(Some(" Blocking ")).unwrap(),
            InstallMode::Blocking
        );
        let err = InstallMode::parse(Some("later")).unwrap_err().to_string();
        assert!(
            err.contains("SCHEHERAZADE_LSP_INSTALL") && err.contains("later"),
            "{err}"
        );
    }

    #[test]
    fn retry_estimate_follows_the_previous_install_else_a_default() {
        assert_eq!(
            retry_estimate_secs(Duration::from_secs(4), Some(Duration::from_secs(20))),
            16
        );
        assert_eq!(
            retry_estimate_secs(Duration::from_secs(19), Some(Duration::from_secs(20))),
            3,
            "never below the floor"
        );
        assert_eq!(
            retry_estimate_secs(Duration::from_secs(40), Some(Duration::from_secs(20))),
            3,
            "ran longer than last time"
        );
        assert_eq!(retry_estimate_secs(Duration::from_secs(5), None), 25);
        assert_eq!(
            retry_estimate_secs(Duration::from_secs(90), None),
            10,
            "past the default guess: poll every 10s"
        );
    }

    #[test]
    fn installing_error_message_tells_the_caller_when_to_retry() {
        let err = LspInstalling {
            package: "clangd".into(),
            started_at: SystemTime::now(),
            retry_in_secs: 12,
        };
        assert_eq!(err.to_string(), "installing clangd; retry in ~12 s");
        let wrapped = anyhow::Error::new(err);
        assert!(wrapped.downcast_ref::<LspInstalling>().is_some());
    }

    #[tokio::test]
    async fn concurrent_requests_for_one_package_start_a_single_install() {
        let _spawn = spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let counter = work.path().join("runs");
        fake_npm(tools.path(), &counter, "1", "slow-lsp", true);
        let mason = mason_with(&work.path().join("mason"), tools.path(), "slow-lsp");
        let installer = BackgroundInstaller::new(Arc::clone(&mason), 4);

        let (a, b) = tokio::join!(installer.request("slow-lsp"), installer.request("slow-lsp"));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(
            a.started_at, b.started_at,
            "both callers must see the same install"
        );
        wait_until_idle(&installer, "slow-lsp").await;

        assert_eq!(
            runs(&counter),
            1,
            "two first calls must start exactly one installer"
        );
        assert!(
            mason.find_existing_binary("slow-lsp").is_some(),
            "the install must complete and link its binary"
        );
    }

    #[tokio::test]
    async fn request_returns_immediately_while_the_install_runs_in_the_background() {
        let _spawn = spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        fake_npm(
            tools.path(),
            &work.path().join("runs"),
            "2",
            "slow-lsp",
            true,
        );
        let mason = mason_with(&work.path().join("mason"), tools.path(), "slow-lsp");
        let installer = BackgroundInstaller::new(mason, 4);
        let started = std::time::Instant::now();
        let installing = installer.request("slow-lsp").await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(installing.package, "slow-lsp");
        assert!(installing.retry_in_secs >= 3);
        wait_until_idle(&installer, "slow-lsp").await;
    }

    #[tokio::test]
    async fn a_failed_install_is_reported_once_and_then_retried() {
        let _spawn = spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let counter = work.path().join("runs");
        fake_npm(tools.path(), &counter, "0", "bad-lsp", false);
        let mason = mason_with(&work.path().join("mason"), tools.path(), "bad-lsp");
        let installer = BackgroundInstaller::new(mason, 4);

        installer.request("bad-lsp").await.unwrap();
        wait_until_idle(&installer, "bad-lsp").await;
        let err = installer.request("bad-lsp").await.unwrap_err();
        let failed = err
            .downcast_ref::<LspInstallFailed>()
            .expect("typed failure");
        assert_eq!(failed.package, "bad-lsp");
        assert!(failed.message.contains("boom"), "{}", failed.message);
        assert_eq!(runs(&counter), 1);

        installer.request("bad-lsp").await.unwrap();
        wait_until_idle(&installer, "bad-lsp").await;
        assert_eq!(
            runs(&counter),
            2,
            "the call after a reported failure starts a fresh attempt"
        );
    }

    #[tokio::test]
    async fn a_missing_toolchain_is_reported_immediately_without_starting_an_install() {
        let work = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let mason = Arc::new(
            MasonManager::new(work.path().join("mason"))
                .with_search_path(vec![empty.path().to_path_buf()]),
        );
        let cache = mason.registry_cache_path();
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        fs::write(
            &cache,
            serde_json::to_vec(&json!([{"name": "x-lsp", "source": {"id": "pkg:npm/x-lsp@1"}, "bin": {"x-lsp": "npm:x-lsp"}}])).unwrap(),
        )
        .unwrap();
        let installer = BackgroundInstaller::new(mason, 4);
        let err = installer.request("x-lsp").await.unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<sch_mason::MasonError>(),
                Some(sch_mason::MasonError::MissingToolchain { tool: "npm", .. })
            ),
            "{err:#}"
        );
        assert!(!installer.is_running("x-lsp"));
    }

    #[tokio::test]
    async fn the_global_limit_queues_installs_beyond_the_permit_count() {
        let _spawn = spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let counter = work.path().join("runs");
        fake_npm(tools.path(), &counter, "1", "lsp-a", true);
        let mason = mason_with(&work.path().join("mason"), tools.path(), "lsp-a");
        let installer = BackgroundInstaller::new(Arc::clone(&mason), 1);
        // Hold the only permit: the install must stay queued (npm never starts) until it is released.
        let held = installer.permits.clone().acquire_owned().await.unwrap();
        installer.request("lsp-a").await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            runs(&counter),
            0,
            "installer ran despite the exhausted global limit"
        );
        drop(held);
        wait_until_idle(&installer, "lsp-a").await;
        assert_eq!(runs(&counter), 1);
    }
}
