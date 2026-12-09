use super::*;
use std::fs::{self, File};
use std::io::{Cursor, Write};

fn filesystem() -> ArchiveFs {
    ArchiveFs::new(
        Arc::new(crate::RealFs),
        Arc::new(|raw| String::from_utf8_lossy(raw).into_owned()),
    )
}

fn zip_file(path: &Path, contents: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, bytes) in contents {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

fn names(fs: &ArchiveFs, path: &Path) -> Vec<String> {
    fs.read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().name.to_string())
        .collect()
}

#[test]
fn zip_navigation_builds_implicit_folders_without_extracting() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    let mut contents: Vec<_> = (0..350)
        .map(|i| (format!("folder/file-{i}.txt"), b"data".as_slice()))
        .collect();
    contents.push(("root.txt".into(), b"root"));
    zip_file(
        &archive,
        &contents
            .iter()
            .map(|(name, bytes)| (name.as_str(), *bytes))
            .collect::<Vec<_>>(),
    );
    let fs = filesystem();
    assert_eq!(names(&fs, &archive), ["folder", "root.txt"]);
    assert_eq!(names(&fs, &archive.join("folder")).len(), 350);
    assert!(fs.copies.lock().is_empty());
    assert!(fs.stat(&archive.join("folder")).unwrap().is_dir_like());
    assert_eq!(
        fs.stat(&archive.join("folder/file-10.txt")).unwrap().size,
        4
    );
    assert!(fs.is_archive_path(&archive));
    assert!(!fs.is_archive_path(temp.path()));
    assert!(fs.read_dir(&archive.join("missing")).is_err());
    assert!(fs.read_dir(&archive.join("root.txt")).is_err());
}

#[test]
fn opening_extracts_only_the_selected_file_and_reuses_copy() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    zip_file(&archive, &[("a/one.txt", b"one"), ("b/two.txt", b"two")]);
    let fs = filesystem();
    let path = archive.join("b/two.txt");
    let copy = fs.local_path(&path).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), b"two");
    let copies = fs.copies.lock();
    assert_eq!(copies.len(), 1);
    assert!(!copies[0].path().join("a").exists());
    drop(copies);
    assert_eq!(fs.local_path(&path).unwrap(), copy);
    assert_eq!(fs.read(&path, 10).unwrap(), b"two");
    assert!(fs.read(&path, 2).is_err());
    assert_eq!(fs.read_head(&path, 2).unwrap(), b"tw");
}

#[test]
fn changing_archive_reloads_catalog_and_preserves_opened_copy() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    zip_file(&archive, &[("old.txt", b"old")]);
    let fs = filesystem();
    let old = fs.local_path(&archive.join("old.txt")).unwrap();
    zip_file(&archive, &[("new.txt", b"new contents")]);
    assert_eq!(names(&fs, &archive), ["new.txt"]);
    assert_eq!(std::fs::read(old).unwrap(), b"old");
    assert!(fs.stat(&archive.join("old.txt")).is_err());
}

#[test]
fn unsafe_entries_are_hidden_and_real_folders_with_archive_extensions_work() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("files.zip");
    zip_file(
        &archive,
        &[("../escape.txt", b"bad"), ("safe.txt", b"safe")],
    );
    let fs = filesystem();
    assert_eq!(names(&fs, &archive), ["safe.txt"]);
    let folder = temp.path().join("folder.zip");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("ordinary.txt"), b"ordinary").unwrap();
    assert_eq!(names(&fs, &folder), ["ordinary.txt"]);
    assert!(!fs.is_archive_path(&folder));
}

#[test]
fn tar_and_gzip_tar_support_navigation_and_selected_extraction() {
    let temp = tempfile::tempdir().unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    for (name, bytes) in [("dir/one.txt", b"one"), ("other.txt", b"two")] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, Cursor::new(bytes))
            .unwrap();
    }
    let bytes = tar.into_inner().unwrap();
    let plain = temp.path().join("files.tar");
    std::fs::write(&plain, &bytes).unwrap();
    let gz = temp.path().join("files.tar.gz");
    let mut encoder =
        flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::default());
    encoder.write_all(&bytes).unwrap();
    encoder.finish().unwrap();
    for archive in [plain, gz] {
        let fs = filesystem();
        assert_eq!(names(&fs, &archive), ["dir", "other.txt"]);
        assert_eq!(fs.read(&archive.join("dir/one.txt"), 10).unwrap(), b"one");
        assert!(!fs.copies.lock()[0].path().join("other.txt").exists());
    }
}

