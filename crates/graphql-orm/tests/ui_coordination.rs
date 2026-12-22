#[allow(dead_code)]
#[path = "support/ui.rs"]
mod ui;

#[test]
fn live_ui_lock_cannot_be_stolen_when_its_timestamp_is_stale() {
    let owner = ui::lock_project();
    // Reproduce the stale-heartbeat condition without a sleep or CPU load.
    owner
        .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
        .unwrap();
    let contender = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(ui::lock_path())
        .unwrap();
    assert!(matches!(
        contender.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    // Closing the handle is not enough: a child forked by the other test holds
    // an inherited descriptor, and so the lock, until it reaches exec.
    owner.unlock().expect("release the UI lock");
    contender
        .try_lock()
        .expect("released lock becomes available");
}

#[test]
fn ui_lock_follows_cargos_configured_target_directory() {
    // Use a child to change Cargo configuration without mutating the test
    // process's environment while other tests may be accessing it.
    const CONFIGURED_TARGET: &str = "GRAPHQL_ORM_UI_TEST_CONFIGURED_TARGET";
    if let Some(target) = std::env::var_os(CONFIGURED_TARGET) {
        let target = std::path::PathBuf::from(target);
        assert_eq!(ui::lock_path(), target.join("graphql-orm-ui.lock"));

        // Start cold, then simulate Cargo writing its shorter project lockfile.
        let project = target.join("tests/trybuild/graphql-orm");
        let generated = project.join("Cargo.lock");
        let sibling = project.join("Cargo.toml");
        drop(ui::lock_project());
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(&generated, "version = 4\n").unwrap();
        std::fs::write(&sibling, "[workspace]\n").unwrap();

        let _owner = ui::lock_project();
        assert!(
            !generated.try_exists().unwrap(),
            "trybuild would reuse the old lockfile"
        );
        assert_eq!(std::fs::read_to_string(sibling).unwrap(), "[workspace]\n");
        return;
    }

    let target = ui::lock_path()
        .parent()
        .unwrap()
        .join(format!("configured-ui-target-{}", std::process::id()));
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ui_lock_follows_cargos_configured_target_directory",
        ])
        .env_remove("CARGO_TARGET_DIR")
        .env("CARGO_BUILD_TARGET_DIR", &target)
        .env(CONFIGURED_TARGET, &target)
        .output()
        .expect("run UI coordination regression with a Cargo target override");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
