//! Простая двухязычная локализация: все строки интерфейса в одном месте.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Ru,
    En,
}

impl Language {
    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("en") {
            Self::En
        } else {
            Self::Ru
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ru => "ru",
            Self::En => "en",
        })
    }
}

/// Перевод по ключу. Неизвестный ключ видно в UI — так проще найти опечатку.
pub fn tr(language: Language, key: &str) -> &'static str {
    match (language, key) {
        (Language::Ru, "timing_preparation") => "Подготовка",
        (Language::En, "timing_preparation") => "Preparation",
        (Language::Ru, "timing_wim") => "Подготовка WIM",
        (Language::En, "timing_wim") => "WIM preparation",
        (Language::Ru, "timing_image_hash") => "Отдельный проход хэширования ISO",
        (Language::En, "timing_image_hash") => "Separate ISO hash pass",
        (Language::Ru, "timing_source_read") => "Чтение источника при копировании",
        (Language::En, "timing_source_read") => "Source reads while copying",
        (Language::Ru, "timing_target_write") => "Запись данных",
        (Language::En, "timing_target_write") => "Data writes",
        (Language::Ru, "timing_inline_hash") => "Хэширование при DD-записи",
        (Language::En, "timing_inline_hash") => "Inline DD hashing",
        (Language::Ru, "timing_metadata") => "Разметка и метаданные FAT32",
        (Language::En, "timing_metadata") => "Partition and FAT32 metadata",
        (Language::Ru, "timing_sync") => "Сброс кэша записи",
        (Language::En, "timing_sync") => "Write cache flush",
        (Language::Ru, "timing_verification") => "Проверка записанных данных",
        (Language::En, "timing_verification") => "Read-back verification",
        (Language::Ru, "confirm_write") => "Все данные на этом диске будут удалены",
        (Language::En, "confirm_write") => "All data on this drive will be erased",
        (Language::Ru, "app_title") => "Fortuna — загрузочные флешки",
        (Language::En, "app_title") => "Fortuna — bootable USB creator",

        (Language::Ru, "image") => "Образ",
        (Language::En, "image") => "Image",
        (Language::Ru, "choose_image") => "Выбрать образ...",
        (Language::En, "choose_image") => "Select image...",
        (Language::Ru, "no_image") => "Образ не выбран",
        (Language::En, "no_image") => "No image selected",
        (Language::Ru, "image_kind") => "Тип",
        (Language::En, "image_kind") => "Type",
        (Language::Ru, "image_size") => "Размер",
        (Language::En, "image_size") => "Size",
        (Language::Ru, "image_label") => "Метка тома",
        (Language::En, "image_label") => "Volume label",
        (Language::Ru, "wim_large") => "install.wim > 4 ГБ — нужно разбиение на .swm",
        (Language::En, "wim_large") => "install.wim > 4 GB — .swm splitting required",
        (Language::Ru, "bios_boot") => "BIOS: да",
        (Language::En, "bios_boot") => "BIOS: yes",
        (Language::En, "bios_boot_no") => "BIOS: no",
        (Language::Ru, "bios_boot_no") => "BIOS: нет",
        (Language::Ru, "uefi_boot") => "UEFI: да",
        (Language::En, "uefi_boot") => "UEFI: yes",
        (Language::Ru, "uefi_boot_no") => "UEFI: нет",
        (Language::En, "uefi_boot_no") => "UEFI: no",

        (Language::Ru, "device") => "Устройство",
        (Language::En, "device") => "Device",
        (Language::Ru, "no_device") => "Устройства не найдены",
        (Language::En, "no_device") => "No devices found",
        (Language::Ru, "refresh") => "Обновить",
        (Language::En, "refresh") => "Refresh",
        (Language::Ru, "show_internal") => "Показывать внутренние диски",
        (Language::En, "show_internal") => "Show internal drives",

        (Language::Ru, "mode") => "Режим записи",
        (Language::En, "mode") => "Write mode",
        (Language::Ru, "partition_scheme") => "Схема разделов",
        (Language::En, "partition_scheme") => "Partition scheme",
        (Language::Ru, "filesystem") => "Файловая система",
        (Language::En, "filesystem") => "File system",
        (Language::Ru, "hash") => "Хэш",
        (Language::En, "hash") => "Hash",
        (Language::Ru, "verify") => "Проверить после записи",
        (Language::En, "verify") => "Verify after write",
        (Language::Ru, "wim_split") => "Разбивать install.wim > 4 ГБ",
        (Language::En, "wim_split") => "Split install.wim > 4 GB",
        (Language::Ru, "language") => "Язык",
        (Language::En, "language") => "Language",

        (Language::Ru, "start") => "Начать запись",
        (Language::En, "start") => "Start writing",
        (Language::Ru, "cancel") => "Отмена",
        (Language::En, "cancel") => "Cancel",
        (Language::Ru, "progress") => "Прогресс",
        (Language::En, "progress") => "Progress",
        (Language::Ru, "ready") => "Готов к записи",
        (Language::En, "ready") => "Ready to write",
        (Language::Ru, "working") => "Идёт запись...",
        (Language::En, "working") => "Writing...",
        (Language::Ru, "log") => "Журнал",
        (Language::En, "log") => "Log",

        (Language::Ru, "not_elevated") => "Нет прав на запись диска",
        (Language::En, "not_elevated") => "No permissions to write to disk",
        (Language::Ru, "elevate") => "Перезапустить с правами администратора",
        (Language::En, "elevate") => "Restart as administrator",
        (Language::Ru, "not_elevated_hint") => {
            "Для записи нужны права администратора (Windows) или root (Linux)."
        }
        (Language::En, "not_elevated_hint") => {
            "Writing requires administrator (Windows) or root (Linux) privileges."
        }

        (Language::Ru, "select_image_first") => "Сначала выберите образ",
        (Language::En, "select_image_first") => "Select an image first",
        (Language::Ru, "select_device_first") => "Сначала выберите устройство",
        (Language::En, "select_device_first") => "Select a device first",
        (Language::Ru, "write_done") => "Запись завершена",
        (Language::En, "write_done") => "Write complete",
        (Language::Ru, "write_failed") => "Ошибка записи",
        (Language::En, "write_failed") => "Write failed",
        (Language::Ru, "write_cancelled") => "Запись отменена",
        (Language::En, "write_cancelled") => "Write cancelled",

        (Language::Ru, "check_updates") => "Проверить обновления",
        (Language::En, "check_updates") => "Check for updates",
        (Language::Ru, "update_available") => "Доступна версия",
        (Language::En, "update_available") => "Version available",
        (Language::Ru, "update_none") => "Обновлений нет",
        (Language::En, "update_none") => "Up to date",
        (Language::Ru, "update_failed") => "Не удалось проверить обновления",
        (Language::En, "update_failed") => "Update check failed",

        (Language::Ru, "speed") => "Скорость",
        (Language::En, "speed") => "Speed",
        (Language::Ru, "elapsed") => "Время",
        (Language::En, "elapsed") => "Elapsed",

        // Неизвестный ключ заметен в интерфейсе — так проще найти опечатку.
        _ => "⟨нет перевода⟩",
    }
}
