//! ZIP operations share the queue and progress reporting used by ordinary file operations

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arke_core::Fs;
use arke_core::archive::edit::Edit;
use gpui::{Context, Window};
use rust_i18n::t;

use super::ops::OpFollowUp;
use super::{AppEvent, Explorer, spawn_thread};
use crate::shell::{FileOp, OpOutcome, OpProgress, ShellError};

fn relative(fs: &dyn Fs, path: &Path) -> Result<(PathBuf, PathBuf), ShellError> {
    let root = fs
        .archive_root(path)
        .ok_or_else(arke_core::archive::edit::unsupported)?;
    let member = path
        .strip_prefix(&root)
        .map_err(std::io::Error::other)?
        .to_path_buf();
    Ok((root, member))
}

pub(super) fn run(
    fs: &dyn Fs,
    op: &FileOp,
    progress: &OpProgress,
) -> Result<OpOutcome, ShellError> {
    let (archive, edits) = changes(fs, op)?;
    let result = fs.edit_archive(&archive, &edits, &progress.cancel, &|done, total| {
        progress.work_done.store(done, Ordering::Relaxed);
        progress.work_total.store(total, Ordering::Relaxed);
    });
    match result {
        Ok(()) => Ok(OpOutcome::Done),
        Err(_error) if progress.cancel.load(Ordering::Relaxed) => Ok(OpOutcome::Cancelled),
        Err(error) => Err(error.into()),
    }
}

fn changes(fs: &dyn Fs, op: &FileOp) -> Result<(PathBuf, Vec<Edit>), ShellError> {
    let mut edits = Vec::new();
    let archive = match op {
        FileOp::Copy { sources, dest } => {
            let (root, parent) = relative(fs, dest)?;
            for source in sources {
                if source
                    .parent()
                    .is_some_and(|parent| fs.is_archive_path(parent))
                {
                    return Err(arke_core::archive::edit::unsupported().into());
                }
                let name = source
                    .file_name()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
                edits.push(Edit::Add {
                    path: parent.join(name),
                    source: source.clone(),
                });
            }
            root
        }
        FileOp::Delete { paths, .. } => {
            let first = paths
                .first()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
            let (root, _) = relative(fs, first)?;
            for path in paths {
                let (other, member) = relative(fs, path)?;
                if root != other {
                    return Err(arke_core::archive::edit::unsupported().into());
                }
                edits.push(Edit::Delete(member));
            }
            root
        }
        FileOp::Rename { path, new_name } => {
            let (root, member) = relative(fs, path)?;
            edits.push(Edit::Rename {
                from: member.clone(),
                to: member.with_file_name(new_name),
            });
            root
        }
        FileOp::RenameMany { items } => {
            let (root, _) = relative(
                fs,
                &items
                    .first()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?
                    .0,
            )?;
            for (path, name) in items {
                let (other, member) = relative(fs, path)?;
                if root != other {
                    return Err(arke_core::archive::edit::unsupported().into());
                }
                edits.push(Edit::Rename {
                    from: member.clone(),
                    to: member.with_file_name(name),
                });
            }
            root
        }
        FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
            let (root, member) = relative(fs, parent)?;
            edits.push(if matches!(op, FileOp::NewFolder { .. }) {
                Edit::Directory(member.join(name))
            } else {
                Edit::Empty(member.join(name))
            });
            root
        }
        FileOp::Move { .. } => {
            return Err(std::io::Error::other(t!("error.archive_copy_only").into_owned()).into());
        }
    };
    Ok((archive, edits))
}

impl Explorer {
    pub(super) fn save_archive_changes(
        &mut self,
        _: &super::ops::SaveArchiveChanges,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut path) = self.current_path().map(PathBuf::from) else {
            return;
        };
        if !self.services.fs.is_archive_path(&path) {
            return;
        }
        if let [(selected, _)] = self.menu_targets().as_slice() {
            path.clone_from(selected);
        }
        if !self.services.fs.archive_writable(&path) {
            self.error = Some(t!("error.archive_read_only").into_owned());
            cx.notify();
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        self.running.start();
        let (job, progress) = self.track_op("op.save_archive", None, true, cx);
        spawn_thread("archive-save", move || {
            let result = fs.save_archive_changes(&path, &progress.cancel, &|done, total| {
                progress.work_done.store(done, Ordering::Relaxed);
                progress.work_total.store(total, Ordering::Relaxed);
            });
            let result = match result {
                Ok(_) => Ok(OpOutcome::Done),
                Err(_error) if progress.cancel.load(Ordering::Relaxed) => Ok(OpOutcome::Cancelled),
                Err(error) => Err(error.into()),
            };
            let _ = tx.send(AppEvent::OpFinished {
                verb: "op.save_archive",
                result,
                follow: Box::new(OpFollowUp::archive_save(path, job)),
            });
        });
        cx.notify();
    }
}
