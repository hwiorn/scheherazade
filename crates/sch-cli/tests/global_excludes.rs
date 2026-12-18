//! The user-wide git excludes file is honoured by the indexer, checked through the real
//! binary because the file location comes from the environment of the process.

use std::process::Command;

#[test]
fn global_git_ignore_file_hides_files_from_the_index() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let config_home = root.path().join("xdg");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    std::fs::create_dir_all(config_home.join("git")).unwrap();
    std::fs::write(config_home.join("git/ignore"), "scratch_global.rs\n").unwrap();
    std::fs::write(project.join("kept.rs"), "pub fn kept() {}\n").unwrap();
    std::fs::write(project.join("scratch_global.rs"), "pub fn scratch() {}\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_scheherazade"))
        .arg("--project")
        .arg(&project)
        .arg("index")
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", &config_home)
        .env("SCHEHERAZADE_NO_WATCH", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        json["stats"]["files"], 1,
        "only kept.rs may be indexed: {json}"
    );
}
