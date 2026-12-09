//! Запись ZIP через проверенный временный файл с сохранением исходника при ошибке

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use rust_i18n::t;
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;

mod lock;

/// Версия содержимого записи, которую пользователь открыл для редактирования
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Version {
    /// Контрольная сумма из каталога ZIP
    pub crc: u32,
    /// Размер распакованных данных
    pub size: u64,
}

/// Изменение относительного пути внутри архива
#[derive(Clone, Debug)]
pub enum Edit {
    /// Добавляет локальный файл или дерево без замены существующих файлов
    Add {
        /// Путь внутри ZIP
        path: PathBuf,
        /// Локальный источник
        source: PathBuf,
    },
    /// Удаляет запись и её дочерние записи
    Delete(PathBuf),
    /// Переименовывает запись и её дочерние записи
    Rename {
        /// Старый путь
        from: PathBuf,
        /// Новый путь
        to: PathBuf,
    },
    /// Создаёт каталог
    Directory(PathBuf),
    /// Создаёт пустой файл
    Empty(PathBuf),
    /// Возвращает правку внешнего редактора, если исходная запись не изменилась
    Replace {
        /// Путь внутри ZIP
        path: PathBuf,
        /// Локальная рабочая копия
        source: PathBuf,
        /// Версия при открытии
        expected: Version,
    },
}

type WriterLocks = Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>;
static WRITERS: OnceLock<WriterLocks> = OnceLock::new();

/// Сообщение для форматов, которые текущий writer не может сохранить без потерь
pub fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        t!("archive.write_unsupported").into_owned(),
    )
}

/// Сообщение о конфликте с изменившимся исходником
pub fn conflict() -> io::Error {
    io::Error::other(t!("archive.changed").into_owned())
}

/// Вычисляет хеш содержимого, не полагаясь только на размер и время записи
pub fn digest(path: &Path) -> io::Result<[u8; 32]> {
    hash_reader(&mut File::open(path)?)
}

fn digest_cancelled(path: &Path, cancel: &AtomicBool) -> io::Result<[u8; 32]> {
    hash_reader(&mut Cancellable {
        inner: File::open(path)?,
        cancel,
    })
}

struct Cancellable<'a> {
    inner: File,
    cancel: &'a AtomicBool,
}

impl Read for Cancellable<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // Interrupted заставляет io::copy повторять чтение вместо завершения отменённой операции
        cancelled(self.cancel).map_err(io::Error::other)?;
        self.inner.read(buffer)
    }
}

impl Seek for Cancellable<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

/// Версия локального содержимого, которое будет записано в ZIP
pub fn content_version(path: &Path) -> io::Result<Version> {
    let mut reader = File::open(path)?;
    let mut crc = crc32fast::Hasher::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut size = 0;
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        crc.update(&buffer[..n]);
        size += n as u64;
    }
    Ok(Version {
        crc: crc.finalize(),
        size,
    })
}

fn hash_reader(reader: &mut impl Read) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().into())
}

/// Проверяет возможность записи обычного ZIP без шифрования, томов и ссылок
pub fn writable(path: &Path) -> bool {
    inspect(path).is_ok()
}

/// Возвращает текущую версию конкретного файла ZIP
pub fn version(archive: &Path, member: &Path) -> io::Result<Version> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?).map_err(io::Error::other)?;
    let name = name(member)?;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(io::Error::other)?;
        if entry.name_raw() == name.as_bytes() && !entry.is_dir() {
            return Ok(Version {
                crc: entry.crc32(),
                size: entry.size(),
            });
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

fn inspect(path: &Path) -> io::Result<zip::ZipArchive<File>> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        || path.with_extension("z01").exists()
        || crate::fs::is_network_path(path)
    {
        return Err(unsupported());
    }
    let file = File::open(path)?;
    if file.metadata()?.permissions().readonly() {
        return Err(unsupported());
    }
    let mut zip = zip::ZipArchive::new(file).map_err(io::Error::other)?;
    if zip.offset() != 0 {
        return Err(unsupported());
    }
    let mut names = HashSet::new();
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(io::Error::other)?;
        let raw = std::str::from_utf8(entry.name_raw()).map_err(|_error| unsupported())?;
        let path = PathBuf::from(raw.trim_end_matches('/'));
        if entry.encrypted()
            || entry.is_symlink()
            || name(&path)? != raw.trim_end_matches('/')
            || !names.insert(raw.trim_end_matches('/').to_lowercase())
        {
            return Err(unsupported());
        }
    }
    Ok(zip)
}

fn name(path: &Path) -> io::Result<String> {
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name = path
        .to_str()
        .ok_or(io::ErrorKind::InvalidInput)?
        .replace('\\', "/");
    if super::safe_relative_path(name.as_bytes(), &|_| String::new()).as_deref() != Some(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(name)
}

fn cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            t!("archive.edit_cancelled").into_owned(),
        ));
    }
    Ok(())
}

