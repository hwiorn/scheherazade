use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::PathBuf;
use tracing::info;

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

pub struct MasonManager {
    pub root: PathBuf,
}

impl MasonManager {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    pub fn packages_dir(&self) -> PathBuf {
        self.root.join("packages")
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
        // (mason package name, primary executable name)
        match lang {
            "rust" => Some(("rust-analyzer", "rust-analyzer")),
            "python" => Some(("pyright", "pyright-langserver")),
            "typescript" | "tsx" | "javascript" | "jsx" => {
                Some(("typescript-language-server", "typescript-language-server"))
            }
            "go" => Some(("gopls", "gopls")),
            "c" | "cpp" => Some(("clangd", "clangd")),
            "lua" => Some(("lua-language-server", "lua-language-server")),
            "yaml" | "yml" => Some(("yaml-language-server", "yaml-language-server")),
            "json" => Some(("json-lsp", "vscode-json-language-server")),
            "shell" => Some(("bash-language-server", "bash-language-server")),
            _ => None,
        }
    }

    pub fn status(&self) -> MasonStatus {
        let mut installed = Vec::new();
        if let Ok(entries) = fs::read_dir(self.packages_dir()) {
            for e in entries.flatten() {
                if e.path().is_dir()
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

    /// Resolve executable from shared mason `bin/` first, then system `PATH`.
    pub fn find_existing_binary(&self, exe: &str) -> Option<PathBuf> {
        let mason_bin = self.bin_dir().join(exe);
        if mason_bin.exists() {
            return Some(mason_bin);
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(exe);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Download and SHA-256 verify `mason-org/mason-registry` `registry.json.zip`.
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

        // Verify SHA-256 against checksums.txt if reachable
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

    /// Resolve an LSP executable for `lang`, auto-installing via pure-Rust Mason PURL installer if missing.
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

    /// Install a Mason package by name using PURL dispatch (`pkg:npm`, `pkg:pypi`, `pkg:cargo`, `pkg:golang`, `pkg:github`).
    pub async fn install_package(&self, pkg_name: &str) -> Result<InstalledPackageInfo> {
        let entries = self.load_registry().await?;
        let entry = entries
            .into_iter()
            .find(|e| e.name == pkg_name)
            .with_context(|| format!("package '{pkg_name}' not found in mason-registry"))?;

        let pkg_dir = self.packages_dir().join(&entry.name);
        fs::create_dir_all(&pkg_dir)?;
        fs::create_dir_all(self.bin_dir())?;

        let purl = &entry.source.id;
        let version = purl
            .split('@')
            .nth(1)
            .unwrap_or("latest")
            .split('?')
            .next()
            .unwrap_or("latest")
            .to_string();

        if let Some(rest) = purl.strip_prefix("pkg:npm/") {
            let spec = rest.split('?').next().unwrap_or(rest).replace("%40", "@");
            let status = tokio::process::Command::new("npm")
                .args(["install", "--prefix", &pkg_dir.to_string_lossy(), &spec])
                .status()
                .await
                .context("failed to execute npm for pkg:npm mason install")?;
            if !status.success() {
                bail!("npm install failed for {pkg_name}");
            }
        } else if let Some(rest) = purl.strip_prefix("pkg:pypi/") {
            let spec = rest.split('?').next().unwrap_or(rest).replace('@', "==");
            let venv = pkg_dir.join("venv");
            let st1 = tokio::process::Command::new("python3")
                .args(["-m", "venv", &venv.to_string_lossy()])
                .status()
                .await?;
            if !st1.success() {
                bail!("python3 -m venv failed for {pkg_name}");
            }
            let pip = venv.join("bin").join("pip");
            let st2 = tokio::process::Command::new(pip)
                .args(["install", "--no-input", &spec])
                .status()
                .await?;
            if !st2.success() {
                bail!("pip install failed for {pkg_name}");
            }
        } else if let Some(rest) = purl.strip_prefix("pkg:cargo/") {
            let crate_name = rest.split('@').next().unwrap_or(rest);
            let status = tokio::process::Command::new("cargo")
                .args(["install", "--root", &pkg_dir.to_string_lossy(), crate_name])
                .status()
                .await?;
            if !status.success() {
                bail!("cargo install failed for {pkg_name}");
            }
        } else if let Some(rest) = purl.strip_prefix("pkg:golang/") {
            let mod_spec = rest.split('?').next().unwrap_or(rest);
            let status = tokio::process::Command::new("go")
                .env("GOBIN", pkg_dir.join("bin"))
                .args(["install", mod_spec])
                .status()
                .await?;
            if !status.success() {
                bail!("go install failed for {pkg_name}");
            }
        } else if purl.starts_with("pkg:github/") {
            bail!(
                "pkg:github direct asset download for {pkg_name} ({purl}): please install via system package manager or run `mason` — asset platform selector requires matching target triple"
            );
        } else {
            bail!("unsupported Mason PURL scheme: {purl}");
        }

        let info = InstalledPackageInfo {
            name: entry.name.clone(),
            version,
            purl: entry.source.id.clone(),
            bins: entry.bin.clone(),
            install_dir: pkg_dir,
        };
        self.finalize_dual_metadata(&info)?;
        Ok(info)
    }

    /// Link executables into `bin/` and write BOTH:
    /// 1) `mason.nvim` compatible `packages/<name>/mason-receipt.json`
    /// 2) `mason.el` compatible `packages/index` Elisp `prin1` hash-table
    pub fn finalize_dual_metadata(&self, info: &InstalledPackageInfo) -> Result<()> {
        fs::create_dir_all(self.bin_dir())?;
        fs::create_dir_all(&info.install_dir)?;

        // 1. Symlink binaries into shared bin/
        for (bin_name, raw_target) in &info.bins {
            let rel_target = resolve_bin_target_path(raw_target);
            let target_abs = info.install_dir.join(&rel_target);
            let link_path = self.bin_dir().join(bin_name);
            if link_path.exists() || link_path.symlink_metadata().is_ok() {
                let _ = fs::remove_file(&link_path);
            }
            #[cfg(unix)]
            if target_abs.exists() {
                std::os::unix::fs::symlink(&target_abs, &link_path)?;
            }
        }

        // 2. Write mason.nvim compatible mason-receipt.json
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
        fs::write(
            info.install_dir.join("mason-receipt.json"),
            serde_json::to_string_pretty(&receipt)?,
        )?;

        // 3. Maintain mason.el compatible packages/index (Elisp prin1 hash-table)
        self.sync_mason_el_index(info)?;
        Ok(())
    }

    fn sync_mason_el_index(&self, info: &InstalledPackageInfo) -> Result<()> {
        let index_path = self.mason_el_index_path();
        let mut entries: BTreeMap<String, (String, BTreeMap<String, String>)> = BTreeMap::new();

        // Scan existing mason-receipt.json files so packages/index stays complete & deterministic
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
        entries.insert(info.name.clone(), (info.version.clone(), info.bins.clone()));

        let elisp = render_mason_el_index(&entries);
        fs::write(&index_path, elisp)?;
        Ok(())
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

/// Render an Emacs Lisp `prin1`-readable `#s(hash-table ...)` matching `mason.el`'s `packages/index` format.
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

    #[test]
    fn dual_metadata_writes_nvim_receipt_and_mason_el_index_and_symlink() {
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
            bins,
            install_dir: pkg_dir.clone(),
        };
        mgr.finalize_dual_metadata(&info).unwrap();

        assert!(pkg_dir.join("mason-receipt.json").exists());
        assert!(mgr.bin_dir().join("pyright-langserver").exists());

        let el_index = fs::read_to_string(mgr.mason_el_index_path()).unwrap();
        assert!(el_index.starts_with("#s(hash-table"));
        assert!(el_index.contains("\"pyright\""));
        assert!(el_index.contains(":version \"1.1.390\""));
    }
}
