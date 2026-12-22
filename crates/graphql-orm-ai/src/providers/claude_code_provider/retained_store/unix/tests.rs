//! Descriptor-level store tests that need its private parts.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use serde_json::json;

use super::super::super::tests_retained_support::{Storage, private_dir, private_file, storage};
use super::*;

/// A process ID no Linux system assigns.
const NO_SUCH_PID: i32 = 2_000_000_000;

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn open(path: &std::path::Path) -> OwnedFd {
    open_unmarked_root(path.to_str().unwrap()).unwrap()
}

fn record_path(storage: &Storage, pid: i32) -> PathBuf {
    storage.config.join(format!("sessions/{pid}.json"))
}

/// Writes a process record the way Claude Code 2.1.351 does.
fn record(storage: &Storage, pid: i32, session: Uuid, extra: serde_json::Value) -> PathBuf {
    private_dir(&storage.config.join("sessions"));
    let mut content = json!({
        "pid": pid,
        "sessionId": session,
        "cwd": storage.work(session),
        "procStart": "1",
    });
    for (key, value) in extra.as_object().unwrap() {
        content[key] = value.clone();
    }
    let path = record_path(storage, pid);
    let _ = std::fs::remove_file(&path);
    private_file(&path, &content.to_string());
    path
}

#[test]
fn deletion_still_proves_absence_in_a_root_with_very_many_names() {
    let storage = storage();
    let (id, neighbour) = (storage.seed(), storage.seed());
    // Every tenth name is a process record, which is also read. Hard links
    // make the names quickly; file systems limit the links to one file.
    let sessions = storage.config.join("sessions");
    private_dir(&sessions);
    for group in 0..4 {
        let source = sessions.join(format!("{group}.source"));
        private_file(&source, "");
        for index in 1..27_500 {
            let extension = if index % 10 == 0 { "json" } else { "old" };
            let name = format!("{}.{extension}", group * 27_500 + index);
            std::fs::hard_link(&source, sessions.join(name)).unwrap();
        }
    }
    assert!(std::fs::read_dir(&sessions).unwrap().count() >= 110_000);
    let own = record(&storage, NO_SUCH_PID, id, json!({}));
    let other = record(&storage, NO_SUCH_PID + 1, neighbour, json!({}));

    delete(&storage.retained, id).unwrap();
    assert!(!storage.work(id).exists() && !storage.project(id).exists());
    assert!(!own.exists());
    assert!(other.exists() && storage.transcript(neighbour).exists());
    // One name among all of these is still found.
    let hidden = Uuid::new_v4();
    private_file(&storage.config.join(format!("sessions/x{hidden}")), "x");
    assert!(delete(&storage.retained, hidden).is_err());
}

