# Fortuna

Быстрая утилита для записи загрузочных флешек и дисков: образы ISO и побайтовые
образы (DD-режим), Windows и Linux, интерфейс в духе Rufus, но на чистом Rust.

## Возможности (MVP)

- Выбор образа с автоопределением: Windows ISO, Linux ISO, RAW-образ.
- Выбор только съёмных устройств (внутренние диски — за отдельным переключателем).
- DD-запись: потоковый хэш (SHA-256 / MD5), прогресс, отмена, read-back верификация.
- ISO-запись: MBR (BIOS/UEFI-CSM) и GPT (UEFI), FAT32 с LFN, копирование файлов образа, разбиение `install.wim > 4 ГБ` на `.swm` (экспериментально).
- BIOS-загрузчик собственного производства (MBR-код ищет `BOOTMGR`), UEFI использует подписанные EFI-файлы из образа.
- Русский и английский интерфейс, логи в файл, сохранение настроек, проверка обновлений.
- Графический интерфейс (egui) и консольный режим (CLI) на одном ядре.

## Статус

Готовы этапы 0–4: каркас workspace, UI и CLI, парсер ISO9660, DD-запись с хэшем и верификацией, а также ISO-запись с разметкой MBR/GPT, FAT32 и копированием файлов. Осталось: UDF-ридер, точный WIM-сплит и финальная проверка на реальных образах.

Подробности — [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Сборка

```bash
cargo build --release -p fortuna-gui   # графическая версия
cargo build --release -p fortuna-cli   # консольная версия
cargo test --workspace
```

Для работы с физическими дисками программе нужны права администратора (Windows)
или root (Linux). Без прав запись завершится ошибкой доступа.

Загрузочный MBR-код уже собран в `crates/fortuna-boot/src/mbr.bin`, поэтому NASM
для сборки не нужен. Исходник — `crates/fortuna-boot/bootasm/mbr.asm`; чтобы
пересобрать, используйте NASM из `third_lib/nasm` (каталог не попадает в git):

```
third_lib\nasm\nasm.exe -f bin crates\fortuna-boot\bootasm\mbr.asm -o crates\fortuna-boot\src\mbr.bin
```

## Репозиторий

https://github.com/Kiwichek/Fartu
