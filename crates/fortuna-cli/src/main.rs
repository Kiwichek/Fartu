//! Консольный режим Fortuna. Использует то же ядро, что и GUI.

use clap::{Parser, ValueEnum};
use fortuna_core::{
    FortunaError, HashAlgorithm, PartitionScheme, Result, TargetFs, WriteEvent, WriteMode,
    WriteOptions, format_size,
};
use std::io::{self, IsTerminal, Write};
use std::ops::ControlFlow;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "fortuna",
    version,
    about = "Запись загрузочных флешек и дисков"
)]
struct Cli {
    /// Путь к образу ISO или RAW
    #[arg(long, value_name = "ПУТЬ")]
    image: Option<PathBuf>,

    /// Путь к устройству (/dev/sdX, \\.\PhysicalDriveN) или его ID
    #[arg(long, value_name = "ПУТЬ|ID")]
    device: Option<String>,

    #[arg(long, value_enum, default_value = "iso")]
    mode: ModeArg,

    #[arg(long, value_enum, default_value = "mbr")]
    scheme: SchemeArg,

    #[arg(long, value_enum, default_value = "fat32")]
    fs: FsArg,

    #[arg(long, value_enum, default_value = "sha256")]
    hash: HashArg,

    #[arg(long)]
    no_verify: bool,

    #[arg(long)]
    no_wim_split: bool,

    /// Экспериментальная очередь DD в Windows с блоком 4 МиБ
    #[arg(long, value_enum, value_name = "ГЛУБИНА")]
    dd_queue_depth: Option<DdQueueDepth>,

    /// Вывести список устройств и выйти
    #[arg(long)]
    list_devices: bool,

    /// Показывать внутренние диски в списке
    #[arg(long)]
    show_internal: bool,

    /// Только проанализировать образ и выйти
    #[arg(long)]
    inspect: bool,

    /// Проверить наличие новой версии и выйти
    #[arg(long)]
    check_updates: bool,

