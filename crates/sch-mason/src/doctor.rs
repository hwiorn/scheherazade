//! `mason doctor`: which installer toolchains this host has and which default language servers can be
//! installed right now. Ported from mason.nvim's `:checkhealth mason` (`lua/mason/health.lua:135-235`), which
//! probes each toolchain with `<tool> --version` and reports the first non-empty output line (`:37`).

use crate::error::MasonError;
use crate::github_asset::{self, HostTarget};
use crate::toolchain::{Toolchain, find_executable};
use crate::{DEFAULT_LSPS, MasonManager, MasonRegistryEntry, unsupported_source_hint};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub struct ToolchainStatus {
    pub tool: &'static str,
    pub executable: &'static str,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    /// Why the installers that need this toolchain cannot run, with the install command for this OS.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LspState {
    Installed { path: PathBuf },
    Installable,
    Blocked { reason: String },
    Unknown { reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct LspStatus {
    pub package: &'static str,
    pub executable: &'static str,
    pub languages: Vec<&'static str>,
    /// Registry source type (`npm`, `pypi`, `github`, ...), when the registry lists the package.
    pub source: Option<String>,
    pub state: LspState,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub os: &'static str,
    pub arch: &'static str,
    pub host_target: Option<String>,
    pub registry_cached: bool,
    pub registry_error: Option<String>,
    pub toolchains: Vec<ToolchainStatus>,
    pub servers: Vec<LspStatus>,
}

fn source_kind(purl: &str) -> Option<String> {
    purl.strip_prefix("pkg:")?
        .split('/')
        .next()
        .map(str::to_string)
}

async fn probe_version(path: &Path, args: &[&str]) -> Option<String> {
    let output = tokio::time::timeout(
        VERSION_PROBE_TIMEOUT,
        tokio::process::Command::new(path)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let first_line = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    };
    first_line(&output.stdout).or_else(|| first_line(&output.stderr))
}

async fn toolchain_status(tool: Toolchain, dirs: &[PathBuf]) -> ToolchainStatus {
    let path = find_executable(tool.executable(), dirs);
    let version = match &path {
        Some(p) => probe_version(p, tool.version_args()).await,
        None => None,
    };
    let problem = match tool.check("doctor", dirs).await {
        Ok(_) => None,
        Err(MasonError::MissingToolchain { tool, hint, .. }) => {
            Some(format!("{tool} unavailable: {hint}"))
        }
        Err(other) => Some(other.to_string()),
    };
    ToolchainStatus {
        tool: match tool {
            Toolchain::Npm => "npm",
            Toolchain::Python => "python3",
            Toolchain::Go => "go",
            Toolchain::Cargo => "cargo",
        },
        executable: tool.executable(),
        path,
        version,
        problem,
    }
}

impl MasonManager {
    /// Probe the host: each installer toolchain, and for every default language server whether it is already
    /// installed, installable now, or blocked (and by what). Loads the registry, which downloads it once when
    /// no copy is cached yet.
    pub async fn doctor(&self) -> DoctorReport {
        let dirs = self.search_dirs();
        let registry_cached = self.registry_cache_path().exists();
        let (registry, registry_error) = match self.load_registry().await {
            Ok(entries) => (Some(entries), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        let host = HostTarget::current();

        let mut toolchains = Vec::new();
        for tool in Toolchain::ALL {
            toolchains.push(toolchain_status(tool, &dirs).await);
        }

        let mut grouped: Vec<(&'static str, &'static str, Vec<&'static str>)> = Vec::new();
        for (lang, package, exe) in DEFAULT_LSPS {
            match grouped.iter_mut().find(|(p, _, _)| *p == package) {
                Some((_, _, langs)) => langs.push(lang),
                None => grouped.push((package, exe, vec![lang])),
            }
        }
        let mut servers = Vec::new();
        for (package, executable, languages) in grouped {
            let entry = registry
                .as_ref()
                .and_then(|entries| entries.iter().find(|e| e.name == package));
            let state = match self.find_existing_binary(executable) {
                Some(path) => LspState::Installed { path },
                None => {
                    self.installability(
                        package,
                        entry,
                        registry_error.as_deref(),
                        &dirs,
                        host.as_ref().ok(),
                    )
                    .await
                }
            };
            servers.push(LspStatus {
                package,
                executable,
                languages,
                source: entry.and_then(|e| source_kind(&e.source.id)),
                state,
            });
        }

        DoctorReport {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            host_target: host.ok().map(|h| h.label()),
            registry_cached,
            registry_error,
            toolchains,
            servers,
        }
    }

    async fn installability(
        &self,
        package: &str,
        entry: Option<&MasonRegistryEntry>,
        registry_error: Option<&str>,
        dirs: &[PathBuf],
        host: Option<&HostTarget>,
    ) -> LspState {
        let Some(entry) = entry else {
            return LspState::Unknown {
                reason: match registry_error {
                    Some(e) => format!("mason registry unavailable: {e}"),
                    None => "not listed in the mason registry".to_string(),
                },
            };
        };
        let purl = &entry.source.id;
        if purl.starts_with("pkg:github/") {
            let Some(raw_assets) = &entry.source.asset else {
                return LspState::Blocked {
                    reason: format!(
                        "built from source, no release asset to download; {}",
                        unsupported_source_hint(package, purl)
                    ),
                };
            };
            let selected = host
                .ok_or_else(|| {
                    anyhow::anyhow!("this operating system or CPU has no mason release assets")
                })
                .and_then(|host| {
                    let assets = github_asset::parse_assets(raw_assets)?;
                    github_asset::select_asset(&assets, host).map(|_| ())
                });
            return match selected {
                Ok(()) => LspState::Installable,
                Err(e) => LspState::Blocked {
                    reason: format!("{e:#}"),
                },
            };
        }
        match Toolchain::for_purl(purl) {
            Some(tool) => match tool.check(package, dirs).await {
                Ok(_) => LspState::Installable,
                Err(MasonError::MissingToolchain { tool, hint, .. }) => LspState::Blocked {
                    reason: format!("needs {tool}: {hint}"),
                },
                Err(other) => LspState::Blocked {
                    reason: other.to_string(),
                },
            },
            None => LspState::Blocked {
                reason: unsupported_source_hint(package, purl),
            },
        }
    }
}

impl DoctorReport {
    /// A plain-text table: toolchains, one line per language server, then the installable/blocked summary.
    pub fn render_table(&self) -> String {
        let mut out = format!(
            "Scheherazade mason doctor: {} {} (host target {})\n",
            self.os,
            self.arch,
            self.host_target.as_deref().unwrap_or("unsupported")
        );
        match &self.registry_error {
            Some(e) => out.push_str(&format!("Registry: unavailable ({e})\n")),
            None if self.registry_cached => out.push_str("Registry: cached\n"),
            None => out.push_str("Registry: downloaded just now\n"),
        }
        out.push_str("\nToolchains\n");
        for t in &self.toolchains {
            match (&t.path, &t.problem) {
                (Some(path), None) => out.push_str(&format!(
                    "  {:<8} ok       {}  {}\n",
                    t.tool,
                    path.display(),
                    t.version.as_deref().unwrap_or("")
                )),
                (_, problem) => out.push_str(&format!(
                    "  {:<8} MISSING  {}\n",
                    t.tool,
                    problem.as_deref().unwrap_or("not found")
                )),
            }
        }
        out.push_str("\nLanguage servers\n");
        for s in &self.servers {
            let status = match &s.state {
                LspState::Installed { path } => format!("installed ({})", path.display()),
                LspState::Installable => "installable now".to_string(),
                LspState::Blocked { reason } => format!("blocked: {reason}"),
                LspState::Unknown { reason } => format!("unknown: {reason}"),
            };
            out.push_str(&format!(
                "  {:<28} {:<30} {:<7} {status}\n",
                s.package,
                s.languages.join(","),
                s.source.as_deref().unwrap_or("-")
            ));
        }
        let names = |pick: fn(&LspState) -> bool| -> String {
            let names: Vec<&str> = self
                .servers
                .iter()
                .filter(|s| pick(&s.state))
                .map(|s| s.package)
                .collect();
            if names.is_empty() {
                "(none)".to_string()
            } else {
                names.join(", ")
            }
        };
        out.push_str(&format!(
            "\nInstalled: {}\nInstallable now: {}\nBlocked: {}\n",
            names(|s| matches!(s, LspState::Installed { .. })),
            names(|s| matches!(s, LspState::Installable)),
            names(|s| matches!(s, LspState::Blocked { .. } | LspState::Unknown { .. })),
        ));
        out
    }
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)] // the spawn guard must span the version probes of the fake tools
mod tests {
    use super::*;
    use crate::test_support::{script, script_spawn_guard};
    use std::fs;

    fn host_label() -> String {
        crate::github_asset::HostTarget::current()
            .unwrap()
            .candidates()
            .remove(0)
    }

    fn server<'a>(report: &'a DoctorReport, package: &str) -> &'a LspStatus {
        report
            .servers
            .iter()
            .find(|s| s.package == package)
            .unwrap_or_else(|| {
                panic!(
                    "{package} missing from {:?}",
                    report.servers.iter().map(|s| s.package).collect::<Vec<_>>()
                )
            })
    }

    /// A mason root whose registry lists one package per default language server, each with a different fate.
    fn fixture(tools: &Path, root: &Path) -> MasonManager {
        let mgr = MasonManager::new(root.to_path_buf()).with_search_path(vec![tools.to_path_buf()]);
        let cache = mgr.registry_cache_path();
        fs::create_dir_all(cache.parent().unwrap()).unwrap();
        let registry = serde_json::json!([
            {"name": "typescript-language-server", "source": {"id": "pkg:npm/typescript-language-server@4"}, "bin": {}},
            {"name": "pyright", "source": {"id": "pkg:pypi/pyright@1"}, "bin": {}},
            {"name": "gopls", "source": {"id": "pkg:golang/golang.org/x/tools/gopls@v0.1"}, "bin": {}},
            {"name": "rust-analyzer", "source": {"id": "pkg:github/rust-lang/rust-analyzer@1",
                "asset": [{"target": host_label(), "file": "ra.gz", "bin": "ra"}]}, "bin": {}},
            {"name": "clangd", "source": {"id": "pkg:github/clangd/clangd@1", "build": {"run": "make"}}, "bin": {}},
            {"name": "lua-language-server", "source": {"id": "pkg:gem/lua@1"}, "bin": {}},
            {"name": "bash-language-server", "source": {"id": "pkg:npm/bash-language-server@5"}, "bin": {}}
        ]);
        fs::write(&cache, serde_json::to_vec(&registry).unwrap()).unwrap();
        mgr
    }

    #[test]
    fn language_table_is_the_single_source_for_the_default_server_mapping() {
        for (lang, package, exe) in DEFAULT_LSPS {
            assert_eq!(
                MasonManager::default_lsp_for_lang(lang),
                Some((package, exe)),
                "{lang}"
            );
        }
        assert_eq!(MasonManager::default_lsp_for_lang("cobol"), None);
        assert_eq!(
            MasonManager::default_lsp_for_lang("c"),
            MasonManager::default_lsp_for_lang("cpp")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn doctor_reports_toolchains_and_which_servers_are_installable_now() {
        let _spawn = script_spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        script(tools.path(), "npm", "echo 10.2.0");
        let mgr = fixture(tools.path(), &work.path().join("mason"));
        fs::create_dir_all(mgr.bin_dir()).unwrap();
        let installed = script(&mgr.bin_dir(), "bash-language-server", "exit 0");

        let report = mgr.doctor().await;

        let npm = report.toolchains.iter().find(|t| t.tool == "npm").unwrap();
        assert_eq!(npm.version.as_deref(), Some("10.2.0"));
        assert!(npm.path.is_some() && npm.problem.is_none());
        let go = report.toolchains.iter().find(|t| t.tool == "go").unwrap();
        assert!(go.path.is_none());
        assert!(
            go.problem
                .as_deref()
                .unwrap()
                .contains("mise use -g go@latest"),
            "{go:?}"
        );

        assert!(matches!(
            server(&report, "typescript-language-server").state,
            LspState::Installable
        ));
        assert!(
            matches!(
                server(&report, "rust-analyzer").state,
                LspState::Installable
            ),
            "github needs no toolchain"
        );
        match &server(&report, "gopls").state {
            LspState::Blocked { reason } => assert!(
                reason.contains("go") && reason.contains("mise use"),
                "{reason}"
            ),
            other => panic!("gopls: {other:?}"),
        }
        match &server(&report, "pyright").state {
            LspState::Blocked { reason } => assert!(reason.contains("python3"), "{reason}"),
            other => panic!("pyright: {other:?}"),
        }
        match &server(&report, "clangd").state {
            LspState::Blocked { reason } => {
                assert!(reason.contains("built from source"), "{reason}")
            }
            other => panic!("clangd: {other:?}"),
        }
        match &server(&report, "lua-language-server").state {
            LspState::Blocked { reason } => assert!(
                reason.contains("pkg:gem") && reason.contains("PATH"),
                "{reason}"
            ),
            other => panic!("lua-language-server: {other:?}"),
        }
        assert!(
            matches!(
                &server(&report, "yaml-language-server").state,
                LspState::Unknown { .. }
            ),
            "not in the registry"
        );
        match &server(&report, "bash-language-server").state {
            LspState::Installed { path } => assert_eq!(path, &installed),
            other => panic!("bash-language-server: {other:?}"),
        }
        assert_eq!(server(&report, "clangd").languages, ["c", "cpp"]);
        assert_eq!(server(&report, "clangd").source.as_deref(), Some("github"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_rendered_table_lists_installable_and_blocked_servers_with_hints() {
        let _spawn = script_spawn_guard();
        let work = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        script(tools.path(), "npm", "echo 10.2.0");
        let mgr = fixture(tools.path(), &work.path().join("mason"));
        let report = mgr.doctor().await;
        let table = report.render_table();
        assert!(table.contains("Toolchains"), "{table}");
        assert!(table.contains("npm") && table.contains("10.2.0"), "{table}");
        assert!(table.contains("MISSING"), "{table}");
        let installable = table
            .lines()
            .find(|l| l.starts_with("Installable now:"))
            .expect(&table);
        assert!(
            installable.contains("typescript-language-server")
                && installable.contains("rust-analyzer"),
            "{installable}"
        );
        assert!(!installable.contains("gopls"), "{installable}");
        let blocked = table
            .lines()
            .find(|l| l.starts_with("Blocked:"))
            .expect(&table);
        assert!(
            blocked.contains("gopls") && blocked.contains("pyright") && blocked.contains("clangd"),
            "{blocked}"
        );
        assert!(serde_json::to_value(&report).unwrap()["servers"].is_array());
    }
}
