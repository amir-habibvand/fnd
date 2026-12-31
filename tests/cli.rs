use std::{fs, process::{Command, Output}};

fn fnd(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fnd")).args(args).env("FND_DIR", dir.join("settings")).output().unwrap()
}

#[test]
fn searches_names_and_contents() {
    let t = tempfile::tempdir().unwrap();
    let files = t.path().join("files");
    fs::create_dir_all(files.join("trips")).unwrap();
    fs::create_dir(t.path().join("settings")).unwrap();
    fs::write(t.path().join("settings/config.toml"), format!("folders = [{files:?}]")).unwrap();
    fs::write(files.join("trips/lisbon plan.md"), "Flight\nBook the hotel\n").unwrap();

    let out = fnd(t.path(), &["plan", "lisbon"]);
    assert!(String::from_utf8(out.stdout).unwrap().ends_with("/trips/lisbon plan.md\n"));

    let out = fnd(t.path(), &["-c", "book", "hotel", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((&v[0]["line"], &v[0]["text"]), (&2.into(), &"Book the hotel".into()));

    assert_eq!(fnd(t.path(), &["nowhere"]).status.code(), Some(1));
    assert_eq!(fnd(t.path(), &["/(/"]).status.code(), Some(2));
    // A word that is also a command can still be searched.
    assert_eq!(fnd(t.path(), &["--", "status"]).status.code(), Some(1));
    // The app is not running, so there is nothing to stop.
    assert!(fnd(t.path(), &["stop"]).status.success());
}

#[test]
fn reads_documents_only_when_asked() {
    let t = tempfile::tempdir().unwrap();
    let files = t.path().join("files");
    fs::create_dir(&files).unwrap();
    fs::create_dir(t.path().join("settings")).unwrap();
    fs::write(t.path().join("settings/config.toml"), format!("folders = [{files:?}]")).unwrap();
    // Not a real PDF, so it is tried once and then left alone.
    fs::write(files.join("broken.pdf"), "nothing").unwrap();
    let status = || -> serde_json::Value { serde_json::from_slice(&fnd(t.path(), &["status", "--json"]).stdout).unwrap() };

    let out = fnd(t.path(), &["-d", "anything"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8(out.stderr).unwrap().contains("1 PDFs and images are not read yet"));
    assert_eq!((&status()["documents_read"], &status()["documents_unread"]), (&0.into(), &1.into()));
    assert!(!fnd(t.path(), &["read", "words"]).status.success());
    assert!(String::from_utf8(fnd(t.path(), &["read", "ext:pdf"]).stdout).unwrap().contains("1 could not be read"));
    assert_eq!(status()["documents_unread"], 0);
    assert!(fnd(t.path(), &["forget"]).status.success());
    assert_eq!(status()["documents_unread"], 1);
}

#[test]
fn changes_settings() {
    let t = tempfile::tempdir().unwrap();
    let get = |name: &str| String::from_utf8(fnd(t.path(), &["config", "get", name]).stdout).unwrap();
    assert!(fnd(t.path(), &["config", "add", "skip", "~/Movies"]).status.success());
    assert!(get("skip").ends_with("~/Movies\n"));
    assert!(fnd(t.path(), &["config", "remove", "skip", "~/Movies"]).status.success());
    assert!(!get("skip").contains("Movies"));
    assert!(!fnd(t.path(), &["config", "set", "max_file_mb", "0"]).status.success());
    assert_eq!(get("max_file_mb"), "5\n");
    let login = Command::new(env!("CARGO_BIN_EXE_fnd")).args(["login", "status"]).env("HOME", t.path()).output().unwrap();
    assert_eq!(login.stdout, b"off\n");
}

/// Needs a desktop session.
#[test]
fn the_app_starts_with_broken_settings() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("settings")).unwrap();
    fs::write(t.path().join("settings/config.toml"), "oops = 1").unwrap();
    // A home folder of its own, because the default is to search all of it.
    let mut c = Command::new(env!("CARGO_BIN_EXE_fnd"));
    c.arg("app").env("HOME", t.path()).env("FND_DIR", t.path().join("settings")).env("FND_SNAPSHOT", t.path().join("window.png"));
    let out = c.output().unwrap();
    assert!(out.status.success() && t.path().join("window.png").exists(), "{out:?}");
}

#[test]
fn installs_and_removes_the_skill() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_fnd")).args(args).env("HOME", home.path()).output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap())
    };
    assert!(run(&["skill", "install", "--copy"]).1.contains("no AI agent was found"));
    for agent in [".claude", ".codex", ".copilot"] {
        fs::create_dir(home.path().join(agent)).unwrap();
    }
    // The test program is not inside an app, so there is nothing to link to.
    assert!(run(&["skill", "install"]).1.contains("use --copy"));
    let (ok, text) = run(&["skill", "install", "--copy"]);
    assert!(ok && text.lines().count() == 2, "{text}");
    let file = home.path().join(".claude/skills/fnd/SKILL.md");
    let skill = fs::read_to_string(&file).unwrap();
    assert!(skill.starts_with("---\nname: fnd\n"));
    assert_eq!(run(&["skill"]).1.trim(), skill.trim());
    // Another skill with the same name is left alone.
    fs::write(&file, "mine").unwrap();
    assert!(!run(&["skill", "install", "--copy"]).0);
    fs::write(&file, &skill).unwrap();
    assert!(run(&["skill", "remove"]).0 && !file.exists());
}