/// Обновляет ZIP целиком, фиксируя результат только после проверки и синхронизации
pub fn update(
    archive: &Path,
    edits: &[Edit],
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> io::Result<()> {
    let key = std::fs::canonicalize(archive)?;
    let lock = Arc::clone(
        WRITERS
            .get_or_init(WriterLocks::default)
            .lock()
            .entry(key)
            .or_default(),
    );
    let _writer = lock.lock();
    let _process_writer = lock::acquire(archive, cancel)?;
    cancelled(cancel)?;
    let original = digest_cancelled(archive, cancel)?;
    let mut zip = inspect(archive)?;
    let parent = archive.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let stage = tempfile::tempdir_in(parent)?;
    let mut prepared = Prepared::new(&mut zip, edits, stage.path(), cancel)?;
    if digest_cancelled(archive, cancel)? != original {
        return Err(conflict());
    }
    let mut zip = zip::ZipArchive::new(Cancellable {
        inner: zip.into_inner(),
        cancel,
    })
    .map_err(io::Error::other)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = zip::ZipWriter::new(temp.as_file_mut());
        writer
            .set_raw_comment(zip.comment().to_vec().into_boxed_slice())
            .map_err(io::Error::other)?;
        let total = (zip.len() + prepared.additions.len()) as u64;
        for index in 0..zip.len() {
            cancelled(cancel)?;
            let entry = zip.by_index_raw(index).map_err(io::Error::other)?;
            let old = std::str::from_utf8(entry.name_raw())
                .map_err(|_error| unsupported())?
                .trim_end_matches('/');
            match prepared.output.get(old) {
                Some(Some(next)) if next == old => {
                    writer.raw_copy_file(entry).map_err(io::Error::other)?;
                }
                Some(Some(next)) => {
                    let renamed = if entry.is_dir() {
                        format!("{next}/")
                    } else {
                        next.clone()
                    };
                    writer
                        .raw_copy_file_rename(entry, renamed)
                        .map_err(io::Error::other)?;
                }
                _ => {}
            }
            progress(index as u64 + 1, total);
        }
        for (index, addition) in prepared.additions.iter_mut().enumerate() {
            cancelled(cancel)?;
            addition.write(&mut writer, cancel)?;
            progress(zip.len() as u64 + index as u64 + 1, total);
        }
        writer.finish().map_err(io::Error::other)?;
    }
    temp.as_file().sync_all()?;
    validate(temp.path(), cancel)?;
    if digest_cancelled(archive, cancel)? != original {
        return Err(conflict());
    }
    cancelled(cancel)?;
    drop(zip);
    let temp = temp.into_temp_path();
    replace(archive, &temp)?;
    Ok(())
}

struct Addition {
    name: String,
    data: Option<PathBuf>,
}

impl Addition {
    fn write(&self, writer: &mut zip::ZipWriter<&mut File>, cancel: &AtomicBool) -> io::Result<()> {
        let large = self
            .data
            .as_ref()
            .map(std::fs::metadata)
            .transpose()?
            .is_some_and(|meta| meta.len() >= u64::from(u32::MAX));
        let options = SimpleFileOptions::default().large_file(large);
        if self.name.ends_with('/') {
            writer
                .add_directory(&self.name, options)
                .map_err(io::Error::other)?;
        } else {
            writer
                .start_file(&self.name, options)
                .map_err(io::Error::other)?;
            if let Some(path) = &self.data {
                copy_cancelled(&mut File::open(path)?, writer, cancel)?;
            }
        }
        Ok(())
    }
}

struct Prepared {
    output: HashMap<String, Option<String>>,
    directories: HashSet<String>,
    additions: Vec<Addition>,
}

