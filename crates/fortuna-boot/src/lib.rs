//! Разметка, файловые системы и загрузчики (этап 4).
//! Decision: собственный UEFI-чейнлоадер на `uefi-rs` + минимальный BIOS-код
//! с MIT-лицензией. Вендоринг syslinux (GPL) для проприетарного продукта неприемлем.

use fortuna_core::{
    FortunaError, ImageInfo, PartitionScheme, Result, TargetFs, WriteOptions,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootPlan {
    pub scheme: PartitionScheme,
    pub fs: TargetFs,
    pub install_bios: bool,
    pub install_uefi: bool,
    pub split_wim: bool,
}

/// Сформировать план подготовки по образу и настройкам пользователя.
pub fn plan(image: &ImageInfo, options: &WriteOptions) -> BootPlan {
    BootPlan {
        scheme: options.scheme,
        fs: options.fs,
        install_bios: image.bios_boot && options.scheme == PartitionScheme::Mbr,
        install_uefi: image.uefi_boot,
        split_wim: options.wim_split && image.wim_needs_split(),
    }
}

/// Подготовить устройство: разметка → ФС → копирование → загрузчики → .swm.
pub fn prepare_target(_plan: &BootPlan, _target: &std::path::Path) -> Result<()> {
    Err(FortunaError::NotImplemented(
        "ISO-запись: разметка, ФС и загрузчики (этап 4)",
    ))
}