#[test]
fn seven_zip_supports_navigation_and_selected_extraction() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("one.txt"), b"one").unwrap();
    fs::write(source.join("two.txt"), b"two").unwrap();
    let archive = temp.path().join("files.7z");
    let mut writer = sevenz_rust2::ArchiveWriter::create(&archive).unwrap();
    for name in ["one.txt", "two.txt"] {
        writer
            .push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file(&format!("dir/{name}")),
                Some(File::open(source.join(name)).unwrap()),
            )
            .unwrap();
    }
    writer.finish().unwrap();
    let fs = filesystem();
    let root = names(&fs, &archive);
    assert!(!root.is_empty());
    let catalog = fs.catalog(&archive).unwrap();
    let one = catalog
        .entries
        .keys()
        .find(|path| path.file_name().is_some_and(|name| name == "one.txt"))
        .unwrap();
    assert_eq!(fs.read(&archive.join(one), 10).unwrap(), b"one");
    assert_eq!(fs.copies.lock().len(), 1);
}

#[test]
fn broken_archives_fail_without_extraction() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("broken.zip");
    fs::write(&archive, b"not a zip").unwrap();
    let fs = filesystem();
    assert!(fs.read_dir(&archive).is_err());
    assert!(fs.is_archive_path(&archive));
    assert!(fs.copies.lock().is_empty());
}

#[test]
fn split_zip_navigation_and_opening_use_all_parts() {
    let temp = tempfile::tempdir().unwrap();
    let whole = temp.path().join("whole.zip");
    zip_file(&whole, &[("dir/one.txt", b"one")]);
    let bytes = fs::read(&whole).unwrap();
    let middle = bytes.len() / 2;
    let archive = temp.path().join("split.zip.001");
    fs::write(&archive, &bytes[..middle]).unwrap();
    fs::write(temp.path().join("split.zip.002"), &bytes[middle..]).unwrap();
    let fs = filesystem();
    assert_eq!(names(&fs, &archive), ["dir"]);
    assert_eq!(fs.read(&archive.join("dir/one.txt"), 10).unwrap(), b"one");
}

#[test]
fn duplicate_file_paths_are_rejected_instead_of_opening_another_entry() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("ambiguous.tar");
    let mut writer = tar::Builder::new(File::create(&archive).unwrap());
    for bytes in [b"one", b"two"] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        writer
            .append_data(&mut header, "same.txt", Cursor::new(bytes))
            .unwrap();
    }
    writer.finish().unwrap();
    let fs = filesystem();
    assert!(fs.read_dir(&archive).is_err());
    assert!(fs.copies.lock().is_empty());
}

#[test]
fn directory_service_lists_archives_without_following_folder_shortcuts() {
    use crate::{DirService, IoEvent, ListOptions, SortSpec};
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("shortcut.zip");
    zip_file(
        &archive,
        &[
            (
                "desktop.ini",
                b"[.ShellClassInfo]\nCLSID2={0AFACED1-E828-11D1-9187-B532F1E9575D}",
            ),
            ("target.lnk", b"shortcut"),
        ],
    );
    let fs = Arc::new(filesystem());
    let (tx, rx) = flume::unbounded();
    let service = DirService::new(
        Arc::<ArchiveFs>::clone(&fs),
        Arc::new(move |event| {
            let _ = tx.send(event);
        }),
    );
    service.navigate(
        archive,
        ListOptions {
            sort: SortSpec::default(),
            show_hidden: true,
            watch: true,
            follow_shortcut: true,
        },
    );
    match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        IoEvent::Listing {
            entries, complete, ..
        } => {
            assert!(complete);
            assert_eq!(entries.len(), 2);
        }
        other => panic!("expected archive listing, got {other:?}"),
    }
    assert!(fs.copies.lock().is_empty());
}
