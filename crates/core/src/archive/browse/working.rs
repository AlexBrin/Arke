//! Рабочие копии переживают закрытие вкладки и могут быть восстановлены после перезапуска

use super::{ArchiveFs, WorkingCopy};
use crate::Fs;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Serialize, Deserialize)]
struct Record {
    virtual_path: PathBuf,
    filename: PathBuf,
    hash: [u8; 32],
    version: super::super::edit::Version,
}

fn record(path: &Path, copy: &WorkingCopy) -> Record {
    Record {
        virtual_path: path.to_path_buf(),
        filename: copy.local.file_name().unwrap_or_default().into(),
        hash: copy.hash,
        version: copy.version,
    }
}

impl ArchiveFs {
    pub(super) fn persist_working_copy(
        &self,
        path: &Path,
        copy: &mut WorkingCopy,
    ) -> io::Result<()> {
        let Some(root) = &self.recovery_dir else {
            return Ok(());
        };
        std::fs::create_dir_all(root)?;
        let directory = tempfile::Builder::new().prefix("edit-").tempdir_in(root)?;
        let filename = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir(directory.path().join("files"))?;
        let local = directory.path().join("files").join(filename);
        std::fs::copy(&copy.local, &local)?;
        let manifest = directory.path().join("session.json");
        let mut saved = WorkingCopy {
            local,
            hash: copy.hash,
            version: copy.version,
            manifest: Some(manifest.clone()),
        };
        let data = serde_json::to_vec(&record(path, &saved)).map_err(io::Error::other)?;
        crate::fs::replace_file(&manifest, &directory.path().join("session.partial"), data)?;
        // Каталог содержит пользовательскую правку, его нельзя удалять при завершении процесса
        let _ = directory.keep();
        std::mem::swap(copy, &mut saved);
        Ok(())
    }

    pub(super) fn recover_working_copies(&self, archive: &Path) -> io::Result<()> {
        let Some(root) = &self.recovery_dir else {
            return Ok(());
        };
        let folders = match std::fs::read_dir(root) {
            Ok(folders) => folders,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for folder in folders {
            let folder = folder?;
            if !folder.file_type()?.is_dir() {
                continue;
            }
            let manifest = folder.path().join("session.json");
            let data = match std::fs::read(&manifest) {
                Ok(data) if data.len() <= 64 * 1024 => data,
                _ => continue,
            };
            let Ok(mut saved) = serde_json::from_slice::<Record>(&data) else {
                continue;
            };
            let Some(saved_root) = self.locate(&saved.virtual_path) else {
                continue;
            };
            if crate::path::key(&saved_root) != crate::path::key(archive) {
                continue;
            }
            let member = saved
                .virtual_path
                .strip_prefix(&saved_root)
                .map_err(io::Error::other)?;
            saved.virtual_path = archive.join(member);
            if saved.filename.components().count() != 1
                || !matches!(
                    saved.filename.components().next(),
                    Some(std::path::Component::Normal(_))
                )
            {
                continue;
            }
            let local = folder.path().join("files").join(&saved.filename);
            if !std::fs::symlink_metadata(&local)
                .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink())
            {
                continue;
            }
            let copy = WorkingCopy {
                local,
                hash: saved.hash,
                version: saved.version,
                manifest: Some(manifest),
            };
            self.external
                .lock()
                .entry(saved.virtual_path)
                .or_insert_with(|| Arc::new(Mutex::new(copy)));
        }
        Ok(())
    }

    pub(super) fn save_working_copies(
        &self,
        path: &Path,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> io::Result<usize> {
        let archive = self
            .archive_root(path)
            .ok_or_else(super::super::edit::unsupported)?;
        self.recover_working_copies(&archive)?;
        let mut copies: Vec<_> = self
            .external
            .lock()
            .iter()
            .filter(|(virtual_path, _)| virtual_path.starts_with(path))
            .map(|(path, copy)| (path.clone(), Arc::clone(copy)))
            .collect();
        copies.sort_by(|a, b| a.0.cmp(&b.0));
        let mut locked: Vec<_> = copies.iter().map(|(_, copy)| copy.lock()).collect();
        let mut inputs = Vec::new();
        let mut edits = Vec::new();
        let mut saved = Vec::new();
        for (index, ((virtual_path, _), copy)) in copies.iter().zip(&locked).enumerate() {
            let hash = super::super::edit::digest(&copy.local)?;
            if hash == copy.hash {
                continue;
            }
            let mut snapshot = tempfile::NamedTempFile::new()?;
            std::io::copy(
                &mut std::fs::File::open(&copy.local)?,
                snapshot.as_file_mut(),
            )?;
            if super::super::edit::digest(snapshot.path())? != hash
                || super::super::edit::digest(&copy.local)? != hash
            {
                return Err(super::super::edit::conflict());
            }
            let member = virtual_path
                .strip_prefix(&archive)
                .map_err(io::Error::other)?
                .to_path_buf();
            let version = super::super::edit::content_version(snapshot.path())?;
            if super::super::edit::version(&archive, &member)? == version {
                saved.push((index, hash, version));
                continue;
            }
            edits.push(super::super::edit::Edit::Replace {
                path: member,
                source: snapshot.path().to_path_buf(),
                expected: copy.version,
            });
            saved.push((index, hash, version));
            inputs.push(snapshot);
        }
        if !edits.is_empty() {
            self.edit_archive(&archive, &edits, cancel, progress)?;
        }
        for (index, hash, version) in saved {
            let copy = &mut *locked[index];
            copy.hash = hash;
            copy.version = version;
            if let Some(manifest) = &copy.manifest {
                // Ошибка служебной записи после фиксации не должна сообщать, что архив не сохранён
                let persisted = serde_json::to_vec(&record(&copies[index].0, copy))
                    .map_err(io::Error::other)
                    .and_then(|data| {
                        crate::fs::replace_file(manifest, &manifest.with_extension("partial"), data)
                    });
                if let Err(error) = persisted {
                    log::warn!("archive recovery record not updated: {error}");
                }
            }
        }
        drop(locked);
        Ok(edits.len())
    }
}
