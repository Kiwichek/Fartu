use thiserror::Error;

#[derive(Debug, Error)]
pub enum FortunaError {
    #[error("ошибка ввода-вывода: {0}")]
    Io(#[from] std::io::Error),

    #[error("операция отменена")]
    Cancelled,

    #[error("функция ещё не реализована: {0}")]
    NotImplemented(&'static str),

    #[error("некорректный образ: {0}")]
    InvalidImage(String),

    #[error("устройство не найдено: {0}")]
    DeviceNotFound(String),

    #[error("недостаточно прав: запустите Fortuna от имени администратора / root")]
    PermissionDenied,

    #[error("ошибка настроек: {0}")]
    Config(String),

    #[error("ошибка проверки обновлений: {0}")]
    Update(String),
}

pub type Result<T> = std::result::Result<T, FortunaError>;
