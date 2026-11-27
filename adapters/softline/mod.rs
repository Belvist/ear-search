//! Адаптер фида Softline (YML/XML) к каноническому `Document`.
//!
//! Адаптер не входит в ядро и не меняет формат индекса: он лишь преобразует
//! поток фида в `ear_search::document::Document`, добавляя идентификационные
//! и коммерческие данные в `attributes`.
//!
//! ## Gzip
//!
//! Фид может быть сжат. `import_feed` определяет сигнал `1f 8b` и в этом случае
//! запускает **внешнюю утилиту `gzip -dc`** (опциональная зависимость хоста).
//! Несжатый XML обрабатывается напрямую, без `gzip` и без внешних crates.
//! `import_from_reader` всегда ожидает несжатый XML — так тесты остаются
//! детерминированными и независимыми от окружения.

mod parser;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, Stdio};

use ear_search::document::Document;

/// Счётчики, собранные за один проход фида.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeedStats {
    /// Количество элементов `<offer>`.
    pub offers: u64,
    /// Различные непустые значения `<vendor>`.
    pub vendors: usize,
    /// Количество элементов `<category>`.
    pub categories: usize,
    /// Офферы с `available="true"` (или `"1"`).
    pub available: u64,
    /// Офферы без положительной цены: цена сохранена как `price_missing`.
    pub zero_price: u64,
    /// Различные непустые `group_id`.
    pub groups: usize,
    /// Сохранённые `<param>` (пустые и маркеры-"пустышки" не считаются).
    pub params: usize,
}

/// Результат импорта: документы, цепочки категорий и статистика прохода.
// Публичный API: отдельные поля используются тестами и другими целями, которые
// подключают адаптер по `#[path]` как приватный модуль.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct ImportResult {
    pub documents: Vec<Document>,
    /// `id` категории -> имена от корня до самой категории включительно.
    pub categories: BTreeMap<String, Vec<String>>,
    pub stats: FeedStats,
}

/// Сигнатура gzip: `1f 8b`.
#[allow(dead_code)]
pub fn detect_gzip(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

/// Импортирует фид с диска. Сжатые фиды распаковываются через `gzip -dc`.
pub fn import_feed(path: &Path) -> io::Result<ImportResult> {
    let mut probe = File::open(path)?;
    let mut signature = [0u8; 2];
    let mut filled = 0usize;
    while filled < signature.len() {
        match probe.read(&mut signature[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    if detect_gzip(&signature[..filled]) {
        import_gzipped(path)
    } else {
        probe.seek(SeekFrom::Start(0))?;
        parser::parse(probe)
    }
}

/// Импортирует несжатый XML из произвольного читателя (используется в тестах).
#[allow(dead_code)]
pub fn import_from_reader<R: Read>(reader: R) -> io::Result<ImportResult> {
    parser::parse(reader)
}

fn import_gzipped(path: &Path) -> io::Result<ImportResult> {
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("gzip -dc is required to read a compressed feed: {error}"),
            )
        })?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    // Дренируем stderr в отдельном потоке: gzip не должен заблокироваться,
    // пока мы читаем stdout.
    let drain = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let result = parser::parse(stdout);
    let diagnostics = drain.join().unwrap_or_default();
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("gzip -dc failed ({status}): {diagnostics}"),
        ));
    }
    result
}
