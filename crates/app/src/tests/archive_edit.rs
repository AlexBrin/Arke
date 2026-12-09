use super::*;
use crate::explorer::ops::OpFollowUp;
use arke_core::archive::browse::ArchiveFs;
use std::io::{Read, Write};

fn archive(path: &Path) {
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    writer
        .start_file("one.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"one").unwrap();
    writer.finish().unwrap();
}

fn filesystem() -> Arc<ArchiveFs> {
    Arc::new(ArchiveFs::new(
        Arc::new(arke_core::RealFs),
        Arc::new(|bytes| String::from_utf8_lossy(bytes).into_owned()),
    ))
}

fn run(view: &Entity<Explorer>, cx: &mut VisualTestContext, op: FileOp) {
    let generation = view.update(cx, |v, _| v.model.as_ref().unwrap().generation);
    view.update(cx, |view, cx| view.run_op(op, OpFollowUp::default(), cx));
    wait_until(cx, view, "archive operation", |v| {
        v.running.count() == 0
            && v.model
                .as_ref()
                .is_some_and(|model| model.complete && model.generation > generation)
    });
    assert!(view.update(cx, |v, _| v.error.is_none()));
}

#[gpui::test]
fn archive_file_operations_update_listing_without_using_shell(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("files.zip");
    archive(&path);
    let source = temp.path().join("source.txt");
    std::fs::write(&source, b"new").unwrap();
    let shell = Arc::new(FakeShell::default());
    let services = Services {
        fs: filesystem(),
        shell: Arc::<FakeShell>::clone(&shell),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (workspace, cx) = setup_workspace_services(cx, services, path.clone());
    let view = workspace.update(cx, |workspace, _| workspace.active_view().clone());
    wait_until(cx, &view, "load archive", loaded(path.to_str().unwrap()));
    run(
        &view,
        cx,
        FileOp::Copy {
            sources: vec![source],
            dest: path.clone(),
        },
    );
    assert!(view.update(cx, |v, _| names(v).contains(&"source.txt".to_owned())));
    run(
        &view,
        cx,
        FileOp::Rename {
            path: path.join("source.txt"),
            new_name: "renamed.txt".into(),
        },
    );
    assert!(view.update(cx, |v, _| names(v).contains(&"renamed.txt".to_owned())));
    run(
        &view,
        cx,
        FileOp::NewFolder {
            parent: path.clone(),
            name: "fresh".into(),
        },
    );
    assert!(view.update(cx, |v, _| names(v).contains(&"fresh".to_owned())));
    run(
        &view,
        cx,
        FileOp::Delete {
            paths: vec![path.join("renamed.txt")],
            recycle: false,
        },
    );
    assert!(!view.update(cx, |v, _| names(v).contains(&"renamed.txt".to_owned())));
    assert!(shell.ops.lock().is_empty());
    cx.simulate_keystrokes("ctrl-z");
    assert!(view.update(cx, |v, _| v.error.as_deref()
        == Some(&*t!("undo.unsupported"))));
}

#[gpui::test]
fn ctrl_s_saves_externally_edited_archive_file(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("files.zip");
    archive(&path);
    let shell = Arc::new(FakeShell::default());
    let services = Services {
        fs: filesystem(),
        shell: Arc::<FakeShell>::clone(&shell),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (workspace, cx) = setup_workspace_services(cx, services, path.clone());
    let view = workspace.update(cx, |workspace, _| workspace.active_view().clone());
    wait_until(cx, &view, "load archive", loaded(path.to_str().unwrap()));
    cx.simulate_keystrokes("down enter");
    wait_shell_in(cx, "opened working copy", || {
        !shell.opened.lock().is_empty()
    });
    let copy = shell.opened.lock()[0].clone();
    assert_ne!(copy, path.join("one.txt"));
    std::fs::write(copy, b"edited one").unwrap();
    cx.simulate_keystrokes("ctrl-s");
    wait_until(cx, &view, "saved edited file", |v| {
        v.running.count() == 0
            && v.model.as_ref().is_some_and(|model| {
                model
                    .entries
                    .iter()
                    .any(|entry| &*entry.name == "one.txt" && entry.size == 10)
            })
    });
    assert!(view.update(cx, |v, _| v.error.is_none()));
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut data = Vec::new();
    zip.by_name("one.txt")
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    assert_eq!(data, b"edited one");
}

#[gpui::test]
fn archive_delete_always_requests_confirmation(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("files.zip");
    archive(&path);
    let services = Services {
        fs: filesystem(),
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (workspace, cx) = setup_workspace_services(cx, services, path.clone());
    let view = workspace.update(cx, |workspace, _| workspace.active_view().clone());
    wait_until(cx, &view, "load archive", loaded(path.to_str().unwrap()));
    cx.simulate_keystrokes("down delete");
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.confirm_title().is_some()));
    cx.simulate_keystrokes("escape");
    assert_eq!(view.update(cx, |v, _| names(v)), ["one.txt"]);
}