#[test]
fn a_session_with_very_many_files_is_removed_completely() {
    let storage = storage();
    let id = storage.seed();
    let own = storage.config.join(format!("tasks/{id}"));
    private_dir(&own.join("nested"));
    let source = own.join("0");
    for index in 0..12_000 {
        private_file(&own.join(index.to_string()), "");
    }
    assert!(source.exists());
    // More records than one batch holds.
    for pid in 0..=BATCH as i32 {
        record(&storage, NO_SUCH_PID + pid, id, json!({}));
    }
    delete(&storage.retained, id).unwrap();
    assert!(!own.exists());
    assert_eq!(
        std::fs::read_dir(storage.config.join("sessions"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_call_out_of_time_proves_nothing_and_a_later_one_continues() {
    let storage = storage();
    let id = storage.seed();
    record(&storage, NO_SUCH_PID, id, json!({}));
    for _ in 0..2 {
        assert!(matches!(
            delete_until(&storage.retained, id, Instant::now()),
            Err(ProviderError::Unavailable)
        ));
        assert!(storage.work(id).exists(), "still listed and pending");
    }
    // Nothing of the session is left but its directory: the scan itself must
    // also refuse to answer when it cannot finish.
    let config = open(&storage.config);
    assert!(matches!(
        has_leftover(
            &config,
            &id.to_string(),
            LEFTOVER_SCAN_DEPTH,
            Instant::now()
        ),
        Err(ProviderError::Unavailable)
    ));
    delete(&storage.retained, id).unwrap();
    assert!(!storage.work(id).exists());
}

#[test]
fn only_records_of_this_session_are_removed() {
    let storage = storage();
    let (id, neighbour) = (storage.seed(), storage.seed());
    let sessions = storage.config.join("sessions");
    let own = [
        record(&storage, NO_SUCH_PID, id, json!({})),
        // Written in another PID namespace, where the ID meant something else.
        record(
            &storage,
            std::process::id() as i32,
            id,
            json!({"pidDomain": "linux::pid:[1]"}),
        ),
    ];
    let kept = [
        record(&storage, NO_SUCH_PID + 1, neighbour, json!({})),
        sessions.join("7.json"),
        sessions.join("8.json"),
        sessions.join("09.json"),
        sessions.join("notes.json"),
    ];
    // Half-written, not JSON, or not a process record.
    for path in &kept[1..] {
        private_file(path, if path.ends_with("7.json") { "" } else { "{" });
    }
    symlink(storage.transcript(neighbour), sessions.join("9.json")).unwrap();
    delete(&storage.retained, id).unwrap();
    for path in own {
        assert!(!path.exists(), "{path:?}");
    }
    for path in kept {
        assert!(path.exists(), "{path:?}");
    }
    assert!(storage.transcript(neighbour).exists());

    // Names the session but is not provably its own record: neither removed
    // nor ignored.
    type Doubt = fn(&Storage, Uuid, Uuid);
    let doubts: [(&str, Doubt); 5] = [
        ("another session's record", |s, id, neighbour| {
            record(s, NO_SUCH_PID, neighbour, json!({"parent": id}));
        }),
        ("a record under another name", |s, id, _| {
            record(s, NO_SUCH_PID, id, json!({"pid": 5}));
        }),
        ("a truncated record", |s, id, _| {
            private_dir(&s.config.join("sessions"));
            private_file(
                &record_path(s, NO_SUCH_PID),
                &format!("{{\"sessionId\":\"{id}\""),
            );
        }),
        ("a record others may write", |s, id, _| {
            let path = record(s, NO_SUCH_PID, id, json!({}));
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o620)).unwrap();
        }),
        ("an oversized record", |s, id, _| {
            // The session ID comes after everything that is read.
            private_dir(&s.config.join("sessions"));
            let padding = " ".repeat(MAXIMUM_RECORD_BYTES as usize + 1);
            private_file(
                &record_path(s, NO_SUCH_PID),
                &format!("{{{padding}\"pid\":{NO_SUCH_PID},\"sessionId\":\"{id}\"}}"),
            );
        }),
    ];
    for (case, doubt) in doubts {
        let storage = self::storage();
        let (id, neighbour) = (storage.seed(), storage.seed());
        doubt(&storage, id, neighbour);
        let before = std::fs::read(record_path(&storage, NO_SUCH_PID)).unwrap();
        assert!(delete(&storage.retained, id).is_err(), "{case}");
        assert!(storage.work(id).exists(), "{case}");
        let after = std::fs::read(record_path(&storage, NO_SUCH_PID)).unwrap();
        assert_eq!(before, after, "{case}");
    }
}

/// Start time of a running process, as Claude Code records it.
#[cfg(target_os = "linux")]
fn started(pid: u32) -> String {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let (_, fields) = stat.rsplit_once(") ").unwrap();
    fields.split(' ').nth(19).unwrap().to_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn a_record_stays_while_its_process_runs() {
    let storage = storage();
    let id = storage.seed();
    let own = std::fs::read_link("/proc/self/ns/pid").unwrap();
    let domain = format!("linux:machine:{}", own.to_str().unwrap());
    // Runs until its input closes.
    let mut child = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let start = started(child.id());

    for (case, extra) in [
        ("the same process", json!({"procStart": start})),
        (
            "the same process and namespace",
            json!({"procStart": start, "pidDomain": domain}),
        ),
        ("no start time to compare", json!({"procStart": null})),
    ] {
        let path = record(&storage, pid, id, extra);
        assert!(
            matches!(
                delete(&storage.retained, id),
                Err(ProviderError::RateLimited)
            ),
            "{case}"
        );
        assert!(path.exists() && storage.work(id).exists(), "{case}");
    }

    // The same ID with another start time is a later, unrelated process.
    let reused = json!({"pid": pid, "procStart": "1", "pidDomain": domain});
    assert!(has_ended(&reused, pid));
    // Written in another namespace, the ID says nothing about this process.
    let foreign = json!({"pid": pid, "procStart": start, "pidDomain": "linux::pid:[1]"});
    assert!(has_ended(&foreign, pid));
    // Killed but not yet collected by its parent, it has ended.
    let path = record(&storage, pid, id, json!({"procStart": start}));
    child.kill().unwrap();
    // Waits for the exit without collecting it.
    rustix::process::waitid(
        rustix::process::WaitId::Pid(rustix::process::Pid::from_child(&child)),
        rustix::process::WaitIdOptions::EXITED | rustix::process::WaitIdOptions::NOWAIT,
    )
    .unwrap();
    delete(&storage.retained, id).unwrap();
    assert!(!path.exists() && !storage.work(id).exists());
    child.wait().unwrap();
}

/// Another session's process took over the process ID, and with it the file
/// name, between reading the record and moving it.
#[test]
fn a_record_that_turns_out_to_be_foreign_is_put_back() {
    let storage = storage();
    let (id, neighbour) = (storage.seed(), storage.seed());
    let session = id.to_string();
    let path = record(&storage, NO_SUCH_PID, neighbour, json!({}));
    let content = std::fs::read(&path).unwrap();
    let aside = storage
        .config
        .join(format!("sessions/{NO_SUCH_PID}.json.{id}.removing"));

    std::fs::rename(&path, &aside).unwrap();
    // The same state is found after a crash at this point.
    assert!(delete(&storage.retained, id).is_err());
    assert!(!aside.exists());
    assert_eq!(std::fs::read(&path).unwrap(), content);
    delete(&storage.retained, id).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), content);

    // A record written meanwhile is not replaced.
    std::fs::rename(&path, &aside).unwrap();
    private_file(&path, "newer");
    let sessions = open(&storage.config.join("sessions"));
    let (name, moved) = (
        format!("{NO_SUCH_PID}.json"),
        aside.file_name().unwrap().to_str().unwrap().to_owned(),
    );
    assert!(settle_aside(&sessions, &name, &moved, NO_SUCH_PID, &session).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"newer");
    assert_eq!(std::fs::read(&aside).unwrap(), content);

    // An own record left aside by a crash is finished off.
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(&aside).unwrap();
    std::fs::rename(record(&storage, NO_SUCH_PID, id, json!({})), &aside).unwrap();
    delete(&storage.retained, id).unwrap();
    assert!(!aside.exists() && !path.exists());
}

#[test]
fn removal_stays_on_one_file_system() {
    let storage = storage();
    let tasks = storage.config.join("tasks");
    private_dir(&tasks.join("empty"));
    private_dir(&tasks.join("full"));
    private_file(&tasks.join("full/file"), "x");
    let parent = open(&tasks);
    let here = Removal::under(&parent, false, soon()).unwrap();
    let elsewhere = Removal {
        device: here.device + 1,
        ..here
    };
    // The directory itself is a mount point.
    assert!(elsewhere.tree(&parent, "empty").is_err());
    assert!(tasks.join("empty").exists());
    // Something below it is.
    let full = open_dir(parent.as_fd(), "full").unwrap();
    assert!(elsewhere.empty(&full, MAXIMUM_TREE_DEPTH).is_err());
    assert!(tasks.join("full/file").exists());

    let here = Removal::under(&parent, false, soon()).unwrap();
    here.tree(&parent, "empty").unwrap();
    here.tree(&parent, "full").unwrap();
    assert_eq!(std::fs::read_dir(&tasks).unwrap().count(), 0);
}

/// Temporary directories hold links and sockets. They go without being
/// followed; elsewhere they still stop a deletion.
#[test]
fn a_launch_directory_is_removed_with_links_and_sockets() {
    let storage = storage();
    let id = storage.seed();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("keep"), "keep").unwrap();
    let temporary = storage.launch(id).join("tmp");
    private_dir(&temporary.join("nested"));
    symlink(outside.path(), temporary.join("nested/directory")).unwrap();
    symlink(outside.path().join("keep"), temporary.join("file")).unwrap();
    // Binding needs a short path, so bind elsewhere and move the socket in.
    let short = tempfile::tempdir().unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(short.path().join("s")).unwrap();
    std::fs::rename(short.path().join("s"), temporary.join("s")).unwrap();
    delete(&storage.retained, id).unwrap();
    assert!(!storage.launch(id).exists());
    assert_eq!(
        std::fs::read_to_string(outside.path().join("keep")).unwrap(),
        "keep"
    );

    // A second name could keep content alive, so it still counts.
    let id = storage.seed();
    private_dir(&storage.launch(id));
    let file = storage.launch(id).join("file");
    private_file(&file, "x");
    std::fs::hard_link(&file, outside.path().join("copy")).unwrap();
    assert!(delete(&storage.retained, id).is_err());
    assert!(storage.work(id).exists());
}

#[test]
fn a_hold_is_refused_on_a_directory_that_was_replaced() {
    let storage = storage();
    let id = storage.seed();
    let name = id.to_string();
    let working = open(&storage.working);
    let stale = open_dir(working.as_fd(), &name).unwrap();
    std::fs::remove_dir(storage.work(id)).unwrap();
    private_dir(&storage.work(id));
    assert!(matches!(
        lock(&working, stale, &name),
        Err(ProviderError::Rejected)
    ));
    let current = open_dir(working.as_fd(), &name).unwrap();
    assert!(matches!(lock(&working, current, &name), Ok(Some(_))));
}

/// A child that another thread is just spawning holds a copy of every
/// descriptor until it calls `exec`.
#[test]
fn a_hold_ends_even_while_a_copy_of_its_descriptor_is_open() {
    let storage = storage();
    let id = storage.seed();
    let held = super::open(&storage.retained, id).unwrap();
    let copy = held._directory.0.try_clone().unwrap();
    assert!(matches!(
        super::open(&storage.retained, id),
        Err(AdmissionRefusal::SessionUnused(
            crate::AiProviderUnusedSessionReason::SessionBusy
        ))
    ));
    drop(held);
    super::open(&storage.retained, id).unwrap();
    drop(copy);
}
