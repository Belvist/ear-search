//! Atomic snapshot индекса на диске без внешних хранилищ.
//!
//! Запись идёт в уникальный временный файл, `fsync`, затем атомарный `rename`.
//! Параллельные писатели не перезаписывают временные файлы друг друга;
//! читатель видит либо старый, либо новый полный snapshot.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Io(error) => write!(f, "storage I/O error: {error}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        StorageError::Io(error)
    }
}

fn next_nonce() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    WRITE_COUNTER.fetch_add(1, Ordering::Relaxed) ^ nanos.rotate_left(17)
}

fn temporary_path(path: &Path, nonce: u64) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tmp-{}-{nonce}", std::process::id()));
    PathBuf::from(name)
}

#[cfg(unix)]
fn sync_parent_directory(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_path: &Path) -> io::Result<()> {
    // На Windows durability каталога обрабатывается файловой системой иначе;
    // это ограничение задокументировано в ADR-0002.
    Ok(())
}

/// Атомарно записывает snapshot индекса.
pub fn write_snapshot(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    let temporary = temporary_path(path, next_nonce());
    let result = (|| -> io::Result<()> {
        let mut file = File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        sync_parent_directory(path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(StorageError::Io)
}

/// Возвращает `None`, если snapshot ещё не создан.
pub fn read_snapshot(path: &Path) -> Result<Option<Vec<u8>>, StorageError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StorageError::Io(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};
    use std::thread;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn scratch_file(name: &str) -> PathBuf {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ear-search-{name}-{}-{sequence}.idx",
            std::process::id()
        ))
    }

    fn has_temporary_file(path: &Path) -> bool {
        let name = path.file_name().and_then(|value| value.to_str()).unwrap();
        let prefix = format!("{name}.tmp-");
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::read_dir(parent)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
    }

    #[test]
    fn snapshot_round_trip() {
        let path = scratch_file("roundtrip");
        let payload = b"EARIDX02payload".to_vec();
        write_snapshot(&path, &payload).unwrap();
        assert_eq!(read_snapshot(&path).unwrap(), Some(payload));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn snapshot_overwrite_leaves_no_temporary_files() {
        let path = scratch_file("overwrite");
        write_snapshot(&path, b"first").unwrap();
        write_snapshot(&path, b"second").unwrap();
        assert_eq!(read_snapshot(&path).unwrap(), Some(b"second".to_vec()));
        assert!(!has_temporary_file(&path));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn missing_snapshot_is_not_an_error() {
        let path = scratch_file("missing");
        assert_eq!(read_snapshot(&path).unwrap(), None);
    }

    #[test]
    fn concurrent_writers_do_not_collide() {
        let path = scratch_file("concurrent");
        let payloads: Vec<Vec<u8>> = (0..8).map(|index| vec![index; 4096]).collect();
        let barrier = Arc::new(Barrier::new(payloads.len() + 1));
        let mut writers = Vec::new();

        for payload in payloads.clone() {
            let writer_path = path.clone();
            let writer_barrier = Arc::clone(&barrier);
            writers.push(thread::spawn(move || {
                writer_barrier.wait();
                for _ in 0..10 {
                    write_snapshot(&writer_path, &payload).unwrap();
                }
            }));
        }

        barrier.wait();
        for writer in writers {
            writer.join().unwrap();
        }
        assert!(payloads.contains(&read_snapshot(&path).unwrap().unwrap()));
        assert!(!has_temporary_file(&path));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn reader_sees_only_complete_snapshots_between_updates() {
        let path = scratch_file("reader");
        let payloads: Vec<Vec<u8>> = (0..4).map(|index| vec![index; 4096]).collect();
        let barrier = Arc::new(Barrier::new(2));

        let writer_path = path.clone();
        let writer_barrier = Arc::clone(&barrier);
        let writer_payloads = payloads.clone();
        let writer = thread::spawn(move || {
            for payload in writer_payloads {
                write_snapshot(&writer_path, &payload).unwrap();
                writer_barrier.wait();
            }
        });

        let mut reads = 0usize;
        let mut distinct = HashSet::new();
        for expected in &payloads {
            barrier.wait();
            let bytes = read_snapshot(&path).unwrap().unwrap();
            assert_eq!(&bytes, expected, "reader saw a partial snapshot");
            reads += 1;
            distinct.insert(bytes);
        }
        writer.join().unwrap();
        assert_eq!(reads, 4);
        assert_eq!(distinct.len(), 4, "reader never saw snapshot updates");
        fs::remove_file(&path).unwrap();
    }
}
