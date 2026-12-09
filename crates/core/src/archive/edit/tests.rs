use super::*;
use crate::Fs;
use crate::archive::browse::ArchiveFs;
use std::sync::atomic::AtomicBool;

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    writer.set_comment("archive comment").unwrap();
    for (name, data) in entries {
        writer
            .start_file(
                *name,
                SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored)
                    .unix_permissions(0o640)
                    .system(zip::System::Unix),
            )
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

fn contents(path: &Path, member: &str) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut data = Vec::new();
    zip.by_name(member).unwrap().read_to_end(&mut data).unwrap();
    data
}

fn fs() -> ArchiveFs {
    ArchiveFs::new(
        Arc::new(crate::RealFs),
        Arc::new(|raw| String::from_utf8_lossy(raw).into_owned()),
    )
}

#[test]
fn add_rename_delete_and_directory_preserve_untouched_entries() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(
        &archive,
        &[
            ("keep.txt", b"keep"),
            ("old/a.txt", b"a"),
            ("remove.txt", b"remove"),
        ],
    );
    let source = temp.path().join("source.txt");
    std::fs::write(&source, b"added").unwrap();
    update(
        &archive,
        &[
            Edit::Add {
                path: "added.txt".into(),
                source,
            },
            Edit::Rename {
                from: "old".into(),
                to: "renamed".into(),
            },
            Edit::Delete("remove.txt".into()),
            Edit::Directory("empty".into()),
            Edit::Empty("blank.txt".into()),
        ],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
    assert_eq!(contents(&archive, "keep.txt"), b"keep");
    assert_eq!(contents(&archive, "renamed/a.txt"), b"a");
    assert_eq!(contents(&archive, "added.txt"), b"added");
    let mut zip = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
    assert_eq!(zip.comment(), b"archive comment");
    let keep = zip.by_name("keep.txt").unwrap();
    assert_eq!(keep.compression(), zip::CompressionMethod::Stored);
    assert_eq!(keep.unix_mode().unwrap() & 0o777, 0o640);
    drop(keep);
    assert!(zip.by_name("remove.txt").is_err());
    assert!(zip.by_name("empty/").unwrap().is_dir());
    assert_eq!(zip.by_name("blank.txt").unwrap().size(), 0);
}

#[test]
fn duplicate_target_and_cancel_leave_original_bytes_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("one.txt", b"one"), ("two.txt", b"two")]);
    let original = std::fs::read(&archive).unwrap();
    let conflict = Edit::Rename {
        from: "one.txt".into(),
        to: "two.txt".into(),
    };
    assert!(update(&archive, &[conflict], &AtomicBool::new(false), &|_, _| {}).is_err());
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    let cancel = AtomicBool::new(false);
    assert!(
        update(
            &archive,
            &[Edit::Empty("new.txt".into())],
            &cancel,
            &|_, _| {
                cancel.store(true, Ordering::Relaxed);
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[test]
fn external_archive_change_is_not_overwritten() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    let other = temp.path().join("other.zip");
    write_zip(&archive, &[("a.txt", b"old")]);
    write_zip(&other, &[("b.txt", b"new")]);
    let external = std::fs::read(&other).unwrap();
    let changed = AtomicBool::new(false);
    let result = update(
        &archive,
        &[Edit::Empty("new.txt".into())],
        &AtomicBool::new(false),
        &|_, _| {
            if !changed.swap(true, Ordering::Relaxed) {
                std::fs::write(&archive, &external).unwrap();
            }
        },
    );
    assert!(result.is_err());
    assert_eq!(std::fs::read(&archive).unwrap(), external);
}

#[test]
fn corrupt_unchanged_entry_prevents_replacing_original() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("a.txt", b"unique body")]);
    let mut bytes = std::fs::read(&archive).unwrap();
    let offset = bytes
        .windows(b"unique body".len())
        .position(|window| window == b"unique body")
        .unwrap();
    bytes[offset] ^= 1;
    std::fs::write(&archive, &bytes).unwrap();
    assert!(
        update(
            &archive,
            &[Edit::Empty("new.txt".into())],
            &AtomicBool::new(false),
            &|_, _| {}
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&archive).unwrap(), bytes);
}

