//! Toolchain preflight: before an installer shells out to npm / python3 / go / cargo, confirm the executable
//! exists and fail with a typed error that carries a concrete per-OS install hint. Ported from mason.nvim's
//! health checks (`lua/mason/health.lua:135-235`: go, cargo, npm, node, python, `import venv`), with the
//! differences listed in the commit message.

use crate::error::MasonError;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// Longest the `python -c "import venv, ensurepip"` probe may run.
const PYTHON_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Toolchain {
    Npm,
    Python,
    Go,
    Cargo,
}

impl Toolchain {
    pub const ALL: [Toolchain; 4] = [
        Toolchain::Npm,
        Toolchain::Python,
        Toolchain::Go,
        Toolchain::Cargo,
    ];

    /// The toolchain the installer for `purl` shells out to; `None` for sources fetched directly (GitHub assets).
    pub fn for_purl(purl: &str) -> Option<Self> {
        match purl.strip_prefix("pkg:")?.split('/').next()? {
            "npm" => Some(Self::Npm),
            "pypi" => Some(Self::Python),
            "golang" => Some(Self::Go),
            "cargo" => Some(Self::Cargo),
            _ => None,
        }
    }

    /// Arguments that make the tool print its version (`go version`, `<tool> --version`).
    pub fn version_args(self) -> &'static [&'static str] {
        match self {
            Self::Go => &["version"],
            _ => &["--version"],
        }
    }

    pub fn executable(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Python if cfg!(windows) => "python",
            Self::Python => "python3",
            Self::Go => "go",
            Self::Cargo => "cargo",
        }
    }

    /// `os` uses `std::env::consts::OS` spellings.
    pub fn install_hint(self, os: &str) -> String {
        let hint = match (self, os) {
            (Self::Npm, "linux") => {
                "install Node.js (it provides npm): `mise use -g node@22`, or `sudo dnf install nodejs npm` / `sudo apt install nodejs npm`"
            }
            (Self::Npm, "macos") => {
                "install Node.js (it provides npm): `brew install node`, or `mise use -g node@22`"
            }
            (Self::Npm, "windows") => {
                "install Node.js (it provides npm): `winget install OpenJS.NodeJS.LTS`"
            }
            (Self::Npm, _) => "install Node.js 14+ (it provides npm) from https://nodejs.org",
            (Self::Python, "linux") => {
                "install Python 3 with venv: `mise use -g python@3.13`, or `sudo apt install python3 python3-venv` / `sudo dnf install python3`"
            }
            (Self::Python, "macos") => {
                "install Python 3: `brew install python`, or `mise use -g python@3.13`"
            }
            (Self::Python, "windows") => "install Python 3: `winget install Python.Python.3.13`",
            (Self::Python, _) => {
                "install Python 3 with the venv module from https://www.python.org"
            }
            (Self::Go, "linux") => {
                "install Go 1.17+: `mise use -g go@latest`, or `sudo dnf install golang` / `sudo apt install golang`"
            }
            (Self::Go, "macos") => {
                "install Go 1.17+: `brew install go`, or `mise use -g go@latest`"
            }
            (Self::Go, "windows") => "install Go 1.17+: `winget install GoLang.Go`",
            (Self::Go, _) => "install Go 1.17+ from https://go.dev/dl",
            (Self::Cargo, "linux" | "macos") => {
                "install Rust with rustup: `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`"
            }
            (Self::Cargo, "windows") => {
                "install Rust with rustup: `winget install Rustlang.Rustup`"
            }
            (Self::Cargo, _) => "install Rust with rustup from https://rustup.rs",
        };
        hint.to_string()
    }

    /// Confirm the executable is in `dirs` (and, for Python, that `venv` and `ensurepip` import) or fail with
    /// [`MasonError::MissingToolchain`] naming the tool and how to install it.
    pub async fn check(self, package: &str, dirs: &[PathBuf]) -> Result<PathBuf, MasonError> {
        let os = std::env::consts::OS;
        let Some(path) = find_executable(self.executable(), dirs) else {
            return Err(MasonError::MissingToolchain {
                package: package.to_string(),
                tool: self.executable(),
                hint: self.install_hint(os),
            });
        };
        if self == Self::Python && !python_has_venv(&path).await {
            return Err(MasonError::MissingToolchain {
                package: package.to_string(),
                tool: "python3 venv module",
                hint: match os {
                    "linux" => "on Debian/Ubuntu install it with `sudo apt install python3-venv`; elsewhere install a full Python 3 (`mise use -g python@3.13`)".to_string(),
                    _ => self.install_hint(os),
                },
            });
        }
        Ok(path)
    }
}

