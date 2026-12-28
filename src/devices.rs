//! Системные устройства: установленные в Windows сканеры и принтеры.
//!
//! Сканирование идёт через WIA 2.0 (крейт `pagescan`), печать — через
//! системный рендерер `Windows.Data.Pdf` и XPS-очередь (крейт `winprint`).
//! Приложение не содержит драйверов: оно использует то, что уже установлено
//! в Windows.
//!
//! На остальных платформах интерфейс не показывает эти кнопки, а функции
//! возвращают понятную ошибку. Поэтому модуль собирается всегда, а не только
//! под `cfg(windows)`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

#[cfg(windows)]
use crate::build;
use crate::build::BuildOptions;
use crate::model::PageRef;

/// Сканер, видимый в системе.
#[derive(Clone, Debug)]
pub struct ScannerInfo {
    pub id: String,
    pub name: String,
    pub sources: Vec<ScannerSource>,
}

/// Источник бумаги у сканера: планшет или автоподатчик.
#[derive(Clone, Debug)]
pub struct ScannerSource {
    pub id: String,
    pub label: String,
    /// Автоподатчик: у него имеет смысл выбирать двустороннее сканирование.
    pub feeder: bool,
    /// Драйвер сообщает, что источник умеет сканировать обе стороны.
    pub duplex: bool,
}

impl ScannerSource {
    pub fn supports_duplex(&self) -> bool {
        self.feeder && self.duplex
    }
}

/// Цветовая схема сканирования.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanColor {
    Color,
    Gray,
}

impl ScanColor {
    pub fn label(self) -> &'static str {
        match self {
            Self::Color => "Цветной",
            Self::Gray => "Оттенки серого",
        }
    }
}

/// Что и как сканировать. Устройство и источник заданы их идентификаторами
/// WIA, чтобы не зависеть от позиции в списке.
#[derive(Clone, Debug)]
pub struct ScanRequest {
    pub device_id: String,
    pub source_id: Option<String>,
    pub dpi: u32,
    pub color: ScanColor,
    pub duplex: bool,
}

/// Событие сканирования, приходящее в поток интерфейса.
#[derive(Debug)]
pub enum ScanEvent {
    /// Строка состояния для пользователя.
    Progress(String),
    /// Готовая страница: путь к PNG или причина, по которой её не удалось
    /// записать на диск.
    Page(Result<PathBuf, String>),
    /// Сканирование закончилось; это последнее событие.
    Done(ScanDone),
}

/// Итог сканирования.
#[derive(Clone, Debug)]
pub struct ScanDone {
    /// Текст ошибки. Для отменённого сканирования — `None`.
    pub error: Option<String>,
    /// Сканирование остановлено пользователем.
    pub cancelled: bool,
    /// Сколько страниц отдал драйвер.
    pub delivered: usize,
}

/// Ручка управления идущим сканированием.
pub struct ScanControl {
    cancel: Box<dyn Fn() + Send + Sync>,
}

impl ScanControl {
    /// Попросить сканер остановиться. Уже полученные страницы останутся.
    pub fn cancel(&self) {
        (self.cancel)();
    }
}

/// Перечислить установленные сканеры. Может занять заметное время, если в
/// системе есть сетевые устройства, поэтому интерфейс вызывает это в фоне.
pub fn list_scanners() -> Result<Vec<ScannerInfo>, String> {
    imp::list_scanners()
}

/// Начать сканирование. Страницы пишутся в `out_dir` в виде PNG.
///
/// Возвращается сразу; события приходят в `events`. Поток и работу с COM
/// `pagescan` создаёт сам, поэтому вызывать можно с потока интерфейса.
pub fn start_scan(
    request: &ScanRequest,
    out_dir: PathBuf,
    events: Sender<ScanEvent>,
) -> Result<ScanControl, String> {
    imp::start_scan(request, out_dir, events)
}

/// Перечислить установленные принтеры, включая сетевые.
pub fn list_printers() -> Result<Vec<String>, String> {
    imp::list_printers()
}

/// Имя принтера по умолчанию, если оно задано.
pub fn default_printer() -> Option<String> {
    imp::default_printer()
}

/// Открыть собственное окно параметров драйвера принтера (бумага,
/// ориентация, двусторонняя печать и т. п.).
pub fn open_printer_preferences(printer: &str) -> Result<(), String> {
    imp::open_printer_preferences(printer)
}

/// Собрать страницы во временный PDF и отправить его на принтер.
///
/// Сборка и печать блокируют поток, поэтому вызываются из фонового потока
/// интерфейса. `temp_pdf` — уникальный путь для промежуточного файла.
pub fn print_document(
    pages: &[PageRef],
    options: &BuildOptions,
    printer: &str,
    copies: u16,
    temp_pdf: &Path,
) -> Result<(), String> {
    imp::print_document(pages, options, printer, copies, temp_pdf)
}

#[cfg(windows)]
mod imp {
    use super::*;

    use std::process::Command;
    use std::sync::mpsc::channel;
    use std::thread;