#[test]
fn several_external_files_save_together_and_other_member_updates_do_not_conflict() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("a.txt", b"a"), ("b.txt", b"b")]);
    let fs = fs();
    drop(fs.read_dir(&archive).unwrap());
    let a = fs.local_path(&archive.join("a.txt")).unwrap();
    let b = fs.local_path(&archive.join("b.txt")).unwrap();
    fs.edit_archive(
        &archive,
        &[Edit::Empty("unrelated.txt".into())],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
    std::fs::write(a, b"changed a").unwrap();
    std::fs::write(b, b"changed b").unwrap();
    assert_eq!(
        fs.save_archive_changes(&archive, &AtomicBool::new(false), &|_, _| {})
            .unwrap(),
        2
    );
    assert_eq!(contents(&archive, "a.txt"), b"changed a");
    assert_eq!(contents(&archive, "b.txt"), b"changed b");
    assert_eq!(
        fs.save_archive_changes(&archive, &AtomicBool::new(false), &|_, _| {})
            .unwrap(),
        0
    );
}

#[test]
fn saving_does_not_resurrect_deleted_or_replaced_members() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("a.txt", b"a")]);
    let fs = fs();
    drop(fs.read_dir(&archive).unwrap());
    let a = fs.local_path(&archive.join("a.txt")).unwrap();
    std::fs::write(&a, b"editing").unwrap();
    fs.edit_archive(
        &archive,
        &[Edit::Delete("a.txt".into())],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
    let original = std::fs::read(&archive).unwrap();
    assert!(
        fs.save_archive_changes(&archive, &AtomicBool::new(false), &|_, _| {})
            .is_err()
    );
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    assert_eq!(std::fs::read(a).unwrap(), b"editing");
}

#[test]
fn edited_copy_is_recovered_after_filesystem_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    let recovery = temp.path().join("recovery");
    write_zip(&archive, &[("session.json", b"original")]);
    let first = fs().with_recovery_dir(Some(recovery.clone()));
    drop(first.read_dir(&archive).unwrap());
    let copy = first.local_path(&archive.join("session.json")).unwrap();
    std::fs::write(&copy, b"edited").unwrap();
    drop(first);
    assert!(copy.exists());
    let second = fs().with_recovery_dir(Some(recovery));
    drop(second.read_dir(&archive).unwrap());
    assert_eq!(
        second
            .save_archive_changes(&archive, &AtomicBool::new(false), &|_, _| {})
            .unwrap(),
        1
    );
    assert_eq!(contents(&archive, "session.json"), b"edited");
}

#[test]
fn writers_serialize_updates_to_one_archive() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("a.txt", b"a")]);
    std::thread::scope(|scope| {
        for name in ["b.txt", "c.txt"] {
            let archive = &archive;
            scope.spawn(move || {
                update(
                    archive,
                    &[Edit::Empty(name.into())],
                    &AtomicBool::new(false),
                    &|_, _| {},
                )
                .unwrap();
            });
        }
    });
    assert!(contents(&archive, "b.txt").is_empty());
    assert!(contents(&archive, "c.txt").is_empty());
}

#[test]
#[cfg(windows)]
fn child_process_archive_writer() {
    let Some(path) = std::env::var_os("ARKE_ARCHIVE_LOCK_TEST") else {
        return;
    };
    let archive = PathBuf::from(path);
    std::fs::write(archive.with_extension("ready"), b"ready").unwrap();
    update(
        &archive,
        &[Edit::Empty("child.txt".into())],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
}

#[test]
#[cfg(windows)]
fn named_mutex_serializes_a_writer_in_another_process() {
    use std::os::windows::process::CommandExt as _;
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("a.txt", b"a")]);
    let cancel = AtomicBool::new(false);
    let writer = lock::acquire(&archive, &cancel).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "archive::edit::tests::child_process_archive_writer",
        ])
        .env("ARKE_ARCHIVE_LOCK_TEST", &archive)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !archive.with_extension("ready").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(archive.with_extension("ready").exists());
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(child.try_wait().unwrap().is_none());
    drop(writer);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(contents(&archive, "child.txt").is_empty());
}

