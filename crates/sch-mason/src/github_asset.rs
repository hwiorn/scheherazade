//! Installation of mason-registry packages whose source is `pkg:github/<owner>/<repo>@<version>`:
//! pick the release asset for the host platform, download it, unpack it into the staging directory and
//! resolve the registry's `bin` templates to executables inside that directory.
//!
//! Registry shape (verified against mason-registry `registry.json`): `source.asset` is one object or a list of
//! objects `{target, file, bin, ...}`. `target` is a string, a list of strings, or absent; `file` is
//! `<release file>[:<destination>]`; `bin` is a string or a map of named strings; strings may contain
//! `{{ version }}`, `{{ version | strip_prefix "v" }}` and `{{source.asset.*}}` references.

use crate::archive::{self, ArchiveKind};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::{info, warn};

pub const GITHUB_BASE_URL: &str = "https://github.com";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest tolerated silence while waiting for response headers or the next body chunk.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Name of the scratch file the release asset is downloaded to inside the staging directory.
const DOWNLOAD_SCRATCH: &str = ".sch-download";

// ---- host platform ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Os {
    Linux,
    Darwin,
    Windows,
}

/// The platform a registry `target` string is matched against (`linux_x64_gnu`, `darwin_arm64`, `win_x64`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostTarget {
    os: Os,
    arch: &'static str,
    musl: bool,
}

impl HostTarget {
    /// `os` and `arch` use Rust's `std::env::consts` spellings.
    pub fn new(os: &str, arch: &str, musl: bool) -> Result<Self> {
        let os = match os {
            "linux" => Os::Linux,
            "macos" => Os::Darwin,
            "windows" => Os::Windows,
            other => bail!("operating system '{other}' has no mason release assets"),
        };
        let arch = match arch {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "x86",
            "arm" => "arm",
            other => bail!("CPU architecture '{other}' has no mason release assets"),
        };
        Ok(Self { os, arch, musl })
    }

    pub fn current() -> Result<Self> {
        Self::new(
            std::env::consts::OS,
            std::env::consts::ARCH,
            cfg!(target_env = "musl"),
        )
    }

    pub fn label(&self) -> String {
        match self.os {
            Os::Linux => format!(
                "linux_{}_{}",
                self.arch,
                if self.musl { "musl" } else { "gnu" }
            ),
            Os::Darwin => format!("darwin_{}", self.arch),
            Os::Windows => format!("win_{}", self.arch),
        }
    }

    /// Registry targets acceptable for this host, most specific first. A glibc host never falls back to
    /// `_musl` assets (dynamically linked musl binaries do not start there) and vice versa.
    pub fn candidates(&self) -> Vec<String> {
        match self.os {
            Os::Linux => vec![
                self.label(),
                format!("linux_{}", self.arch),
                "linux".to_string(),
                "unix".to_string(),
            ],
            Os::Darwin => vec![self.label(), "darwin".to_string(), "unix".to_string()],
            Os::Windows => vec![self.label(), "win".to_string()],
        }
    }
}

// ---- registry asset model ----

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum AssetBin {
    Single(String),
    Named(BTreeMap<String, String>),
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssetSpec {
    #[serde(default)]
    target: Option<OneOrMany<String>>,
    pub file: String,
    #[serde(default)]
    bin: Option<AssetBin>,
    /// Remaining registry keys (`ext`, `share`, ...), reachable through `{{source.asset.<key>}}`.
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl AssetSpec {
    fn targets(&self) -> Vec<&str> {
        match &self.target {
            None => Vec::new(),
            Some(OneOrMany::One(t)) => vec![t.as_str()],
            Some(OneOrMany::Many(ts)) => ts.iter().map(String::as_str).collect(),
        }
    }
}

pub fn parse_assets(value: &serde_json::Value) -> Result<Vec<AssetSpec>> {
    let parsed: OneOrMany<AssetSpec> = serde_json::from_value(value.clone())
        .context("malformed GitHub asset list in mason-registry")?;
    Ok(match parsed {
        OneOrMany::One(asset) => vec![asset],
        OneOrMany::Many(assets) => assets,
    })
}

/// Choose the asset for `host`: the first host candidate (see [`HostTarget::candidates`]) listed by any asset,
/// else an asset that declares no target at all.
pub fn select_asset<'a>(assets: &'a [AssetSpec], host: &HostTarget) -> Result<&'a AssetSpec> {
    let candidates = host.candidates();
    for candidate in &candidates {
        if let Some(asset) = assets
            .iter()
            .find(|a| a.targets().contains(&candidate.as_str()))
        {
            return Ok(asset);
        }
    }
    if let Some(asset) = assets.iter().find(|a| a.target.is_none()) {
        return Ok(asset);
    }
    let available: BTreeSet<&str> = assets.iter().flat_map(AssetSpec::targets).collect();
    bail!(
        "no release asset for host target {} (accepted: {}); available targets: {}",
        host.label(),
        candidates.join(", "),
        available.into_iter().collect::<Vec<_>>().join(", ")
    )
}