    use pagescan::{
        ColorMode, ErrorKind as ScanErrorKind, Progress, ScanEvent as PagescanEvent, ScanOptions,
        SourceChoice, SourceKind,
    };

    use winprint::printer::{
        DxgiPrintContextError, FilePrinter, PrintOutcome, PrinterDevice, TimedPrinter,
        WinPdfPrinter, WinPdfPrinterError,
    };
    use winprint::ticket::{Copies, PrintTicketBuilder};

    /// Сколько времени даём заданию печати на отрисовку и передачу в очередь.
    /// Без этого сбойный драйвер мог бы держать «Печать: …» бесконечно.
    const PRINT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

    fn source_label(source: &pagescan::Source) -> String {
        let kind = match source.kind {
            SourceKind::Flatbed => "Планшет",
            SourceKind::Feeder => "Автоподатчик",
            SourceKind::Camera => "Камера",
            _ => "Источник",
        };
        if source.duplex && source.kind == SourceKind::Feeder {
            format!("{kind} (двусторонний)")
        } else {
            kind.to_owned()
        }
    }

    pub(super) fn list_scanners() -> Result<Vec<ScannerInfo>, String> {
        let devices = pagescan::list_scanners()
            .map_err(|error| format!("Не удалось получить список сканеров: {error}"))?;
        Ok(devices
            .into_iter()
            .map(|device| ScannerInfo {
                id: device.id,
                name: device.name,
                sources: device
                    .sources
                    .into_iter()
                    .map(|source| ScannerSource {
                        label: source_label(&source),
                        feeder: source.kind == SourceKind::Feeder,
                        duplex: source.duplex,
                        id: source.id,
                    })
                    .collect(),
            })
            .collect())
    }

    /// То, что фоновый поток записи получает от драйвера. Картинка
    /// кодируется в PNG и пишется на диск отдельно, чтобы медленный диск не
    /// задерживал протяжку автоподатчика.
    enum Work {
        Progress(String),
        Page {
            number: usize,
            image: image::DynamicImage,
        },
        Done {
            error: Option<String>,
            cancelled: bool,
            delivered: usize,
        },
    }

    fn translate_error(error: &pagescan::ScanError) -> String {
        match error.kind {
            ScanErrorKind::NotFound => {
                "Сканер не найден. Проверьте, что он включён и подключён, и обновите список."
                    .to_owned()
            }
            ScanErrorKind::FeederEmpty => "В автоподатчике нет бумаги".to_owned(),
            ScanErrorKind::FeederJam => "Замятие бумаги в автоподатчике".to_owned(),
            ScanErrorKind::Cancelled => "Сканирование остановлено".to_owned(),
            _ => format!("Ошибка сканера: {}", error.message),
        }
    }

    pub(super) fn start_scan(
        request: &ScanRequest,
        out_dir: PathBuf,
        events: Sender<ScanEvent>,
    ) -> Result<ScanControl, String> {
        if !(50..=1200).contains(&request.dpi) {
            return Err("DPI сканирования должно быть от 50 до 1200".to_owned());
        }
        std::fs::create_dir_all(&out_dir)
            .map_err(|error| format!("Не удалось создать папку для сканов: {error}"))?;

        let mut options = ScanOptions::new(&request.device_id);
        options.source = match &request.source_id {
            Some(id) => SourceChoice::Id(id.clone()),
            None => SourceChoice::Auto,
        };
        options.dpi = request.dpi;
        options.color = match request.color {
            ScanColor::Color => ColorMode::Color,
            ScanColor::Gray => ColorMode::Gray,
        };
        options.duplex = request.duplex;

        let (work_tx, work_rx) = channel::<Work>();
        let writer_events = events.clone();
        let writer_dir = out_dir.clone();
        thread::Builder::new()
            .name("pdf-stitch-scan-writer".to_owned())
            .spawn(move || {
                for work in work_rx {
                    match work {
                        Work::Progress(progress) => {
                            let _ = writer_events.send(ScanEvent::Progress(progress));
                        }
                        Work::Page { number, image } => {
                            let path = writer_dir.join(format!("scan-{number:04}.png"));
                            let result = match image.save(&path) {
                                Ok(()) => Ok(path),
                                Err(error) => Err(format!(
                                    "Не удалось сохранить страницу {number} в «{}»: {error}",
                                    path.display()
                                )),
                            };
                            let _ = writer_events.send(ScanEvent::Page(result));
                        }
                        Work::Done {
                            error,
                            cancelled,
                            delivered,
                        } => {
                            let _ = writer_events.send(ScanEvent::Done(ScanDone {
                                error,
                                cancelled,
                                delivered,
                            }));
                            break;
                        }
                    }
                }
            })
            .map_err(|error| format!("Не удалось запустить поток записи сканов: {error}"))?;

        let handle = pagescan::start_scan(&options, move |handle, event| {
            let work = match event {
                PagescanEvent::Progress(Progress::Percent(percent)) => {
                    Work::Progress(format!("Сканирование… {percent}%"))
                }
                PagescanEvent::Progress(Progress::PageDone(number)) => {
                    Work::Progress(format!("Получена страница {number}"))
                }
                PagescanEvent::Progress(Progress::Receiving) => {
                    Work::Progress("Идёт передача данных от сканера…".to_owned())
                }
                PagescanEvent::Page { number, image } => Work::Page { number, image },
                PagescanEvent::Done(outcome) => {
                    let cancelled = outcome
                        .error
                        .as_ref()
                        .is_some_and(|error| error.kind == ScanErrorKind::Cancelled);
                    let error = outcome
                        .error
                        .as_ref()
                        .filter(|error| error.kind != ScanErrorKind::Cancelled)
                        .map(translate_error);
                    Work::Done {
                        error,
                        cancelled,
                        delivered: outcome.delivered,
                    }
                }
                _ => return,
            };
            // Если поток записи уже завершился (например, интерфейс закрыт),
            // не даём сканеру продолжать впустую.
            if work_tx.send(work).is_err() {
                handle.cancel();
            }
        })
        .map_err(|error| format!("Не удалось начать сканирование: {error}"))?;

        Ok(ScanControl {
            cancel: Box::new(move || handle.cancel()),
        })
    }

