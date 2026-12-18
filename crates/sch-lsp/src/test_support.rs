//! Fixtures for tests that run fake installers.

use sch_mason::MasonManager;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

/// Writing an executable while another thread forks makes exec fail with ETXTBSY; tests that write a fake
/// installer and then run it hold this lock.
pub(crate) fn spawn_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fake `npm` that records each invocation, takes `delay` seconds and then lays down the package binary.
pub(crate) fn fake_npm(dir: &Path, counter: &Path, delay: &str, binary: &str, succeed: bool) {
    let body = if succeed {
        format!(
            "echo run >> {c}\nsleep {delay}\nprefix=$3\nmkdir -p \"$prefix/node_modules/.bin\"\nprintf '#!/bin/sh\\nexit 0\\n' > \"$prefix/node_modules/.bin/{binary}\"\nchmod +x \"$prefix/node_modules/.bin/{binary}\"",
            c = counter.display()
        )
    } else {
        format!(
            "echo run >> {c}\nsleep {delay}\necho boom >&2\nexit 1",
            c = counter.display()
        )
    };
    script(dir, "npm", &body);
}

pub(crate) fn mason_with(root: &Path, tools: &Path, package: &str) -> Arc<MasonManager> {
    let mgr = MasonManager::new(root.to_path_buf()).with_search_path(vec![
        tools.to_path_buf(),
        "/usr/bin".into(),
        "/bin".into(),
    ]);
    let cache = mgr.registry_cache_path();
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let registry = json!([{
        "name": package,
        "source": {"id": format!("pkg:npm/{package}@1.0.0")},
        "bin": {package: format!("npm:{package}")}
    }]);
    fs::write(&cache, serde_json::to_vec(&registry).unwrap()).unwrap();
    Arc::new(mgr)
}
