//! Логирование в файл с ежедневной ротацией и вывод в консоль по env-фильтру.

use std::path::{Path, PathBuf};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Каталог логов рядом с исполняемым файлом (portable-приложение).
pub fn default_log_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Инициализировать подписчика. Повторный вызов безопасен.
pub fn init(log_dir: &Path) -> std::io::Result<()> {
    let appender = tracing_appender::rolling::daily(log_dir, "fortuna.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    // Guard должен жить до конца процесса, поэтому намеренно удерживаем его.
    std::mem::forget(guard);

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(writer))
        .try_init();
    Ok(())
}
