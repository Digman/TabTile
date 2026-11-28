//! 文件日志：写入 `{log_dir}/tabtile.log`，超过 5MB 时滚动为 `tabtile.log.1`。

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 单个日志文件的大小上限（字节）。
const LIMIT: u64 = 5 * 1024 * 1024;

/// 追加写入的日志文件。
struct FileLog {
    dir: PathBuf,
    file: Mutex<File>,
}

impl FileLog {
    /// 打开（必要时创建）`{dir}/tabtile.log`。
    fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let file = Self::open_file(dir)?;
        Ok(FileLog {
            dir: dir.to_path_buf(),
            file: Mutex::new(file),
        })
    }

    fn open_file(dir: &Path) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("tabtile.log"))
    }

    /// 写一行；写后文件超过上限时改名为 `tabtile.log.1`（覆盖旧的）并新建文件。写失败时静默丢弃。
    fn write_line(&self, line: &str) {
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(f, "{line}");
        if f.metadata().is_ok_and(|m| m.len() > LIMIT) {
            let _ = std::fs::rename(self.dir.join("tabtile.log"), self.dir.join("tabtile.log.1"));
            if let Ok(new) = Self::open_file(&self.dir) {
                *f = new;
            }
        }
    }
}

impl log::Log for FileLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        self.write_line(&format!(
            "{}.{:03} {} {}",
            t.as_secs(),
            t.subsec_millis(),
            record.level(),
            record.args()
        ));
    }

    fn flush(&self) {}
}

/// 把全局日志输出到 `{log_dir}/tabtile.log`，级别为 Info。
///
/// # Errors
/// 无法创建目录或打开文件，或全局日志已初始化时返回错误。
pub fn init(log_dir: &Path) -> io::Result<()> {
    log::set_boxed_logger(Box::new(FileLog::open(log_dir)?)).map_err(io::Error::other)?;
    log::set_max_level(log::LevelFilter::Info);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rolls_over_5mb() {
        let dir = std::env::temp_dir().join(format!("tabtile-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = FileLog::open(&dir).unwrap();
        let chunk = "x".repeat(1024 * 1024);
        for _ in 0..6 {
            log.write_line(&chunk);
        }
        log.write_line("after");
        assert!(dir.join("tabtile.log.1").exists());
        let len = std::fs::metadata(dir.join("tabtile.log")).unwrap().len();
        assert!(len < LIMIT, "{len}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