// ---- package URL ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubPurl {
    pub owner: String,
    pub repo: String,
    /// Release tag, percent-decoded (what `{{ version }}` expands to).
    pub version: String,
    version_encoded: String,
}

fn is_name_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn percent_decode(s: &str) -> Result<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| anyhow!("invalid percent-escape in '{s}'"))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).with_context(|| format!("'{s}' does not decode to UTF-8"))
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl GithubPurl {
    pub fn parse(purl: &str) -> Result<Self> {
        let rest = purl
            .strip_prefix("pkg:github/")
            .ok_or_else(|| anyhow!("'{purl}' is not a pkg:github source"))?;
        let rest = rest.split(['?', '#']).next().unwrap_or(rest);
        let (path, version_encoded) = rest
            .split_once('@')
            .ok_or_else(|| anyhow!("'{purl}' has no @version"))?;
        let mut segments = path.split('/');
        let (Some(owner), Some(repo), None) = (segments.next(), segments.next(), segments.next())
        else {
            bail!("'{purl}' must be pkg:github/<owner>/<repo>@<version>");
        };
        if !is_name_segment(owner) || !is_name_segment(repo) {
            bail!("'{purl}' has an invalid owner or repository name");
        }
        let valid_version = !version_encoded.is_empty()
            && version_encoded.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '~' | '%')
            });
        if !valid_version {
            bail!("'{purl}' has an invalid version");
        }
        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            version: percent_decode(version_encoded)?,
            version_encoded: version_encoded.to_string(),
        })
    }

    pub fn download_url(&self, base: &str, file: &str) -> String {
        format!(
            "{}/{}/{}/releases/download/{}/{}",
            base.trim_end_matches('/'),
            self.owner,
            self.repo,
            self.version_encoded,
            percent_encode(file)
        )
    }
}

// ---- registry templates ----

pub struct TemplateContext<'a> {
    pub version: &'a str,
    pub asset: Option<&'a AssetSpec>,
}

/// Split a registry `file` value `<release file>[:<destination>]`.
fn split_file(file: &str) -> (&str, Option<&str>) {
    match file.split_once(':') {
        Some((src, dest)) => (src, Some(dest)),
        None => (file, None),
    }
}

fn apply_filter(value: String, filter: &str) -> Result<String> {
    let filter = filter.trim();
    let (name, arg) = filter
        .split_once(char::is_whitespace)
        .unwrap_or((filter, ""));
    match name {
        "strip_prefix" => {
            let prefix = arg
                .trim()
                .strip_prefix('"')
                .and_then(|a| a.strip_suffix('"'))
                .ok_or_else(|| anyhow!("strip_prefix needs a quoted argument, got '{filter}'"))?;
            Ok(value.strip_prefix(prefix).unwrap_or(&value).to_string())
        }
        _ => bail!("unknown template filter '{filter}'"),
    }
}

fn lookup(path: &str, ctx: &TemplateContext) -> Result<String> {
    if path == "version" {
        return Ok(ctx.version.to_string());
    }
    let Some(key) = path.strip_prefix("source.asset.") else {
        bail!("unknown template variable '{path}'");
    };
    let asset = ctx
        .asset
        .ok_or_else(|| anyhow!("template variable '{path}' needs a selected asset"))?;
    let plain = TemplateContext {
        version: ctx.version,
        asset: None,
    };
    match key {
        "file" => {
            let rendered = render_template(&asset.file, &plain)?;
            let (src, dest) = split_file(&rendered);
            Ok(dest.unwrap_or(src).to_string())
        }
        "bin" => match &asset.bin {
            Some(AssetBin::Single(bin)) => render_template(bin, &plain),
            Some(AssetBin::Named(_)) => {
                bail!("'{path}' is a map of named binaries; reference one of its keys")
            }
            None => bail!("the selected asset declares no bin for '{path}'"),
        },
        _ => {
            if let Some(name) = key.strip_prefix("bin.") {
                return match &asset.bin {
                    Some(AssetBin::Named(map)) => map
                        .get(name)
                        .ok_or_else(|| anyhow!("the selected asset declares no bin named '{name}'"))
                        .and_then(|raw| render_template(raw, &plain)),
                    _ => bail!("the selected asset declares no named bins for '{path}'"),
                };
            }
            match asset.extra.get(key) {
                Some(serde_json::Value::String(s)) => render_template(s, &plain),
                _ => bail!("unknown template variable '{path}'"),
            }
        }
    }
}