    pub(super) fn list_printers() -> Result<Vec<String>, String> {
        let devices = PrinterDevice::all()
            .map_err(|error| format!("Не удалось получить список принтеров: {error}"))?;
        Ok(devices
            .into_iter()
            .map(|device| device.name().to_owned())
            .collect())
    }

    pub(super) fn default_printer() -> Option<String> {
        PrinterDevice::user_default()
            .ok()
            .flatten()
            .map(|device| device.name().to_owned())
    }

    pub(super) fn print_document(
        pages: &[PageRef],
        options: &BuildOptions,
        printer: &str,
        copies: u16,
        temp_pdf: &Path,
    ) -> Result<(), String> {
        if copies == 0 {
            return Err("Число копий должно быть больше нуля".to_owned());
        }
        build::build_pdf(pages, options, temp_pdf)
            .map_err(|error| format!("Не удалось собрать PDF для печати: {error}"))?;

        let device = PrinterDevice::by_os_name(printer)
            .map_err(|error| format!("Принтер «{printer}» недоступен: {error}"))?;
        let mut ticket = PrintTicketBuilder::new(&device)
            .map_err(|error| format!("Не удалось получить настройки принтера: {error}"))?;
        if copies > 1 {
            ticket
                .merge(Copies(copies))
                .map_err(|error| format!("Принтер не принял число копий: {error}"))?;
        }
        let ticket = ticket
            .build()
            .map_err(|error| format!("Не удалось подготовить задание печати: {error}"))?;
        // Windows.Data.Pdf рисует страницы PDF в том виде, в каком они есть:
        // векторные страницы остаются векторными, а сканы — картинками.
        let mut printer = WinPdfPrinter::new(device);
        printer.set_timeout(Some(PRINT_TIMEOUT));
        match printer.print(temp_pdf, ticket) {
            Ok(PrintOutcome::Completed) => Ok(()),
            Ok(PrintOutcome::Canceled) => Err("Задание печати было отменено в очереди".to_owned()),
            Err(WinPdfPrinterError::DxgiPrintContextError(DxgiPrintContextError::TimedOut(_))) => {
                Err(format!(
                    "Печать не завершилась за {} минут — задание отменено",
                    PRINT_TIMEOUT.as_secs() / 60
                ))
            }
            Err(error) => Err(format!("Не удалось напечатать: {error}")),
        }
    }

    pub(super) fn open_printer_preferences(printer: &str) -> Result<(), String> {
        if printer.is_empty() || printer.contains('"') || printer.chars().any(char::is_control) {
            return Err("Некорректное имя принтера".to_owned());
        }
        use std::os::windows::process::CommandExt;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let rundll32 = Path::new(&root).join("System32").join("rundll32.exe");
        Command::new(rundll32)
            .raw_arg("printui.dll,PrintUIEntry")
            .raw_arg("/e")
            .raw_arg("/n")
            .raw_arg(format!("\"{printer}\""))
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Не удалось открыть свойства принтера: {error}"))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub(super) fn list_scanners() -> Result<Vec<ScannerInfo>, String> {
        Err("Сканирование доступно только в Windows".to_owned())
    }

    pub(super) fn start_scan(
        _request: &ScanRequest,
        _out_dir: PathBuf,
        _events: Sender<ScanEvent>,
    ) -> Result<ScanControl, String> {
        Err("Сканирование доступно только в Windows".to_owned())
    }

    pub(super) fn list_printers() -> Result<Vec<String>, String> {
        Err("Печать через системные принтеры доступна только в Windows".to_owned())
    }

    pub(super) fn default_printer() -> Option<String> {
        None
    }

    pub(super) fn open_printer_preferences(_printer: &str) -> Result<(), String> {
        Err("Настройки принтера доступны только в Windows".to_owned())
    }

    pub(super) fn print_document(
        _pages: &[PageRef],
        _options: &BuildOptions,
        _printer: &str,
        _copies: u16,
        _temp_pdf: &Path,
    ) -> Result<(), String> {
        Err("Печать через системные принтеры доступна только в Windows".to_owned())
    }
}