#[test]
fn ordinary_files_open_when_recovery_directory_is_unavailable() {
    let temp = tempfile::tempdir().unwrap();
    let plain = temp.path().join("plain.txt");
    let not_directory = temp.path().join("not-a-directory");
    std::fs::write(&plain, b"ordinary").unwrap();
    std::fs::write(&not_directory, b"file").unwrap();
    let fs = fs().with_recovery_dir(Some(not_directory));
    assert_eq!(fs.local_path(&plain).unwrap(), plain);
}

#[test]
fn recovery_handles_a_commit_completed_before_manifest_update() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    let recovery = temp.path().join("recovery");
    write_zip(&archive, &[("a.txt", b"original")]);
    let expected = version(&archive, Path::new("a.txt")).unwrap();
    let first = fs().with_recovery_dir(Some(recovery.clone()));
    drop(first.read_dir(&archive).unwrap());
    let copy = first.local_path(&archive.join("a.txt")).unwrap();
    std::fs::write(&copy, b"edited").unwrap();
    update(
        &archive,
        &[Edit::Replace {
            path: "a.txt".into(),
            source: copy,
            expected,
        }],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
    drop(first);
    let second = fs().with_recovery_dir(Some(recovery));
    drop(second.read_dir(&archive).unwrap());
    assert_eq!(
        second
            .save_archive_changes(&archive, &AtomicBool::new(false), &|_, _| {})
            .unwrap(),
        0
    );
    assert_eq!(contents(&archive, "a.txt"), b"edited");
}

#[test]
fn encrypted_archives_are_not_rewritten() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("encrypted.zip");
    let original = include_bytes!("../tests/fixtures/aes.zip");
    std::fs::write(&archive, original).unwrap();
    assert!(!writable(&archive));
    assert!(
        update(
            &archive,
            &[Edit::Empty("new.txt".into())],
            &AtomicBool::new(false),
            &|_, _| {}
        )
        .is_err()
    );
    assert_eq!(std::fs::read(archive).unwrap(), original);
}

#[test]
fn unicode_directories_can_be_renamed() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("папка/файл.txt", b"contents")]);
    update(
        &archive,
        &[Edit::Rename {
            from: "папка".into(),
            to: "новая папка".into(),
        }],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
    assert_eq!(contents(&archive, "новая папка/файл.txt"), b"contents");
}

#[test]
fn raw_copy_cancellation_does_not_retry_reads() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    std::fs::write(&source, b"data").unwrap();
    let cancel = AtomicBool::new(true);
    let mut reader = Cancellable {
        inner: File::open(source).unwrap(),
        cancel: &cancel,
    };
    let error = std::io::copy(&mut reader, &mut io::sink()).unwrap_err();
    assert_ne!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn editing_capability_survives_catalog_eviction() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    write_zip(&archive, &[("a.txt", b"a")]);
    let fs = fs();
    drop(fs.read_dir(&archive).unwrap());
    for i in 0..10 {
        let other = temp.path().join(format!("other-{i}.zip"));
        write_zip(&other, &[("b.txt", b"b")]);
        drop(fs.read_dir(&other).unwrap());
    }
    assert!(fs.archive_writable(&archive));
    fs.edit_archive(
        &archive,
        &[Edit::Empty("new.txt".into())],
        &AtomicBool::new(false),
        &|_, _| {},
    )
    .unwrap();
    assert!(contents(&archive, "new.txt").is_empty());
}
