//! ローカルタイムゾーンに基づく日次ローテーション対応のログシステム。

use anyhow::Result;
use logroller::{LogRollerBuilder, Rotation, RotationAge, TimeZone};
use std::fs;
use std::path::Path;
use time::macros::format_description;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::fmt::time::OffsetTime;
use tracing_subscriber::prelude::*;

use crate::config::Config;

/// ログシステムを初期化する。
pub fn init(config: &Config) -> Result<()> {
    // 必要に応じてログディレクトリを作成する
    if !config.log_path.exists() {
        fs::create_dir_all(&config.log_path)?;
    }

    // 古いログを削除する
    cleanup_old_logs(&config.log_path)?;

    // ローカルタイムゾーンで日次ローテーションするファイル appender を作成する
    // ファイル名: astro-sight.YYYY-MM-DD（例: astro-sight.2026-02-28）
    let appender = LogRollerBuilder::new(config.log_path.as_path(), Path::new("astro-sight"))
        .rotation(Rotation::AgeBased(RotationAge::Daily))
        .time_zone(TimeZone::Local)
        .max_keep_files(3)
        .build()
        .map_err(|e| anyhow::anyhow!("Failed to create log roller: {}", e))?;

    let (non_blocking, _guard) = tracing_appender::non_blocking(appender);

    // タイムスタンプにはローカルタイムゾーンを使用する
    let time_format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let local_offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let timer = OffsetTime::new(local_offset, time_format);

    // ファイル出力用の subscriber を設定する
    let subscriber = tracing_subscriber::registry()
        .with(EnvFilter::from_default_env().add_directive(tracing::Level::DEBUG.into()))
        .with(
            fmt::layer()
                .with_writer(non_blocking)
                .with_ansi(false)
                .with_target(true)
                .with_thread_ids(false)
                .with_file(true)
                .with_line_number(true)
                .with_timer(timer),
        );

    tracing::subscriber::set_global_default(subscriber)
        .map_err(|e| anyhow::anyhow!("Failed to set global subscriber: {}", e))?;

    // guard をプロセス終了まで保持し、Drop でログをフラッシュさせる
    Box::leak(Box::new(_guard));

    Ok(())
}

/// 日次ログのファイル名にある日付。桁数と数字を確かめ、符号付きの数値も除く。
fn daily_log_date(name: &str) -> Option<time::Date> {
    let (year, rest) = name.strip_prefix("astro-sight.")?.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    for (part, width) in [(year, 4), (month, 2), (day, 2)] {
        if part.len() != width || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    let year = year.parse().ok()?;
    if year == 0 {
        return None;
    }
    let month = time::Month::try_from(month.parse::<u8>().ok()?).ok()?;
    time::Date::from_calendar_date(year, month, day.parse().ok()?).ok()
}

/// 更新から 3 日を過ぎた日次ログを削除する。
pub fn cleanup_old_logs(log_path: &Path) -> Result<()> {
    use std::time::{Duration, SystemTime};

    let three_days = Duration::from_secs(3 * 24 * 60 * 60);
    let cutoff = SystemTime::now() - three_days;

    if !log_path.exists() {
        return Ok(());
    }

    for entry in fs::read_dir(log_path)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(daily_log_date)
            .is_none()
        {
            continue;
        }

        if let Ok(metadata) = entry.metadata()
            && metadata.is_file()
            && let Ok(modified) = metadata.modified()
            && modified < cutoff
        {
            let _ = fs::remove_file(entry.path());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// 更新時刻だけを書き換える (cleanup_old_logs が見るのは modified だけ)。libc は unix 専用の
    /// 依存なので、Windows でもテストをビルドできるよう std の File::set_modified を使う
    fn set_file_modified_time(path: &Path, time: SystemTime) -> std::io::Result<()> {
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(time)
    }

    #[test]
    fn test_cleanup_removes_old_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let log_path = dir.path();

        // 4 日前の古いログファイルを作成する
        let old_file = log_path.join("astro-sight.2020-02-29");
        fs::write(&old_file, "old log").unwrap();
        let four_days_ago = SystemTime::now() - Duration::from_secs(4 * 24 * 60 * 60);
        set_file_modified_time(&old_file, four_days_ago).unwrap();

        // ファイル名の日付が古くても、更新時刻が新しければ残す。
        let recent_file = log_path.join("astro-sight.2020-01-01");
        fs::write(&recent_file, "recent log").unwrap();

        cleanup_old_logs(log_path).unwrap();

        assert!(!old_file.exists(), "Old log file should be deleted");
        assert!(recent_file.exists(), "Recent log file should be kept");
    }

    #[test]
    fn test_cleanup_keeps_files_without_a_valid_daily_log_name() {
        let dir = tempfile::TempDir::new().unwrap();
        let log_path = dir.path();

        let names = [
            "other-app.log",
            "astro-sight-notes.txt",
            "astro-sight",
            "astro-sight.2020-01-01.bak",
            "astro-sight.0000-01-01",
            "astro-sight.2020-1-01",
            "astro-sight.2020-+1-01",
            "astro-sight.2020-13-01",
            "astro-sight.2020-04-31",
            "astro-sight.2021-02-29",
        ];
        let four_days_ago = SystemTime::now() - Duration::from_secs(4 * 24 * 60 * 60);
        for name in names {
            let path = log_path.join(name);
            fs::write(&path, "keep").unwrap();
            set_file_modified_time(&path, four_days_ago).unwrap();
        }

        cleanup_old_logs(log_path).unwrap();

        for name in names {
            assert!(log_path.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn test_cleanup_nonexistent_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let result = cleanup_old_logs(&dir.path().join("nonexistent"));
        assert!(result.is_ok(), "Should return Ok for nonexistent directory");
    }

    #[test]
    fn test_cleanup_empty_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let result = cleanup_old_logs(dir.path());
        assert!(result.is_ok(), "Should return Ok for empty directory");
    }

    #[test]
    fn test_cleanup_ignores_subdirectories() {
        let dir = tempfile::TempDir::new().unwrap();
        let log_path = dir.path();

        let subdir = log_path.join("astro-sight.2020-01-01");
        fs::create_dir(&subdir).unwrap();

        cleanup_old_logs(log_path).unwrap();

        assert!(subdir.exists(), "Subdirectory should not be deleted");
    }
}