/// Expand `{{ expr }}` placeholders. `expr` is a variable optionally followed by `| filter "arg"` stages
/// (the registry also spells the pipe `||` in one package; it is read as a pipe).
pub fn render_template(template: &str, ctx: &TemplateContext) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or_else(|| anyhow!("unterminated '{{{{' in template '{template}'"))?;
        let expr = &after[..end];
        let mut stages = expr.split('|');
        let head = stages.next().unwrap_or("").trim();
        let mut value = lookup(head, ctx).with_context(|| format!("in template '{template}'"))?;
        for filter in stages.filter(|f| !f.trim().is_empty()) {
            value =
                apply_filter(value, filter).with_context(|| format!("in template '{template}'"))?;
        }
        out.push_str(&value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Resolve the registry's package-level `bin` map against the selected asset into package-relative paths.
pub fn render_bins(
    entry_bin: &BTreeMap<String, String>,
    asset: &AssetSpec,
    version: &str,
) -> Result<BTreeMap<String, String>> {
    let ctx = TemplateContext {
        version,
        asset: Some(asset),
    };
    let mut rendered = BTreeMap::new();
    for (name, template) in entry_bin {
        let value = render_template(template, &ctx)?;
        let path = match value.split_once(':') {
            None => value.as_str(),
            Some(("exec", path)) => path,
            Some((kind, _)) => {
                bail!(
                    "bin '{name}' uses launcher kind '{kind}:', which the mason installer does not support"
                )
            }
        };
        let relative = archive::safe_relative(path).with_context(|| format!("bin '{name}'"))?;
        rendered.insert(name.clone(), relative.to_string_lossy().into_owned());
    }
    Ok(rendered)
}

// ---- download and install ----

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn download(url: &str, dest: &Path) -> Result<()> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("scheherazade-mason/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .context("build HTTP client")?;
    let mut response = tokio::time::timeout(STALL_TIMEOUT, client.get(url).send())
        .await
        .map_err(|_| {
            anyhow!(
                "GET {url} timed out after {}s waiting for a response",
                STALL_TIMEOUT.as_secs()
            )
        })?
        .with_context(|| format!("GET {url} failed"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("GET {url} failed: HTTP {status}");
    }
    let expected = response.content_length();
    let mut out = fs::File::create(dest).with_context(|| format!("create {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    loop {
        let chunk = tokio::time::timeout(STALL_TIMEOUT, response.chunk())
            .await
            .map_err(|_| {
                anyhow!(
                    "GET {url} stalled for {}s mid-download",
                    STALL_TIMEOUT.as_secs()
                )
            })?
            .with_context(|| format!("GET {url} broke mid-download"))?;
        let Some(chunk) = chunk else { break };
        hasher.update(&chunk);
        out.write_all(&chunk)
            .with_context(|| format!("write {}", dest.display()))?;
        written += chunk.len() as u64;
    }
    out.flush()
        .with_context(|| format!("write {}", dest.display()))?;
    if let Some(expected) = expected
        && expected != written
    {
        bail!("GET {url} was truncated: received {written} of {expected} bytes");
    }
    // mason-registry publishes no checksum for GitHub release assets, so the only integrity guarantees are TLS
    // and the length check above; the digest is logged so an install can be audited afterwards.
    warn!(
        url,
        "mason-registry provides no checksum for this release asset; not verified against a published digest"
    );
    info!(url, bytes = written, sha256 = %hex::encode(hasher.finalize()), "downloaded release asset");
    Ok(())
}

fn archive_dest(stage: &Path, file: &str, dest: Option<&str>) -> Result<PathBuf> {
    match dest {
        None => Ok(stage.to_path_buf()),
        Some(d) if d.ends_with('/') => Ok(stage.join(archive::safe_relative(d)?)),
        Some(d) => {
            bail!("file '{file}': archive destination '{d}' must be a directory ending in '/'")
        }
    }
}

fn file_dest(
    stage: &Path,
    file: &str,
    src: &str,
    dest: Option<&str>,
    strip_gz: bool,
) -> Result<PathBuf> {
    let name = dest.unwrap_or(src);
    if name.ends_with('/') {
        bail!("file '{file}': '{name}' is a directory but the asset is a single file");
    }
    let name = if strip_gz {
        name.strip_suffix(".gz").unwrap_or(name)
    } else {
        name
    };
    Ok(stage.join(archive::safe_relative(name)?))
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions()
        .mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o111))
        .with_context(|| format!("chmod +x {}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

/// Download `asset` from the release of `purl` (hosted at `base_url`), unpack it into `stage`, make the
/// resolved binaries executable and return the package's `bin` map as package-relative paths.
pub async fn install_asset(
    base_url: &str,
    purl: &GithubPurl,
    asset: &AssetSpec,
    entry_bin: &BTreeMap<String, String>,
    stage: &Path,
) -> Result<BTreeMap<String, String>> {
    let plain = TemplateContext {
        version: &purl.version,
        asset: None,
    };
    let file = render_template(&asset.file, &plain)?;
    let (src, dest) = split_file(&file);
    if src.is_empty() || src.contains(['/', '\\']) || src == ".." {
        bail!("asset file '{file}' must be a single release file name");
    }
    let kind = archive::classify(src)?;
    let dest_path = match kind {
        ArchiveKind::Zip | ArchiveKind::TarGz => archive_dest(stage, &file, dest)?,
        ArchiveKind::Gzip => file_dest(stage, &file, src, dest, true)?,
        ArchiveKind::Raw => file_dest(stage, &file, src, dest, false)?,
    };
    let bins = render_bins(entry_bin, asset, &purl.version)?;

    fs::create_dir_all(stage).with_context(|| format!("create {}", stage.display()))?;
    let scratch = stage.join(DOWNLOAD_SCRATCH);
    let _cleanup = RemoveOnDrop(scratch.clone());
    download(&purl.download_url(base_url, src), &scratch).await?;

    let unpack_scratch = scratch.clone();
    tokio::task::spawn_blocking(move || match kind {
        ArchiveKind::Zip => archive::extract_zip(&unpack_scratch, &dest_path),
        ArchiveKind::TarGz => archive::extract_tar_gz(&unpack_scratch, &dest_path),
        ArchiveKind::Gzip => archive::gunzip_file(&unpack_scratch, &dest_path),
        ArchiveKind::Raw => {
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("create {}", parent.display()))?;
            }
            fs::rename(&unpack_scratch, &dest_path)
                .with_context(|| format!("move download to {}", dest_path.display()))
        }
    })
    .await
    .context("unpack task failed")??;

    for (name, relative) in &bins {
        let path = stage.join(relative);
        if !path.is_file() {
            bail!(
                "release asset '{file}' does not contain '{relative}' (expected for bin '{name}')"
            );
        }
        make_executable(&path)?;
    }
    Ok(bins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{gz, serve, tar_gz, zip_bytes};
    use serde_json::json;

    fn rust_analyzer_assets() -> serde_json::Value {
        json!([
            {"target": "linux_x64_gnu", "file": "rust-analyzer-x86_64-unknown-linux-gnu.gz", "bin": "rust-analyzer-x86_64-unknown-linux-gnu"},
            {"target": "linux_arm64_gnu", "file": "rust-analyzer-aarch64-unknown-linux-gnu.gz", "bin": "rust-analyzer-aarch64-unknown-linux-gnu"},
            {"target": "linux_x64_musl", "file": "rust-analyzer-x86_64-unknown-linux-musl.gz", "bin": "rust-analyzer-x86_64-unknown-linux-musl"},
            {"target": "darwin_x64", "file": "rust-analyzer-x86_64-apple-darwin.gz", "bin": "rust-analyzer-x86_64-apple-darwin"},
            {"target": "darwin_arm64", "file": "rust-analyzer-aarch64-apple-darwin.gz", "bin": "rust-analyzer-aarch64-apple-darwin"},
            {"target": "win_x64", "file": "rust-analyzer-x86_64-pc-windows-msvc.zip", "bin": "rust-analyzer.exe"}
        ])
    }

    fn clangd_assets() -> serde_json::Value {
        json!([
            {"target": ["darwin_x64", "darwin_arm64"], "file": "clangd-mac-{{version}}.zip", "bin": "clangd_{{version}}/bin/clangd"},
            {"target": "linux_x64_gnu", "file": "clangd-linux-{{version}}.zip", "bin": "clangd_{{version}}/bin/clangd"},
            {"target": "win_x64", "file": "clangd-windows-{{version}}.zip", "bin": "clangd_{{version}}/bin/clangd.exe"}
        ])
    }

    fn host(os: &str, arch: &str, musl: bool) -> HostTarget {
        HostTarget::new(os, arch, musl).unwrap()
    }

    fn bins(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn host_target_maps_rust_names_to_registry_names() {
        assert_eq!(host("linux", "x86_64", false).label(), "linux_x64_gnu");
        assert_eq!(host("linux", "aarch64", false).label(), "linux_arm64_gnu");
        assert_eq!(host("linux", "x86_64", true).label(), "linux_x64_musl");
        assert_eq!(host("macos", "aarch64", false).label(), "darwin_arm64");
        assert_eq!(host("windows", "x86_64", false).label(), "win_x64");
        let err = HostTarget::new("freebsd", "x86_64", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("freebsd"), "{err}");
        let err = HostTarget::new("linux", "riscv64", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("riscv64"), "{err}");
    }

    #[test]
    fn candidates_fall_back_from_libc_specific_to_generic_targets() {
        assert_eq!(
            host("linux", "x86_64", false).candidates(),
            ["linux_x64_gnu", "linux_x64", "linux", "unix"]
        );
        assert_eq!(
            host("linux", "x86_64", true).candidates(),
            ["linux_x64_musl", "linux_x64", "linux", "unix"]
        );
        assert_eq!(
            host("macos", "aarch64", false).candidates(),
            ["darwin_arm64", "darwin", "unix"]
        );
        assert_eq!(
            host("windows", "x86_64", false).candidates(),
            ["win_x64", "win"]
        );
    }

    #[test]
    fn select_asset_picks_the_exact_libc_target() {
        let assets = parse_assets(&rust_analyzer_assets()).unwrap();
        let gnu = select_asset(&assets, &host("linux", "x86_64", false)).unwrap();
        assert_eq!(gnu.file, "rust-analyzer-x86_64-unknown-linux-gnu.gz");
        let musl = select_asset(&assets, &host("linux", "x86_64", true)).unwrap();
        assert_eq!(musl.file, "rust-analyzer-x86_64-unknown-linux-musl.gz");
    }

    #[test]
    fn select_asset_falls_back_from_libc_specific_to_the_generic_target() {
        let assets = parse_assets(&json!([
            {"target": "linux_x64", "file": "tool-linux-x64", "bin": "tool-linux-x64"},
            {"target": "win_x64", "file": "tool.exe", "bin": "tool.exe"}
        ]))
        .unwrap();
        let chosen = select_asset(&assets, &host("linux", "x86_64", false)).unwrap();
        assert_eq!(chosen.file, "tool-linux-x64");
    }

    #[test]
    fn select_asset_matches_a_target_listed_among_several() {
        let assets = parse_assets(&clangd_assets()).unwrap();
        let mac = select_asset(&assets, &host("macos", "aarch64", false)).unwrap();
        assert_eq!(mac.file, "clangd-mac-{{version}}.zip");
    }

    #[test]
    fn select_asset_prefers_a_specific_target_over_a_targetless_asset() {
        let assets = parse_assets(&json!([
            {"file": "any", "bin": "any"},
            {"target": "linux_x64", "file": "specific", "bin": "specific"}
        ]))
        .unwrap();
        assert_eq!(
            select_asset(&assets, &host("linux", "x86_64", false))
                .unwrap()
                .file,
            "specific"
        );
        let only_any = parse_assets(&json!([{"file": "any", "bin": "any"}])).unwrap();
        assert_eq!(
            select_asset(&only_any, &host("linux", "x86_64", false))
                .unwrap()
                .file,
            "any"
        );
    }

    #[test]
    fn select_asset_error_names_the_host_and_the_available_targets() {
        let assets = parse_assets(&clangd_assets()).unwrap();
        let err = select_asset(&assets, &host("linux", "aarch64", false))
            .unwrap_err()
            .to_string();
        assert!(err.contains("linux_arm64_gnu"), "{err}");
        for available in ["darwin_x64", "darwin_arm64", "linux_x64_gnu", "win_x64"] {
            assert!(err.contains(available), "{err}");
        }
    }

    #[test]
    fn parse_assets_accepts_a_single_object_and_rejects_garbage() {
        let single =
            parse_assets(&json!({"target": "linux_x64", "file": "t", "bin": "t"})).unwrap();
        assert_eq!(single.len(), 1);
        assert!(parse_assets(&json!("nope")).is_err());
        assert!(
            parse_assets(&json!([{"target": "linux_x64"}])).is_err(),
            "asset without file"
        );
    }

    #[test]
    fn purl_parses_owner_repo_and_version() {
        let purl = GithubPurl::parse("pkg:github/rust-lang/rust-analyzer@2026-12-14").unwrap();
        assert_eq!(
            (purl.owner.as_str(), purl.repo.as_str()),
            ("rust-lang", "rust-analyzer")
        );
        assert_eq!(purl.version, "2026-12-14");
        assert_eq!(
            purl.download_url("https://github.com", "ra.gz"),
            "https://github.com/rust-lang/rust-analyzer/releases/download/2026-12-14/ra.gz"
        );
    }

    #[test]
    fn purl_percent_decodes_the_version_for_templates_but_keeps_it_encoded_in_urls() {
        let purl =
            GithubPurl::parse("pkg:github/tectonic-typesetting/tectonic@tectonic%400.15.0?x=1")
                .unwrap();
        assert_eq!(purl.version, "tectonic@0.15.0");
        let url = purl.download_url("https://github.com", "t.tar.gz");
        assert!(
            url.ends_with("/releases/download/tectonic%400.15.0/t.tar.gz"),
            "{url}"
        );
    }

    #[test]
    fn purl_rejects_malformed_and_unsafe_input() {
        for bad in [
            "pkg:npm/foo@1",
            "pkg:github/onlyowner@1",
            "pkg:github/o/r",
            "pkg:github/o/r/extra@1",
            "pkg:github/../r@1",
            "pkg:github/o/r@",
            "pkg:github/o/r@1/../2",
        ] {
            assert!(GithubPurl::parse(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn download_url_percent_encodes_file_names() {
        let purl = GithubPurl::parse("pkg:github/o/r@v1").unwrap();
        let url = purl.download_url("http://h", "a b+c.zip");
        assert!(url.ends_with("/v1/a%20b%2Bc.zip"), "{url}");
    }

    fn render(tpl: &str, version: &str) -> Result<String> {
        render_template(
            tpl,
            &TemplateContext {
                version,
                asset: None,
            },
        )
    }

    #[test]
    fn templates_render_version_with_every_registry_spelling() {
        assert_eq!(
            render("clangd-{{version}}.zip", "23.1.0").unwrap(),
            "clangd-23.1.0.zip"
        );
        assert_eq!(
            render("clangd-{{ version }}.zip", "23.1.0").unwrap(),
            "clangd-23.1.0.zip"
        );
        assert_eq!(
            render("lsp-{{ version | strip_prefix \"v\" }}-x", "v1.2.3").unwrap(),
            "lsp-1.2.3-x"
        );
        assert_eq!(
            render(
                "t-{{ version || strip_prefix \"tectonic@\" }}",
                "tectonic@0.15.0"
            )
            .unwrap(),
            "t-0.15.0"
        );
        assert_eq!(
            render("{{ version | strip_prefix \"v\" }}", "2026-12-14").unwrap(),
            "2026-12-14"
        );
        assert_eq!(render("plain", "1").unwrap(), "plain");
    }

    #[test]
    fn templates_reject_unknown_expressions_instead_of_guessing() {
        for bad in [
            "{{ nope }}",
            "{{ version | upcase }}",
            "{{ version | strip_prefix }}",
            "{{_source.asset.bin_}}",
            "{{ version",
            "{{source.asset.bin}}",
        ] {
            assert!(render(bad, "1").is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn asset_references_resolve_file_bin_and_named_bins() {
        let assets = parse_assets(&json!([
            {"target": "linux_x64", "file": "lls-{{version}}.tar.gz:libexec/", "bin": {"lsp": "exec:libexec/bin/lls", "cli": "exec:libexec/bin/cli"}},
            {"target": "win_x64", "file": "raw-{{version}}", "bin": "raw-{{version}}", "ext": ".exe"}
        ]))
        .unwrap();
        let ctx = |asset| TemplateContext {
            version: "1.0",
            asset: Some(asset),
        };
        assert_eq!(
            render_template("{{source.asset.bin.lsp}}", &ctx(&assets[0])).unwrap(),
            "exec:libexec/bin/lls"
        );
        assert!(
            render_template("{{source.asset.bin}}", &ctx(&assets[0])).is_err(),
            "bin map needs a key"
        );
        assert_eq!(
            render_template("{{source.asset.file}}", &ctx(&assets[0])).unwrap(),
            "libexec/"
        );
        assert_eq!(
            render_template("{{source.asset.file}}", &ctx(&assets[1])).unwrap(),
            "raw-1.0"
        );
        assert_eq!(
            render_template("{{source.asset.bin}}", &ctx(&assets[1])).unwrap(),
            "raw-1.0"
        );
        assert_eq!(
            render_template("tool{{source.asset.ext}}", &ctx(&assets[1])).unwrap(),
            "tool.exe"
        );
    }

    #[test]
    fn rendered_bins_strip_exec_and_reject_unsupported_kinds_and_traversal() {
        let assets = parse_assets(&json!([
            {"target": "linux_x64", "file": "a.tar.gz:libexec/", "bin": "exec:libexec/bin/lls"}
        ]))
        .unwrap();
        let rendered =
            render_bins(&bins(&[("lls", "{{source.asset.bin}}")]), &assets[0], "1").unwrap();
        assert_eq!(rendered, bins(&[("lls", "libexec/bin/lls")]));

        for (entry, why) in [
            ("java_jar:{{source.asset.file}}", "java launcher kind"),
            ("node:extension/server.js", "node launcher kind"),
            ("../escape", "parent traversal"),
            ("/abs/tool", "absolute path"),
        ] {
            let err = render_bins(&bins(&[("t", entry)]), &assets[0], "1");
            assert!(err.is_err(), "{why}: {entry} must be rejected");
        }
    }

    // ---- download + install against a local HTTP server ----

    fn assert_executable(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o111,
                0o111,
                "{} is not executable: {mode:o}",
                path.display()
            );
        }
        #[cfg(not(unix))]
        assert!(path.exists());
    }

    async fn install(
        base: &str,
        purl: &str,
        assets: serde_json::Value,
        entry_bin: &[(&str, &str)],
        stage: &Path,
    ) -> Result<BTreeMap<String, String>> {
        let purl = GithubPurl::parse(purl)?;
        let assets = parse_assets(&assets)?;
        let asset = select_asset(&assets, &host("linux", "x86_64", false))?;
        install_asset(base, &purl, asset, &bins(entry_bin), stage).await
    }

    #[tokio::test]
    async fn installs_a_single_gzip_binary_and_marks_it_executable() {
        let base = serve(vec![(
            "/rust-lang/rust-analyzer/releases/download/2026-12-14/rust-analyzer-x86_64-unknown-linux-gnu.gz".into(),
            200,
            gz(b"#!/bin/sh\necho rust-analyzer\n"),
        )])
        .await;
        let stage = tempfile::tempdir().unwrap();
        let rendered = install(
            &base,
            "pkg:github/rust-lang/rust-analyzer@2026-12-14",
            rust_analyzer_assets(),
            &[("rust-analyzer", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap();
        assert_eq!(
            rendered,
            bins(&[("rust-analyzer", "rust-analyzer-x86_64-unknown-linux-gnu")])
        );
        let bin = stage.path().join("rust-analyzer-x86_64-unknown-linux-gnu");
        assert_eq!(
            std::fs::read(&bin).unwrap(),
            b"#!/bin/sh\necho rust-analyzer\n"
        );
        assert_executable(&bin);
        let leftovers: Vec<_> = std::fs::read_dir(stage.path()).unwrap().collect();
        assert_eq!(
            leftovers.len(),
            1,
            "the download scratch file must be removed: {leftovers:?}"
        );
    }

    #[tokio::test]
    async fn installs_a_tar_gz_into_the_destination_directory_named_by_the_file_suffix() {
        let base = serve(vec![(
            "/LuaLS/lua-language-server/releases/download/3.19.4/lls-3.19.4-linux-x64.tar.gz"
                .into(),
            200,
            tar_gz(&[
                ("bin/lls", b"#!/bin/sh\n", 0o644),
                ("locale/en.lua", b"x", 0o644),
            ]),
        )])
        .await;
        let stage = tempfile::tempdir().unwrap();
        let rendered = install(
            &base,
            "pkg:github/LuaLS/lua-language-server@3.19.4",
            json!([{"target": "linux_x64_gnu", "file": "lls-{{version}}-linux-x64.tar.gz:libexec/", "bin": "exec:libexec/bin/lls"}]),
            &[("lua-language-server", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap();
        assert_eq!(
            rendered,
            bins(&[("lua-language-server", "libexec/bin/lls")])
        );
        assert_executable(&stage.path().join("libexec/bin/lls"));
        assert!(stage.path().join("libexec/locale/en.lua").exists());
    }

    #[tokio::test]
    async fn installs_a_zip_with_a_versioned_top_level_directory() {
        let base = serve(vec![(
            "/clangd/clangd/releases/download/23.1.0/clangd-linux-23.1.0.zip".into(),
            200,
            zip_bytes(&[("clangd_23.1.0/bin/clangd", b"#!/bin/sh\n", 0o644)]),
        )])
        .await;
        let stage = tempfile::tempdir().unwrap();
        let rendered = install(
            &base,
            "pkg:github/clangd/clangd@23.1.0",
            clangd_assets(),
            &[("clangd", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap();
        assert_eq!(rendered, bins(&[("clangd", "clangd_23.1.0/bin/clangd")]));
        assert_executable(&stage.path().join("clangd_23.1.0/bin/clangd"));
    }

    #[tokio::test]
    async fn installs_a_raw_binary_under_its_downloaded_name() {
        let base = serve(vec![(
            "/o/r/releases/download/v1/tool-linux-x64".into(),
            200,
            b"#!/bin/sh\n".to_vec(),
        )])
        .await;
        let stage = tempfile::tempdir().unwrap();
        let rendered = install(
            &base,
            "pkg:github/o/r@v1",
            json!([{"target": "linux_x64_gnu", "file": "tool-linux-x64", "bin": "tool-linux-x64"}]),
            &[("tool", "{{source.asset.file}}")],
            stage.path(),
        )
        .await
        .unwrap();
        assert_eq!(rendered, bins(&[("tool", "tool-linux-x64")]));
        assert_executable(&stage.path().join("tool-linux-x64"));
    }

    #[tokio::test]
    async fn a_missing_release_asset_reports_the_url_and_status() {
        let base = serve(vec![]).await;
        let stage = tempfile::tempdir().unwrap();
        let err = install(
            &base,
            "pkg:github/o/r@v1",
            json!([{"target": "linux_x64_gnu", "file": "gone.gz", "bin": "gone"}]),
            &[("t", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("/o/r/releases/download/v1/gone.gz"), "{text}");
        assert!(text.contains("404"), "{text}");
        assert_eq!(
            std::fs::read_dir(stage.path()).unwrap().count(),
            0,
            "failed download left files behind"
        );
    }

    #[tokio::test]
    async fn a_bin_missing_from_the_archive_is_reported_with_its_expected_path() {
        let base = serve(vec![(
            "/o/r/releases/download/v1/a.zip".into(),
            200,
            zip_bytes(&[("other", b"x", 0o755)]),
        )])
        .await;
        let stage = tempfile::tempdir().unwrap();
        let err = install(
            &base,
            "pkg:github/o/r@v1",
            json!([{"target": "linux_x64_gnu", "file": "a.zip", "bin": "bin/tool"}]),
            &[("tool", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("bin/tool"), "{err}");
    }

    #[tokio::test]
    async fn an_archive_with_a_traversal_entry_fails_the_install() {
        let base = serve(vec![(
            "/o/r/releases/download/v1/evil.zip".into(),
            200,
            zip_bytes(&[("../../escaped", b"x", 0o755)]),
        )])
        .await;
        let work = tempfile::tempdir().unwrap();
        let stage = work.path().join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let err = install(
            &base,
            "pkg:github/o/r@v1",
            json!([{"target": "linux_x64_gnu", "file": "evil.zip", "bin": "tool"}]),
            &[("tool", "{{source.asset.bin}}")],
            &stage,
        )
        .await;
        assert!(err.is_err());
        assert!(!work.path().join("escaped").exists());
        assert!(!work.path().parent().unwrap().join("escaped").exists());
    }

    #[tokio::test]
    async fn unsupported_compression_fails_before_any_download() {
        let stage = tempfile::tempdir().unwrap();
        let err = install(
            "http://127.0.0.1:1",
            "pkg:github/o/r@v1",
            json!([{"target": "linux_x64_gnu", "file": "t.tar.xz", "bin": "t"}]),
            &[("t", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("not supported"), "{err}");
    }

    #[tokio::test]
    async fn an_archive_file_with_a_non_directory_destination_is_rejected() {
        let stage = tempfile::tempdir().unwrap();
        let err = install(
            "http://127.0.0.1:1",
            "pkg:github/o/r@v1",
            json!([{"target": "linux_x64_gnu", "file": "t.zip:renamed", "bin": "t"}]),
            &[("t", "{{source.asset.bin}}")],
            stage.path(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("renamed"), "{err}");
    }
}