/// `venv` creates the environment and `ensurepip` seeds pip into it; Debian splits both into `python3-venv`.
async fn python_has_venv(python: &Path) -> bool {
    let probe = tokio::process::Command::new(python)
        .args(["-c", "import venv, ensurepip"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    matches!(tokio::time::timeout(PYTHON_PROBE_TIMEOUT, probe).await, Ok(Ok(status)) if status.success())
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// First `dir/name` (or `dir/name.exe` on Windows) that is an executable regular file.
pub fn find_executable(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| {
        let plain = dir.join(name);
        if is_executable_file(&plain) {
            return Some(plain);
        }
        let exe = dir.join(format!("{name}.exe"));
        (cfg!(windows) && is_executable_file(&exe)).then_some(exe)
    })
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)] // the spawn guard intentionally spans the awaited probe
mod tests {
    use super::*;
    use crate::test_support::{script, script_spawn_guard};

    #[test]
    fn purl_schemes_map_to_the_toolchain_their_installer_shells_out_to() {
        assert_eq!(
            Toolchain::for_purl("pkg:npm/%40vue/language-server@3"),
            Some(Toolchain::Npm)
        );
        assert_eq!(
            Toolchain::for_purl("pkg:pypi/pyright@1.1"),
            Some(Toolchain::Python)
        );
        assert_eq!(
            Toolchain::for_purl("pkg:golang/golang.org/x/tools/gopls@v0.1"),
            Some(Toolchain::Go)
        );
        assert_eq!(
            Toolchain::for_purl("pkg:cargo/ruff@1"),
            Some(Toolchain::Cargo)
        );
        assert_eq!(
            Toolchain::for_purl("pkg:github/clangd/clangd@1"),
            None,
            "release downloads need no toolchain"
        );
        assert_eq!(Toolchain::for_purl("pkg:gem/x@1"), None);
    }

    #[test]
    fn hints_name_a_concrete_command_per_operating_system() {
        let cases = [
            (Toolchain::Npm, "linux", "mise use -g node@22"),
            (Toolchain::Npm, "macos", "brew install node"),
            (
                Toolchain::Npm,
                "windows",
                "winget install OpenJS.NodeJS.LTS",
            ),
            (Toolchain::Python, "linux", "python3-venv"),
            (Toolchain::Python, "macos", "brew install python"),
            (Toolchain::Go, "linux", "mise use -g go@latest"),
            (Toolchain::Go, "macos", "brew install go"),
            (Toolchain::Cargo, "linux", "https://sh.rustup.rs"),
            (
                Toolchain::Cargo,
                "windows",
                "winget install Rustlang.Rustup",
            ),
        ];
        for (tool, os, expected) in cases {
            let hint = tool.install_hint(os);
            assert!(hint.contains(expected), "{tool:?} on {os}: {hint}");
        }
        for tool in [
            Toolchain::Npm,
            Toolchain::Python,
            Toolchain::Go,
            Toolchain::Cargo,
        ] {
            assert!(
                !tool.install_hint("plan9").is_empty(),
                "{tool:?} needs a fallback hint"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn find_executable_requires_an_executable_regular_file() {
        use std::os::unix::fs::PermissionsExt;
        let _spawn = script_spawn_guard();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let plain = a.path().join("npm");
        std::fs::write(&plain, "not executable").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::create_dir(a.path().join("go")).unwrap();
        let real = script(b.path(), "npm", "exit 0");
        let dirs = [a.path().to_path_buf(), b.path().to_path_buf()];
        assert_eq!(find_executable("npm", &dirs), Some(real));
        assert_eq!(
            find_executable("go", &dirs),
            None,
            "a directory is not an executable"
        );
        assert_eq!(find_executable("cargo", &dirs), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_tool_is_a_typed_error_with_an_install_hint() {
        let empty = tempfile::tempdir().unwrap();
        let err = Toolchain::Npm
            .check("pyright", &[empty.path().to_path_buf()])
            .await
            .unwrap_err();
        match &err {
            MasonError::MissingToolchain {
                package,
                tool,
                hint,
            } => {
                assert_eq!((package.as_str(), *tool), ("pyright", "npm"));
                assert!(!hint.is_empty());
            }
            other => panic!("wrong error: {other:?}"),
        }
        let text = err.to_string();
        assert!(text.contains("pyright") && text.contains("npm"), "{text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_present_tool_passes_and_reports_its_path() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let go = script(dir.path(), "go", "exit 0");
        assert_eq!(
            Toolchain::Go
                .check("gopls", &[dir.path().to_path_buf()])
                .await
                .unwrap(),
            go
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn python_without_the_venv_module_is_reported_as_such() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        script(
            dir.path(),
            "python3",
            "case \"$*\" in *venv*) echo 'No module named ensurepip' >&2; exit 1;; esac; exit 0",
        );
        let err = Toolchain::Python
            .check("pyright", &[dir.path().to_path_buf()])
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("venv"), "{text}");
        assert!(
            text.contains("python3-venv"),
            "debian hint expected: {text}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn python_with_venv_passes() {
        let _spawn = script_spawn_guard();
        let dir = tempfile::tempdir().unwrap();
        let python = script(dir.path(), "python3", "exit 0");
        assert_eq!(
            Toolchain::Python
                .check("pyright", &[dir.path().to_path_buf()])
                .await
                .unwrap(),
            python
        );
    }
}
