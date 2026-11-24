use eframe::egui;
use flume::{Receiver, Sender};
use fortuna_core::{
    AppSettings, DeviceInfo, HashAlgorithm, ImageInfo, PartitionScheme, Progress, TargetFs,
    WriteEvent, WriteMode, WriteOptions, WriteReport, format_size, save_settings,
};
use fortuna_i18n::{Language, tr};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppState {
    Idle,
    Writing,
}

pub struct FortunaApp {
    settings: AppSettings,
    language: Language,
    image: Option<ImageInfo>,
    devices: Vec<DeviceInfo>,
    selected_device: Option<String>,
    state: AppState,
    progress: Option<Progress>,
    report: Option<WriteReport>,
    status: String,
    log: Vec<String>,
    cancel: Arc<AtomicBool>,
    tx: Sender<WriteEvent>,
    rx: Receiver<WriteEvent>,
    elevated: bool,
    update_status: String,
    update_rx: Option<Receiver<fortuna_core::Result<Option<fortuna_updater::Release>>>>,
    confirm_device: Option<DeviceInfo>,
}

impl FortunaApp {
    pub fn new(settings: AppSettings, context: egui::Context) -> Self {
        let language = Language::from_code(&settings.language);
        let devices = fortuna_device::list_devices(settings.show_internal).unwrap_or_default();
        let selected_device = None;
        let image = settings
            .last_image
            .as_deref()
            .and_then(|path| fortuna_image::inspect_for_dd(path).ok());
        let (tx, rx) = flume::unbounded();

        let mut app = Self {
            update_rx: None,
            confirm_device: None,
            settings,
            language,
            image,
            devices,
            selected_device,
            state: AppState::Idle,
            progress: None,
            report: None,
            status: tr(language, "ready").to_string(),
            log: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            elevated: fortuna_platform::is_elevated(),
            update_status: String::new(),
        };
        if app.settings.check_updates {
            app.check_updates(context);
        }
        app
    }