    /// Не спрашивать подтверждение (для скриптов)
    #[arg(long)]
    yes: bool,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ModeArg {
    Iso,
    Dd,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum DdQueueDepth {
    #[value(name = "1")]
    One = 1,
    #[value(name = "2")]
    Two = 2,
    #[value(name = "4")]
    Four = 4,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SchemeArg {
    Mbr,
    Gpt,
    GptEsp,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum FsArg {
    Fat32,
    Exfat,
    Ntfs,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum HashArg {
    Sha256,
    Md5,
    None,
}

fn main() {
    let cli = Cli::parse();
    if let Err(error) = run(cli) {
        eprintln!("Ошибка: {error}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let _ = fortuna_log::init(&fortuna_log::default_log_dir());
    tracing::info!("Fortuna CLI {}", env!("CARGO_PKG_VERSION"));

    if cli.list_devices {
        for device in fortuna_device::list_devices(cli.show_internal)? {
            println!(
                "{} | {} | {} | {} | {}",
                device.id,
                device.path.display(),
                device.name,
                format_size(device.size),
                if device.removable {
                    "съёмный"
                } else {
                    "внутренний"
                }
            );
        }
        return Ok(());
    }

    if cli.check_updates {
        match fortuna_updater::check(
            fortuna_updater::DEFAULT_REPOSITORY,
            env!("CARGO_PKG_VERSION"),
        )? {
            Some(release) => println!("Доступна версия {}: {}", release.version, release.page),
            None => println!("Обновлений нет"),
        }
        return Ok(());
    }

    if cli.dd_queue_depth.is_some() {
        if !matches!(cli.mode, ModeArg::Dd) || cli.inspect {
            return Err(FortunaError::InvalidImage(
                "--dd-queue-depth требует запись в режиме --mode dd".into(),
            ));
        }
        if !cfg!(windows) {
            return Err(FortunaError::NotImplemented(
                "асинхронная очередь DD доступна только в Windows",
            ));
        }
    }

    let image_path = cli
        .image
        .ok_or_else(|| FortunaError::InvalidImage("укажите --image".to_string()))?;
    if !cli.inspect && !cli.yes && io::stdin().is_terminal() && io::stdout().is_terminal() {
        show_loading_art()?;
    }
    let image = if matches!(cli.mode, ModeArg::Dd) && !cli.inspect {
        fortuna_image::inspect_for_dd(&image_path)?
    } else {
        fortuna_image::inspect(&image_path)?
    };
    println!(
        "Образ: {} | {} | {}",
        image.path.display(),
        image.kind,
        format_size(image.size)
    );
    for note in &image.notes {
        println!("  • {note}");
    }
    if cli.inspect {
        return Ok(());
    }
    if matches!(cli.mode, ModeArg::Iso) && !matches!(cli.fs, FsArg::Fat32) {
        return Err(FortunaError::NotImplemented(
            "ISO-режим поддерживает только FAT32",
        ));
    }

    let device_key = cli
        .device
        .ok_or_else(|| FortunaError::DeviceNotFound("укажите --device".to_string()))?;
    let devices = fortuna_device::list_devices(cli.show_internal)?;
    let device = devices
        .iter()
        .find(|device| device.id == device_key || device.path.to_string_lossy() == device_key)
        .cloned()
        .ok_or_else(|| FortunaError::DeviceNotFound(device_key.clone()))?;

    if !fortuna_platform::is_elevated() {
        return Err(FortunaError::PermissionDenied);
    }
    if !cli.yes
        && !confirm(
            &format!("{} ({})", device, device.path.display()),
            &image.path.to_string_lossy(),
        )?
    {
        println!("Отменено");
        return Ok(());
    }

    if !fortuna_device::list_devices(cli.show_internal)?.contains(&device) {
        return Err(FortunaError::DeviceNotFound(device.to_string()));
    }

    let options = WriteOptions {
        mode: match cli.mode {
            ModeArg::Iso => WriteMode::Iso,
            ModeArg::Dd => WriteMode::Dd,
        },
        scheme: match cli.scheme {
            SchemeArg::Mbr => PartitionScheme::Mbr,
            SchemeArg::Gpt => PartitionScheme::Gpt,
            SchemeArg::GptEsp => PartitionScheme::GptEsp,
        },
        fs: match cli.fs {
            FsArg::Fat32 => TargetFs::Fat32,
            FsArg::Exfat => TargetFs::ExFat,
            FsArg::Ntfs => TargetFs::Ntfs,
        },
        hash: match cli.hash {
            HashArg::Sha256 => HashAlgorithm::Sha256,
            HashArg::Md5 => HashAlgorithm::Md5,
            HashArg::None => HashAlgorithm::None,
        },
        verify: !cli.no_verify,
        wim_split: !cli.no_wim_split,
    };

    let report = fortuna_writer::write_image_with_dd_queue(
        &image_path,
        &device.path,
        device.size,
        &options,
        cli.dd_queue_depth.map(|depth| depth as u8),
        |event| {
            match event {
                WriteEvent::Progress(progress) => {
                    let percent = progress.fraction() * 100.0;
                    print!(
                        "\r{}: {percent:5.1}% ({} / {})",
                        progress.stage,
                        format_size(progress.written),
                        format_size(progress.total)
                    );
                    let _ = io::stdout().flush();
                }
                WriteEvent::Message(message) => println!("\n{message}"),
                WriteEvent::Finished(_) => println!(),
                WriteEvent::Failed(message) => println!("\n{message}"),
                WriteEvent::Cancelled => println!("\nОтменено"),
            }
            ControlFlow::Continue(())
        },
    )?;
    println!(
        "Готово: {} за {:.1} c, {}/с{}",
        format_size(report.bytes),
        report.elapsed.as_secs_f64(),
        format_size(report.average_speed as u64),
        report
            .hash
            .map(|hash| format!("\nSHA/MD5: {hash}"))
            .unwrap_or_default()
    );
    for (stage, duration) in report.timings.stages() {
        println!(
            "{} — {:.3} s",
            fortuna_i18n::tr(fortuna_i18n::Language::Ru, stage),
            duration.as_secs_f64()
        );
    }
    Ok(())
}

fn show_loading_art() -> io::Result<()> {
    use terminal_size::{Height, Width, terminal_size};

    const ART: &str = include_str!("../assets/fortuna-ascii.txt");
    let rows: Vec<_> = ART.lines().map(str::as_bytes).collect();
    let source_width = rows[0].len();
    let source_height = rows.len();
    let (Width(columns), Height(lines)) = terminal_size().unwrap_or((Width(80), Height(24)));

    // Reserve rows for the loading message, image details, and confirmation.
    let height = source_height
        .min(usize::from(lines).saturating_sub(8))
        .min(usize::from(columns).saturating_sub(1) * source_height / source_width);
    let width = height * source_width / source_height;
    let mut stdout = io::stdout().lock();
    for y in 0..height {
        let row = rows[y * source_height / height];
        let line: Vec<_> = (0..width).map(|x| row[x * source_width / width]).collect();
        stdout.write_all(&line)?;
        stdout.write_all(b"\n")?;
    }
    writeln!(stdout, "\nПодготовка образа…")?;
    stdout.flush()
}

fn confirm(device: &str, image: &str) -> Result<bool> {
    println!("ВНИМАНИЕ: все данные на устройстве '{device}' будут удалены.");
    println!("Образ: {image}");
    print!("Для подтверждения введите YES: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer)? == 0 {
        return Ok(false);
    }
    Ok(answer.trim() == "YES")
}
