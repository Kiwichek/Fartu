<p align="center"><img src="apps/fortuna-gui/assets/fortuna.png" alt="Fortuna" width="160"></p>

<h1 align="center">Fortuna</h1>

Утилита на Rust для записи образов на USB-накопители и диски в Windows и Linux. Доступны GUI и CLI.

## Режимы записи

- **DD** побайтово переносит образ. Подходит для RAW и гибридных Linux ISO. Загрузка зависит от загрузчика в исходном образе.
- **ISO** создаёт MBR или GPT с FAT32 и переносит файлы из ISO9660 или UDF. Для загрузки в UEFI нужен подходящий файл `EFI/BOOT/BOOT*.EFI` в исходном образе. Обычный GPT создаёт видимый в Windows том FAT32. Для прошивок, которым нужен EFI System Partition, доступен отдельный профиль GPT ESP (в CLI `--scheme gpt-esp`). Windows скрывает такой раздел из Проводника. Legacy BIOS/CSM в этом режиме пока не поддерживается.
- Оба режима поддерживают отмену, SHA-256 или MD5 и проверку записанных данных. В режиме ISO проверяются данные файлов, а хэш считается для исходного образа.

Если `sources/install.wim` превышает предел FAT32 в 4 ГиБ минус 1 байт, Fortuna подготавливает части `.swm` во временном каталоге перед записью. На Windows используется системный DISM, на Linux нужен `/usr/bin/wimlib-imagex` из пакета `wimtools`. Для подготовки нужны место под WIM и его части и права на запуск соответствующей утилиты. [DISM](https://learn.microsoft.com/en-us/windows-hardware/manufacture/desktop/split-a-windows-image--wim--file-to-span-across-multiple-dvds?view=windows-11) · [wimlib](https://www.wimlib.net/)

По умолчанию показываются съёмные и USB-накопители. Перед записью GUI запрашивает подтверждение с путём устройства. CLI поддерживает `--yes` для скриптов. Для записи на физический диск нужны права администратора или root и логический сектор 512 байт. В Linux занятые разделы нужно предварительно размонтировать. В Windows тома блокируются на время операции.

На Windows для эксперимента с DD можно добавить `--dd-queue-depth 1`, `2` или `4` к `--mode dd`. Все три режима очереди используют блоки по 4 МиБ. Без флага остаётся обычная синхронная DD-запись.

## Сборка

Для сборки требуется Rust 1.95 или новее.

```bash
cargo build --locked --release -p fortuna-gui -p fortuna-cli
cargo test --locked --workspace
```

Проверка обновлений сообщает о новой версии в GitHub Releases. Автоматической установки обновлений пока нет.

[Архитектура](docs/ARCHITECTURE.md)