    fn text(&self, key: &str) -> &'static str {
        tr(self.language, key)
    }

    fn push_log(&mut self, message: impl Into<String>) {
        let line = message.into();
        tracing::info!("{line}");
        self.log.push(line);
        if self.log.len() > 300 {
            self.log.remove(0);
        }
    }

    fn selected_device(&self) -> Option<&DeviceInfo> {
        self.selected_device
            .as_ref()
            .and_then(|id| self.devices.iter().find(|device| &device.id == id))
    }

    fn refresh_devices(&mut self) {
        match fortuna_device::list_devices(self.settings.show_internal) {
            Ok(devices) => {
                self.devices = devices;
                if !self
                    .selected_device
                    .as_ref()
                    .is_some_and(|id| self.devices.iter().any(|device| &device.id == id))
                {
                    self.selected_device = None;
                }
                self.push_log(format!("Найдено устройств: {}", self.devices.len()));
            }
            Err(error) => self.push_log(format!("Ошибка перечисления дисков: {error}")),
        }
    }

    fn choose_image(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Образы", &["iso", "img", "raw", "bin"])
            .pick_file()
        else {
            return;
        };
        match fortuna_image::inspect_for_dd(&path) {
            Ok(info) => {
                self.settings.mode = match info.kind {
                    fortuna_core::ImageKind::RawImage | fortuna_core::ImageKind::LinuxIso => {
                        WriteMode::Dd
                    }
                    _ => WriteMode::Iso,
                };
                self.push_log(format!("Образ: {} ({})", path.display(), info.kind));
                self.settings.last_image = Some(path);
                self.image = Some(info);
                self.status = self.text("ready").to_string();
            }
            Err(error) => self.push_log(format!("Не удалось прочитать образ: {error}")),
        }
    }

    fn save(&mut self) {
        self.settings.language = self.language.to_string();
        self.settings.last_device_id = self.selected_device.clone();
        if let Err(error) = save_settings(&self.settings) {
            self.push_log(format!("Не удалось сохранить настройки: {error}"));
        }
    }

    fn start_write(&mut self, device: DeviceInfo, context: egui::Context) {
        let Some(image) = self.image.clone() else {
            self.status = self.text("select_image_first").to_string();
            return;
        };
        if !self.elevated {
            self.status = self.text("not_elevated_hint").to_string();
            return;
        }

        self.save();
        self.cancel.store(false, Ordering::Relaxed);
        self.state = AppState::Writing;
        self.progress = None;
        self.report = None;
        self.status = self.text("working").to_string();
        self.push_log(format!(
            "Запись на {} ({})",
            device.name,
            device.path.display()
        ));

        let tx_for_callback = self.tx.clone();
        let tx_for_errors = self.tx.clone();
        let cancel = Arc::clone(&self.cancel);
        let options = self.options();
        let source = image.path.clone();
        let target = device.path.clone();
        let target_size = device.size;

        std::thread::spawn(move || {
            let callback_context = context.clone();
            let result = (|| {
                let current = fortuna_device::list_devices(!device.removable)?;
                if !current.contains(&device) {
                    return Err(fortuna_core::FortunaError::DeviceNotFound(
                        device.to_string(),
                    ));
                }
                fortuna_writer::write_image(&source, &target, target_size, &options, move |event| {
                    let should_stop =
                        cancel.load(Ordering::Relaxed) && !matches!(event, WriteEvent::Finished(_));
                    let _ = tx_for_callback.send(event);
                    callback_context.request_repaint();
                    if should_stop {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })
            })();
            if let Err(error) = result {
                let event = if matches!(error, fortuna_core::FortunaError::Cancelled) {
                    WriteEvent::Cancelled
                } else {
                    WriteEvent::Failed(error.to_string())
                };
                let _ = tx_for_errors.send(event);
                context.request_repaint();
            }
        });
    }

    fn options(&self) -> WriteOptions {
        WriteOptions {
            mode: self.settings.mode,
            scheme: self.settings.scheme,
            fs: TargetFs::Fat32,
            hash: self.settings.hash,
            verify: self.settings.verify,
            wim_split: self.settings.wim_split,
        }
    }

    fn handle_event(&mut self, event: WriteEvent) {
        match event {
            WriteEvent::Progress(progress) => self.progress = Some(progress),
            WriteEvent::Message(message) => self.push_log(message),
            WriteEvent::Finished(report) => {
                self.push_log(format!(
                    "Запись завершена: {} за {:.1} с ({}/с), верификация: {}",
                    format_size(report.bytes),
                    report.elapsed.as_secs_f64(),
                    format_size(report.average_speed as u64),
                    if report.verified { "да" } else { "нет" }
                ));
                if let Some(hash) = &report.hash {
                    self.push_log(format!("Хэш образа: {hash}"));
                }
                for (stage, duration) in report.timings.stages() {
                    self.push_log(format!(
                        "{} — {:.3} s",
                        self.text(stage),
                        duration.as_secs_f64()
                    ));
                }
                self.report = Some(report);
                self.status = self.text("write_done").to_string();
                self.state = AppState::Idle;
            }
            WriteEvent::Failed(message) => {
                self.status = format!("{}: {message}", self.text("write_failed"));
                self.push_log(self.status.clone());
                self.state = AppState::Idle;
            }
            WriteEvent::Cancelled => {
                self.status = self.text("write_cancelled").to_string();
                self.push_log(self.status.clone());
                self.state = AppState::Idle;
            }
        }
    }

    fn check_updates(&mut self, context: egui::Context) {
        self.update_status = self.text("working").to_string();
        let (tx, rx) = flume::bounded(1);
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(fortuna_updater::check(
                fortuna_updater::DEFAULT_REPOSITORY,
                env!("CARGO_PKG_VERSION"),
            ));
            context.request_repaint();
        });
    }

    fn poll_updates(&mut self) {
        let Some(rx) = &self.update_rx else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(flume::TryRecvError::Empty) => return,
            Err(flume::TryRecvError::Disconnected) => Err(fortuna_core::FortunaError::Update(
                self.text("update_failed").to_string(),
            )),
        };
        self.update_rx = None;
        self.update_status = match result {
            Ok(Some(release)) => format!("{} {}", self.text("update_available"), release.version),
            Ok(None) => self.text("update_none").to_string(),
            Err(error) => format!("{}: {error}", self.text("update_failed")),
        };
    }

    fn elevate(&mut self) {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match fortuna_platform::elevate(&args) {
            Ok(()) => std::process::exit(0),
            Err(error) => self.push_log(format!("Не удалось повысить права: {error}")),
        }
    }
}