impl Prepared {
    fn new(
        zip: &mut zip::ZipArchive<File>,
        edits: &[Edit],
        stage: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        let mut result = Self {
            output: HashMap::new(),
            directories: HashSet::new(),
            additions: Vec::new(),
        };
        let mut versions = HashMap::new();
        for index in 0..zip.len() {
            let entry = zip.by_index_raw(index).map_err(io::Error::other)?;
            let path = std::str::from_utf8(entry.name_raw())
                .map_err(|_error| unsupported())?
                .trim_end_matches('/')
                .to_owned();
            versions.insert(
                path.clone(),
                Version {
                    crc: entry.crc32(),
                    size: entry.size(),
                },
            );
            if entry.is_dir() {
                result.directories.insert(path.clone());
            }
            result.output.insert(path.clone(), Some(path));
        }
        for edit in edits {
            cancelled(cancel)?;
            match edit {
                Edit::Delete(path) => result.remove(&name(path)?)?,
                Edit::Rename { from, to } => result.rename(&name(from)?, &name(to)?)?,
                Edit::Directory(path) => result.additions.push(Addition {
                    name: format!("{}/", name(path)?),
                    data: None,
                }),
                Edit::Empty(path) => result.additions.push(Addition {
                    name: name(path)?,
                    data: None,
                }),
                Edit::Add { path, source } => {
                    result.add_tree(&name(path)?, source, stage, cancel)?;
                }
                Edit::Replace {
                    path,
                    source,
                    expected,
                } => {
                    let path = name(path)?;
                    if versions.get(&path) != Some(expected) {
                        return Err(conflict());
                    }
                    result.output.insert(path.clone(), None);
                    result.add_tree(&path, source, stage, cancel)?;
                }
            }
        }
        result.check_names()?;
        Ok(result)
    }

    fn remove(&mut self, path: &str) -> io::Result<()> {
        let mut found = false;
        for (old, next) in &mut self.output {
            if old == path || old.starts_with(&format!("{path}/")) {
                *next = None;
                found = true;
            }
        }
        if !found {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        if to.starts_with(&format!("{from}/")) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut found = false;
        for (old, next) in &mut self.output {
            if old == from || old.starts_with(&format!("{from}/")) {
                *next = Some(format!("{to}{}", &old[from.len()..]));
                found = true;
            }
        }
        if !found {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }

    fn add_tree(
        &mut self,
        target: &str,
        source: &Path,
        stage: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        cancelled(cancel)?;
        let meta = std::fs::symlink_metadata(source)?;
        if meta.file_type().is_symlink() {
            return Err(unsupported());
        }
        if meta.is_dir() {
            self.additions.push(Addition {
                name: format!("{target}/"),
                data: None,
            });
            for child in std::fs::read_dir(source)? {
                let child = child?;
                let leaf = child
                    .file_name()
                    .to_str()
                    .ok_or(io::ErrorKind::InvalidInput)?
                    .to_owned();
                name(Path::new(&leaf))?;
                self.add_tree(&format!("{target}/{leaf}"), &child.path(), stage, cancel)?;
            }
        } else if meta.is_file() {
            let before = digest_cancelled(source, cancel)?;
            let copy = stage.join(self.additions.len().to_string());
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&copy)?;
            copy_cancelled(&mut File::open(source)?, &mut output, cancel)?;
            if digest_cancelled(&copy, cancel)? != before
                || digest_cancelled(source, cancel)? != before
            {
                return Err(conflict());
            }
            self.additions.push(Addition {
                name: target.to_owned(),
                data: Some(copy),
            });
        } else {
            return Err(unsupported());
        }
        Ok(())
    }

    fn check_names(&self) -> io::Result<()> {
        let mut names = HashMap::new();
        for (path, directory) in self
            .output
            .iter()
            .filter_map(|(old, next)| {
                next.as_ref()
                    .map(|next| (next, self.directories.contains(old)))
            })
            .chain(
                self.additions
                    .iter()
                    .map(|entry| (&entry.name, entry.name.ends_with('/'))),
            )
        {
            let path = path.trim_end_matches('/');
            let key = path.to_lowercase();
            if names.insert(key, directory).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    t!("archive.exists", path = path).into_owned(),
                ));
            }
        }
        for path in names.keys() {
            for parent in Path::new(path).ancestors().skip(1) {
                if names.get(&parent.to_string_lossy().replace('\\', "/")) == Some(&false) {
                    return Err(conflict());
                }
            }
        }
        Ok(())
    }
}

fn copy_cancelled(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        cancelled(cancel)?;
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            return Ok(());
        }
        writer.write_all(&buffer[..n])?;
    }
}

fn validate(path: &Path, cancel: &AtomicBool) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(path)?).map_err(io::Error::other)?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(io::Error::other)?;
        copy_cancelled(&mut entry, &mut io::sink(), cancel)?;
    }
    Ok(())
}

#[cfg(windows)]
fn replace(original: &Path, prepared: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
    use windows::core::PCWSTR;
    let original = crate::wide(original.as_os_str());
    let prepared = crate::wide(prepared.as_os_str());
    // SAFETY: Оба пути завершены NUL и живут до завершения вызова, необязательные указатели пусты
    unsafe {
        ReplaceFileW(
            PCWSTR(original.as_ptr()),
            PCWSTR(prepared.as_ptr()),
            PCWSTR::null(),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(io::Error::other)
}

#[cfg(test)]
mod tests;

#[cfg(not(windows))]
fn replace(original: &Path, prepared: &Path) -> io::Result<()> {
    std::fs::rename(prepared, original)
}
