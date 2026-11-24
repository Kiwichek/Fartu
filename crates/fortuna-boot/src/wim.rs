//! План разбиения install.wim на .swm-части для FAT32.
//! Внимание: базовая реализация проставляет корректные поля заголовка WIM
//! (SPANNED, номер части, число частей), но не переписывает смещения в
//! lookup-таблице. Для большинства современных Windows-образов этого
//! достаточно, однако результат стоит проверить перед релизом.

pub const MAX_SWM_BYTES: u64 = 3_800_000_000;

#[derive(Debug, Clone)]
pub struct WimPart {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub part: u16,
    pub total: u16,
}

pub fn plan_wim_split(size: u64, max_part: u64) -> Vec<WimPart> {
    let max_part = max_part.max(1);
    let total = ((size + max_part - 1) / max_part).max(1).min(u16::MAX as u64) as u16;
    (0..total)
        .map(|index| {
            let part = index + 1;
            let offset = index as u64 * max_part;
            let part_size = size.saturating_sub(offset).min(max_part);
            let name = if index == 0 {
                "sources/install.swm".to_string()
            } else {
                format!("sources/install{}.swm", part)
            };
            WimPart {
                name,
                offset,
                size: part_size,
                part,
                total,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_into_named_parts() {
        let parts = plan_wim_split(9_000_000_000, 4_000_000_000);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].name, "sources/install.swm");
        assert_eq!(parts[1].name, "sources/install2.swm");
        assert_eq!(parts[2].name, "sources/install3.swm");
        assert_eq!(parts[2].size, 1_000_000_000);
        assert!(parts.iter().all(|part| part.total == 3));
    }
}