impl eframe::App for FortunaApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_updates();
        while let Ok(event) = self.rx.try_recv() {
            self.handle_event(event);
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Fortuna");
                ui.separator();
                ui.label(self.text("language"));
                let mut language = self.language;
                egui::ComboBox::from_id_salt("language")
                    .selected_text(language.to_string())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut language, Language::Ru, "Русский");
                        ui.selectable_value(&mut language, Language::En, "English");
                    });
                if language != self.language {
                    self.language = language;
                    self.settings.language = language.to_string();
                    self.save();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        self.update_rx.is_none(),
                        egui::Button::new(self.text("check_updates")),
                    )
                    .clicked()
                {
                    self.check_updates(ui.ctx().clone());
                }
                if !self.update_status.is_empty() {
                    ui.label(self.update_status.as_str());
                }
            });
        });

        if !self.elevated {
            egui::Panel::top("permissions").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::YELLOW, self.text("not_elevated"));
                    ui.label(self.text("not_elevated_hint"));
                    if ui.button(self.text("elevate")).clicked() {
                        self.save();
                        self.elevate();
                    }
                });
            });
        }

        egui::Panel::left("settings")
            .resizable(true)
            .default_size(320.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading(self.text("image"));
                    if ui.button(self.text("choose_image")).clicked() {
                        self.choose_image();
                    }
                    if let Some(image) = &self.image {
                        ui.label(format!("{}", image.path.display()));
                        ui.label(format!("{}: {}", self.text("image_kind"), image.kind));
                        ui.label(format!(
                            "{}: {}",
                            self.text("image_size"),
                            format_size(image.size)
                        ));
                        if let Some(label) = &image.label {
                            ui.label(format!("{}: {}", self.text("image_label"), label));
                        }
                        ui.label(if image.bios_boot {
                            self.text("bios_boot")
                        } else {
                            self.text("bios_boot_no")
                        });
                        ui.label(if image.uefi_boot {
                            self.text("uefi_boot")
                        } else {
                            self.text("uefi_boot_no")
                        });
                        if image.wim_needs_split() {
                            ui.colored_label(egui::Color32::YELLOW, self.text("wim_large"));
                        }
                        for note in &image.notes {
                            ui.label(format!("• {note}"));
                        }
                    } else {
                        ui.label(self.text("no_image"));
                    }

                    ui.separator();
                    ui.heading(self.text("device"));
                    let selected = self
                        .selected_device()
                        .map(DeviceInfo::to_string)
                        .unwrap_or_else(|| self.text("no_device").to_string());
                    egui::ComboBox::from_id_salt("device")
                        .width(280.0)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for device in &self.devices {
                                let id = device.id.clone();
                                ui.selectable_value(
                                    &mut self.selected_device,
                                    Some(id),
                                    device.to_string(),
                                );
                            }
                        });
                    if ui.button(self.text("refresh")).clicked() {
                        self.refresh_devices();
                    }
                    let show_internal_label = self.text("show_internal");
                    if ui
                        .checkbox(&mut self.settings.show_internal, show_internal_label)
                        .clicked()
                    {
                        self.refresh_devices();
                        self.save();
                    }

                    ui.separator();
                    ui.heading(self.text("mode"));
                    egui::ComboBox::from_id_salt("mode")
                        .selected_text(self.settings.mode.to_string())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.settings.mode, WriteMode::Iso, "ISO");
                            ui.selectable_value(&mut self.settings.mode, WriteMode::Dd, "DD");
                        });
                    ui.label(self.text("partition_scheme"));
                    egui::ComboBox::from_id_salt("scheme")
                        .selected_text(self.settings.scheme.to_string())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.settings.scheme,
                                PartitionScheme::Mbr,
                                PartitionScheme::Mbr.to_string(),
                            );
                            ui.selectable_value(
                                &mut self.settings.scheme,
                                PartitionScheme::Gpt,
                                PartitionScheme::Gpt.to_string(),
                            );
                            ui.selectable_value(
                                &mut self.settings.scheme,
                                PartitionScheme::GptEsp,
                                PartitionScheme::GptEsp.to_string(),
                            );
                        });
                    if self.settings.mode == WriteMode::Iso {
                        ui.label(format!("{}: FAT32", self.text("filesystem")));
                    }
                    ui.label(self.text("hash"));
                    egui::ComboBox::from_id_salt("hash")
                        .selected_text(self.settings.hash.to_string())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.settings.hash,
                                HashAlgorithm::Sha256,
                                HashAlgorithm::Sha256.to_string(),
                            );
                            ui.selectable_value(
                                &mut self.settings.hash,
                                HashAlgorithm::Md5,
                                HashAlgorithm::Md5.to_string(),
                            );
                            ui.selectable_value(
                                &mut self.settings.hash,
                                HashAlgorithm::None,
                                HashAlgorithm::None.to_string(),
                            );
                        });
                    let verify_label = self.text("verify");
                    let split_label = self.text("wim_split");
                    ui.checkbox(&mut self.settings.verify, verify_label);
                    ui.checkbox(&mut self.settings.wim_split, split_label);
                });
            });

        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical(|ui| {
                ui.heading(self.status.as_str());
                if let Some(progress) = &self.progress {
                    let fraction = progress.fraction();
                    ui.add(
                        egui::ProgressBar::new(fraction).text(format!("{:.1}%", fraction * 100.0)),
                    );
                    ui.label(format!(
                        "{}: {} / {}",
                        progress.stage,
                        format_size(progress.written),
                        format_size(progress.total),
                    ));
                    if progress.bytes_per_sec > 0.0 {
                        ui.label(format!(
                            "{}: {}/с   {}: {:.1} с",
                            self.text("speed"),
                            format_size(progress.bytes_per_sec as u64),
                            self.text("elapsed"),
                            progress.written as f64 / progress.bytes_per_sec,
                        ));
                    }
                }
                if let Some(report) = &self.report {
                    ui.label(format!(
                        "{}: {}   {}: {:.1} с   {}: {}/с",
                        self.text("write_done"),
                        format_size(report.bytes),
                        self.text("elapsed"),
                        report.elapsed.as_secs_f64(),
                        self.text("speed"),
                        format_size(report.average_speed as u64),
                    ));
                }
                ui.horizontal(|ui| {
                    let can_start = self.image.is_some()
                        && self.selected_device.is_some()
                        && self.state == AppState::Idle
                        && self.elevated;
                    if ui
                        .add_enabled(can_start, egui::Button::new(self.text("start")))
                        .clicked()
                    {
                        self.confirm_device = self.selected_device().cloned();
                    }
                    if self.state == AppState::Writing && ui.button(self.text("cancel")).clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                });

                ui.separator();
                ui.label(self.text("log"));
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.log {
                            ui.label(line.as_str());
                        }
                    });
            });
        });

        if let Some(device) = self.confirm_device.clone() {
            let modal = egui::Modal::new(egui::Id::unique("confirm_write")).show(ui.ctx(), |ui| {
                ui.heading(self.text("confirm_write"));
                ui.label(device.to_string());
                ui.label(device.path.display().to_string());
                if let Some(image) = &self.image {
                    ui.label(image.path.display().to_string());
                }
                ui.horizontal(|ui| {
                    if ui.button(self.text("cancel")).clicked() {
                        self.confirm_device = None;
                    }
                    if ui.button(self.text("start")).clicked() {
                        self.confirm_device = None;
                        self.start_write(device, ui.ctx().clone());
                    }
                });
            });
            if modal.should_close() {
                self.confirm_device = None;
            }
        }
    }
}
