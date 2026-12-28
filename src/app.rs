//! Окно приложения: список страниц слева, превью по центру, действия сверху.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui;

use pdf_stitch::build::{self, BuildOptions};
use pdf_stitch::devices::{
    self, ScanColor, ScanControl, ScanDone, ScanEvent, ScanRequest, ScannerInfo, ScannerSource,
};
use pdf_stitch::model::{CropRect, PageRef, PageSource, is_image_path, is_pdf_path};
use pdf_stitch::preview;

const IMAGE_FILTER: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff"];

/// Высота строки списка страниц. `ScrollArea::show_rows` требует постоянной
/// высоты, поэтому миниатюра и подписи вписаны в неё.
const ROW_HEIGHT: f32 = 124.0;
const THUMB_WIDTH: f32 = 88.0;
const THUMB_HEIGHT: f32 = 112.0;
/// Сколько миниатюр держать в памяти. Одна страница A4 — около 100 КБ;
/// 400 штук — десятки мегабайт, что разумно для списка на сотни страниц.
const THUMB_CACHE_LIMIT: usize = 400;
const MIN_PREVIEW_SCALE: f32 = 0.05;
const MAX_PREVIEW_SCALE: f32 = 8.0;
/// Сколько шагов отмены держать в памяти. Снимок — это список страниц и
/// выделение; для тысяч страниц сто снимков всё ещё стоят разумных денег.
const UNDO_LIMIT: usize = 100;

/// Как вписано превью. `Manual` означает, что масштаб задан кнопками или
/// колесом, и не пересчитывается при изменении размера окна.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FitMode {
    #[default]
    Page,
    Width,
    Manual,
}

struct ViewState {
    mode: FitMode,
    scale: f32,
    /// Масштаб, при котором страница целиком вписана в окно. Процент в
    /// заголовке считается от него: «вписать» — это 100 %.
    fit_scale: f32,
    pan: egui::Vec2,
    /// После включения «по ширине» показать начало страницы, а не середину.
    align_top: bool,
}

/// Как клик по строке меняет выделение.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectMode {
    /// Оставить только эту страницу.
    Replace,
    /// Добавить/убрать страницу, остальные не трогать (Ctrl/⌘).
    Toggle,
    /// Выделить диапазон от якоря до этой страницы (Shift).
    Range,
}

/// Набор выделенных страниц. `active` — страница, которую показывают в
/// превью; `anchor` — откуда начинается диапазон Shift-клика. Индексы всегда
/// относятся к текущему списку; после удаления и перестановки их обновляют.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Selection {
    indices: BTreeSet<usize>,
    active: Option<usize>,
    anchor: Option<usize>,
}

impl Selection {
    fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    fn len(&self) -> usize {
        self.indices.len()
    }

    fn contains(&self, index: usize) -> bool {
        self.indices.contains(&index)
    }

    fn active(&self) -> Option<usize> {
        self.active
    }

    fn sorted(&self) -> Vec<usize> {
        self.indices.iter().copied().collect()
    }

    fn clear(&mut self) {
        self.indices.clear();
        self.active = None;
        self.anchor = None;
    }

    fn select_only(&mut self, index: usize) {
        self.indices.clear();
        self.indices.insert(index);
        self.active = Some(index);
        self.anchor = Some(index);
    }

    fn select_range(&mut self, index: usize, page_count: usize) {
        if page_count == 0 {
            self.clear();
            return;
        }
        let index = index.min(page_count - 1);
        let anchor = self.anchor.unwrap_or(index).min(page_count - 1);
        let (start, end) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.indices = (start..=end).collect();
        self.active = Some(index);
        self.anchor = Some(anchor);
    }

    fn toggle(&mut self, index: usize, page_count: usize) {
        if index >= page_count {
            return;
        }
        if self.indices.remove(&index) {
            if self.active == Some(index) {
                self.active = self.indices.first().copied();
            }
        } else {
            self.indices.insert(index);
            self.active = Some(index);
        }
        self.anchor = Some(index);
    }

    fn select_all(&mut self, page_count: usize) {
        if page_count == 0 {
            self.clear();
            return;
        }
        self.indices = (0..page_count).collect();
        let active = self.active.filter(|&index| index < page_count).unwrap_or(0);
        self.active = Some(active);
        self.anchor = Some(active);
    }
}

/// Состояние для отмены/повтора действия. Выделение входит в снимок: после
/// отмены удаления удобно снова видеть удалённые страницы выделенными.
#[derive(Clone)]
struct Snapshot {
    pages: Vec<PageRef>,
    selection: Selection,
}

/// Открытый диалог разбиения списка на файлы.
struct SplitDialog {
    pages_per_file: usize,
    prefix: String,
    message: Option<String>,
    /// Первый кадр модального окна: клик, которым его открыли, ещё «висит»
    /// в этом кадре и не должен считаться кликом по затемнению.
    just_opened: bool,
}

enum SplitAttempt {
    Done,
    Cancelled,
    Failed(String),
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            mode: FitMode::Page,
            scale: 1.0,
            fit_scale: 1.0,
            pan: egui::Vec2::ZERO,
            align_top: false,
        }
    }
}

#[derive(Default)]
struct Preview {
    key: Option<PageRef>,
    texture: Option<egui::TextureHandle>,
    error: Option<String>,
    view: ViewState,
}

/// За что тянет пользователь в окне кадрирования.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CropDrag {
    Move,
    LeftTop,
    RightTop,
    LeftBottom,
    RightBottom,
}

struct CropEditor {
    index: usize,
    texture: egui::TextureHandle,
    image_size: egui::Vec2,
    rect: CropRect,
    drag: Option<CropDrag>,
    /// Первый кадр модального окна: клик, которым его открыли, ещё «висит»
    /// в этом кадре и не должен считаться кликом по затемнению.
    just_opened: bool,
}

/// Готовая миниатюра или причина, по которой её не удалось построить.
#[derive(Clone)]
enum Thumb {
    Ready(egui::TextureHandle),
    Error(String),
}

/// Кэш миниатюр: страница (источник + поворот + кадр) → текстура. Заполняется по
/// мере прокрутки списка, поэтому длинный PDF не рендерится целиком заранее.
#[derive(Default)]
struct ThumbCache {
    entries: HashMap<PageRef, Thumb>,
    order: VecDeque<PageRef>,
    next_id: u64,
}

impl ThumbCache {
    fn get(&mut self, ctx: &egui::Context, page: &PageRef) -> Thumb {
        if let Some(thumb) = self.entries.get(page) {
            return thumb.clone();
        }
        let thumb = match preview::thumbnail_page(page) {
            Ok(image) => {
                self.next_id += 1;
                Thumb::Ready(ctx.load_texture(
                    format!("page-thumb-{}", self.next_id),
                    image,
                    egui::TextureOptions::LINEAR,
                ))
            }
            Err(error) => Thumb::Error(error),
        };
        while self.order.len() >= THUMB_CACHE_LIMIT {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        self.order.push_back(page.clone());
        self.entries.insert(page.clone(), thumb.clone());
        thumb
    }
}

/// Состояние диалога сканирования. Сканеры ищутся в фоне: перечисление
/// сетевых WIA-устройств может занять секунды.
struct ScanDialog {
    listing: Option<Receiver<Result<Vec<ScannerInfo>, String>>>,
    devices: Vec<ScannerInfo>,
    device_id: Option<String>,
    source_id: Option<String>,
    dpi: u32,
    color: ScanColor,
    duplex: bool,
    message: Option<String>,
    /// Первый кадр модального окна: клик, которым его открыли, ещё «висит»
    /// в этом кадре и не должен считаться кликом по затемнению.
    just_opened: bool,
}

impl ScanDialog {
    fn begin_listing(&mut self, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("pdf-stitch-scan-list".to_owned())
            .spawn(move || {
                let result = devices::list_scanners();
                let _ = sender.send(result);
                repaint.request_repaint();
            });
        self.message = None;
        match spawned {
            Ok(_) => self.listing = Some(receiver),
            Err(error) => {
                self.listing = None;
                self.message = Some(format!("Не удалось запустить поиск сканеров: {error}"));
            }
        }
    }

    fn poll_listing(&mut self) {
        let Some(receiver) = self.listing.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.listing = None;
                self.message = Some("Поиск сканеров завершился без результата".to_owned());
                return;
            }
        };
        self.listing = None;
        match result {
            Ok(devices) => {
                self.devices = devices;
                self.normalize_selection();
                if self.devices.is_empty() {
                    self.message = Some(
                        "Сканеры не найдены. Проверьте, что сканер включён и его драйвер установлен."
                            .to_owned(),
                    );
                }
            }
            Err(error) => {
                self.devices.clear();
                self.device_id = None;
                self.source_id = None;
                self.duplex = false;
                self.message = Some(error);
            }
        }
    }

    fn selected_device(&self) -> Option<&ScannerInfo> {
        self.devices
            .iter()
            .find(|device| Some(device.id.as_str()) == self.device_id.as_deref())
    }

    fn selected_source(&self) -> Option<&ScannerSource> {
        let sources = self
            .selected_device()
            .map(|device| device.sources.as_slice())?;
        sources
            .iter()
            .find(|source| Some(source.id.as_str()) == self.source_id.as_deref())
    }

    /// Не оставлять выбранным устройство или источник, которого больше нет в
    /// списке; у автоподатчика по умолчанию выбрать лицевую сторону.
    fn normalize_selection(&mut self) {
        if !self
            .devices
            .iter()
            .any(|device| Some(device.id.as_str()) == self.device_id.as_deref())
        {
            self.device_id = self.devices.first().map(|device| device.id.clone());
        }
        let sources = self
            .selected_device()
            .map(|device| device.sources.as_slice())
            .unwrap_or(&[]);
        if !sources
            .iter()
            .any(|source| Some(source.id.as_str()) == self.source_id.as_deref())
        {
            self.source_id = sources
                .iter()
                .find(|source| !source.feeder)
                .or_else(|| sources.first())
                .map(|source| source.id.clone());
        }
        if !self
            .selected_source()
            .is_some_and(ScannerSource::supports_duplex)
        {
            self.duplex = false;
        }
    }
}

/// Идущее сканирование. Готовые страницы копятся до конца: так добавление
/// всех страниц попадает в историю одним действием.
struct ScanJob {
    receiver: Receiver<ScanEvent>,
    control: Option<ScanControl>,
    paths: Vec<PathBuf>,
    dpi: u32,
    progress: String,
    message: Option<String>,
}

/// Результат фонового перечисления принтеров.
struct PrinterList {
    printers: Vec<String>,
    default: Option<String>,
}

struct PrintDialog {
    listing: Option<Receiver<Result<PrinterList, String>>>,
    printers: Vec<String>,
    printer: Option<String>,
    only_selected: bool,
    copies: u16,
    message: Option<String>,
    just_opened: bool,
}

impl PrintDialog {
    /// Перечисление принтеров может ждать недоступный сетевой принтер,
    /// поэтому и список, и принтер по умолчанию запрашиваются в фоне.
    fn begin_listing(&mut self, ctx: &egui::Context) {
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("pdf-stitch-print-list".to_owned())
            .spawn(move || {
                let result = devices::list_printers().map(|printers| PrinterList {
                    printers,
                    default: devices::default_printer(),
                });
                let _ = sender.send(result);
                repaint.request_repaint();
            });
        self.message = None;
        match spawned {
            Ok(_) => self.listing = Some(receiver),
            Err(error) => {
                self.listing = None;
                self.message = Some(format!("Не удалось запустить поиск принтеров: {error}"));
            }
        }
    }

    fn poll_listing(&mut self) {
        let Some(receiver) = self.listing.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.listing = None;
                self.message = Some("Поиск принтеров завершился без результата".to_owned());
                return;
            }
        };
        self.listing = None;
        match result {
            Ok(PrinterList { printers, default }) => {
                let keep_selected = self
                    .printer
                    .as_ref()
                    .is_some_and(|printer| printers.iter().any(|candidate| candidate == printer));
                self.printers = printers;
                if !keep_selected {
                    self.printer = default
                        .filter(|name| self.printers.iter().any(|candidate| candidate == name))
                        .or_else(|| self.printers.first().cloned());
                }
                self.message = if self.printers.is_empty() {
                    Some(
                        "Принтеры не найдены. Проверьте, что принтер установлен в Windows."
                            .to_owned(),
                    )
                } else {
                    None
                };
            }
            Err(error) => {
                self.printers.clear();
                self.printer = None;
                self.message = Some(error);
            }
        }
    }
}

struct PrintJob {
    receiver: Receiver<Result<(), String>>,
    printer: String,
    pages: usize,
}

pub struct App {
    pages: Vec<PageRef>,
    selection: Selection,
    preview: Preview,
    thumbs: ThumbCache,
    crop_editor: Option<CropEditor>,
    split_dialog: Option<SplitDialog>,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    status: String,
    image_dpi: f32,
    compress_images: bool,
    limit_size: bool,
    limit_mb: f32,
    scan_dialog: Option<ScanDialog>,
    scan_job: Option<ScanJob>,
    print_dialog: Option<PrintDialog>,
    print_job: Option<PrintJob>,
    /// Временная папка для отсканированных страниц и PDF для печати.
    /// Удаляется при закрытии приложения.
    temp_dir: PathBuf,
    temp_seq: u64,
    /// На Windows окно создаётся скрытым и показывается после первого кадра,
    /// чтобы не мелькало пустое чёрное окно во время инициализации wgpu.
    window_shown: bool,
}

enum Action {
    None,
    AddImages,
    AddPdf,
    AddFolder,
    Rotate,
    MoveUp,
    MoveDown,
    Remove,
    Clear,
    Save,
    SaveSelected,
    StartSplit,
    StartCrop,
    ResetCrop,
    StartScan,
    StartPrint,
    Undo,
    Redo,
    Select { index: usize, mode: SelectMode },
    SelectAll,
    SelectNone,
    Reorder { from: usize, insertion: usize },
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_paths: Vec<PathBuf>) -> Self {
        install_fonts(&cc.egui_ctx);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let temp_dir =
            std::env::temp_dir().join(format!("pdf-stitch-{}-{nanos}", std::process::id()));
        let mut app = Self {
            pages: Vec::new(),
            selection: Selection::default(),
            preview: Preview::default(),
            thumbs: ThumbCache::default(),
            crop_editor: None,
            split_dialog: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            status: "Перетащите в окно фотографии, сканы или PDF — либо добавьте их кнопками."
                .to_owned(),
            image_dpi: 150.0,
            compress_images: true,
            limit_size: false,
            limit_mb: 2.0,
            scan_dialog: None,
            scan_job: None,
            print_dialog: None,
            print_job: None,
            temp_dir,
            temp_seq: 0,
            window_shown: false,
        };
        if !initial_paths.is_empty() {
            app.add_paths(initial_paths);
            // Файлы из командной строки — исходное состояние, а не действие,
            // которое нужно отменять.
            app.undo_stack.clear();
            app.redo_stack.clear();
        }
        app
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        self.add_paths_with_dpi(paths, None);
    }

    /// Добавить страницы; `image_dpi` — явный DPI для картинок (отсканированные
    /// страницы хранят DPI драйвера, а не общий DPI из панели).
    fn add_paths_with_dpi(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        image_dpi: Option<u32>,
    ) {
        let before = self.snapshot();
        let mut added = 0usize;
        let mut duplicates = 0usize;
        let mut unsupported = 0usize;
        let mut errors: Vec<String> = Vec::new();

        for path in paths {
            if path.is_dir() {
                let mut entries: Vec<PathBuf> = std::fs::read_dir(&path)
                    .map(|read| {
                        read.flatten()
                            .map(|entry| entry.path())
                            .filter(|entry_path| entry_path.is_file())
                            .collect()
                    })
                    .unwrap_or_default();
                entries.sort();
                for entry in entries {
                    self.add_file(
                        entry,
                        image_dpi,
                        &mut added,
                        &mut duplicates,
                        &mut unsupported,
                        &mut errors,
                    );
                }
            } else if path.is_file() {
                self.add_file(
                    path,
                    image_dpi,
                    &mut added,
                    &mut duplicates,
                    &mut unsupported,
                    &mut errors,
                );
            } else {
                unsupported += 1;
            }
        }

        let mut parts = Vec::new();
        if added > 0 {
            parts.push(format!("Добавлено страниц: {added}"));
        }
        if duplicates > 0 {
            parts.push(format!("уже были в списке: {duplicates}"));
        }
        if unsupported > 0 {
            parts.push(format!("пропущено файлов: {unsupported}"));
        }
        if !errors.is_empty() {
            parts.push(format!("ошибки: {}", errors.join("; ")));
        }
        if parts.is_empty() {
            parts.push("Ничего не добавлено".to_owned());
        }
        self.status = parts.join(" · ");

        if added > 0 && self.selection.active().is_none() && !self.pages.is_empty() {
            self.selection.select_only(0);
        }
        self.record(before);
    }

    fn add_file(
        &mut self,
        path: PathBuf,
        image_dpi: Option<u32>,
        added: &mut usize,
        duplicates: &mut usize,
        unsupported: &mut usize,
        errors: &mut Vec<String>,
    ) {
        if is_image_path(&path) {
            let page = match image_dpi {
                Some(dpi) => PageRef::image(path).with_dpi(dpi),
                None => PageRef::image(path),
            };
            if self.contains_source(&page) {
                *duplicates += 1;
            } else {
                self.pages.push(page);
                *added += 1;
            }
        } else if is_pdf_path(&path) {
            match build::pdf_page_count(&path) {
                Ok(count) => {
                    for index in 0..count {
                        let page = PageRef::pdf(&path, index);
                        if self.contains_source(&page) {
                            *duplicates += 1;
                        } else {
                            self.pages.push(page);
                            *added += 1;
                        }
                    }
                }
                Err(message) => errors.push(message),
            }
        } else {
            *unsupported += 1;
        }
    }

    fn contains_source(&self, page: &PageRef) -> bool {
        self.pages
            .iter()
            .any(|existing| existing.source() == page.source())
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::None => {}
            Action::AddImages => {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Изображения", IMAGE_FILTER)
                    .pick_files()
                {
                    self.add_paths(files);
                }
            }
            Action::AddPdf => {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("PDF", &["pdf"])
                    .pick_files()
                {
                    self.add_paths(files);
                }
            }
            Action::AddFolder => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.add_paths([dir]);
                }
            }
            Action::Rotate => self.rotate_selected(),
            Action::MoveUp => self.nudge_selection(true),
            Action::MoveDown => self.nudge_selection(false),
            Action::Remove => self.remove_selected(),
            Action::Clear => self.clear_pages(),
            Action::Save => self.save(false),
            Action::SaveSelected => self.save(true),
            Action::StartSplit => self.open_split_dialog(),
            Action::Select { index, mode } => self.select(index, mode),
            Action::SelectAll => {
                let count = self.pages.len();
                self.selection.select_all(count);
            }
            Action::SelectNone => self.selection.clear(),
            Action::Reorder { from, insertion } => self.reorder(from, insertion),
            Action::StartCrop => self.open_crop_editor(ctx),
            Action::ResetCrop => self.reset_selected_crop(),
            Action::StartScan => self.open_scan_dialog(ctx),
            Action::StartPrint => self.open_print_dialog(ctx),
            Action::Undo => self.undo(),
            Action::Redo => self.redo(),
        }
    }

    fn build_options(&self) -> BuildOptions {
        BuildOptions {
            image_dpi: self.image_dpi,
            jpeg_quality: 88,
            compress_images: self.compress_images,
            output_dpi: None,
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            pages: self.pages.clone(),
            selection: self.selection.clone(),
        }
    }

    /// Запомнить состояние до изменения, если список страниц действительно
    /// изменился. Чистое выделение в историю не попадает: иначе отмена
    /// возвращала бы выбор, а не результат действия.
    fn record(&mut self, before: Snapshot) {
        if before.pages == self.pages {
            return;
        }
        self.undo_stack.push(before);
        if self.undo_stack.len() > UNDO_LIMIT {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn restore(&mut self, snapshot: Snapshot) {
        self.pages = snapshot.pages;
        self.selection = snapshot.selection;
    }

    fn undo(&mut self) {
        let Some(previous) = self.undo_stack.pop() else {
            return;
        };
        let current = self.snapshot();
        self.redo_stack.push(current);
        if self.redo_stack.len() > UNDO_LIMIT {
            self.redo_stack.remove(0);
        }
        self.restore(previous);
        self.status = "Последнее действие отменено".to_owned();
    }

    fn redo(&mut self) {
        let Some(next) = self.redo_stack.pop() else {
            return;
        };
        let current = self.snapshot();
        self.undo_stack.push(current);
        if self.undo_stack.len() > UNDO_LIMIT {
            self.undo_stack.remove(0);
        }
        self.restore(next);
        self.status = "Действие повторено".to_owned();
    }

    fn select(&mut self, index: usize, mode: SelectMode) {
        let page_count = self.pages.len();
        if index >= page_count {
            return;
        }
        match mode {
            SelectMode::Replace => self.selection.select_only(index),
            SelectMode::Toggle => self.selection.toggle(index, page_count),
            SelectMode::Range => self.selection.select_range(index, page_count),
        }
    }

    fn rotate_selected(&mut self) {
        let indices: Vec<usize> = self
            .selection
            .sorted()
            .into_iter()
            .filter(|&index| index < self.pages.len())
            .collect();
        if indices.is_empty() {
            return;
        }
        let before = self.snapshot();
        let mut rotation = 0u16;
        for &index in &indices {
            if let Some(page) = self.pages.get_mut(index) {
                page.rotate_cw();
                rotation = page.rotation;
            }
        }
        self.status = if indices.len() == 1 {
            format!(
                "Страница {} повёрнута на 90° (теперь {}°)",
                indices[0] + 1,
                rotation
            )
        } else {
            format!("Повёрнуто на 90° выбранных страниц: {}", indices.len())
        };
        self.record(before);
    }

    fn remove_selected(&mut self) {
        let indices: Vec<usize> = self
            .selection
            .sorted()
            .into_iter()
            .filter(|&index| index < self.pages.len())
            .collect();
        if indices.is_empty() {
            return;
        }
        let before = self.snapshot();
        let first = indices[0];
        for &index in indices.iter().rev() {
            self.pages.remove(index);
        }
        if self.pages.is_empty() {
            self.selection.clear();
        } else {
            self.selection.select_only(first.min(self.pages.len() - 1));
        }
        self.status = if indices.len() == 1 {
            format!("Удалена страница {}", first + 1)
        } else {
            format!("Удалено страниц: {}", indices.len())
        };
        self.record(before);
    }

    fn clear_pages(&mut self) {
        if self.pages.is_empty() {
            self.status = "Список уже пуст".to_owned();
            return;
        }
        let before = self.snapshot();
        self.pages.clear();
        self.selection.clear();
        self.status = "Список очищен".to_owned();
        self.record(before);
    }

    /// Задать кадр одной странице и записать изменение в историю.
    fn set_crop(&mut self, index: usize, crop: Option<CropRect>) {
        let before = self.snapshot();
        if let Some(page) = self.pages.get_mut(index) {
            page.crop = crop;
        }
        self.record(before);
    }

    fn reset_selected_crop(&mut self) {
        let indices = self.selection.sorted();
        if indices.is_empty() {
            return;
        }
        let before = self.snapshot();
        let mut changed = Vec::new();
        for &index in &indices {
            if let Some(page) = self.pages.get_mut(index)
                && page.crop.take().is_some()
            {
                changed.push(index);
            }
        }
        if changed.is_empty() {
            self.status = "У выбранных страниц нет кадра".to_owned();
            return;
        }
        self.status = if changed.len() == 1 {
            format!("Кадрирование страницы {} сброшено", changed[0] + 1)
        } else {
            format!("Сброшено кадрирование страниц: {}", changed.len())
        };
        self.record(before);
    }

    /// Сдвинуть выбранные страницы на одну позицию вверх или вниз.
    fn nudge_selection(&mut self, up: bool) {
        let indices = self.selection.sorted();
        if indices.is_empty() {
            return;
        }
        let insertion = if up {
            if indices[0] == 0 {
                self.status = "Выбранные страницы уже в начале списка".to_owned();
                return;
            }
            indices[0] - 1
        } else {
            let last = *indices.last().expect("список не пуст");
            if last + 1 >= self.pages.len() {
                self.status = "Выбранные страницы уже в конце списка".to_owned();
                return;
            }
            last + 2
        };
        let before = self.snapshot();
        let Some(target) = self.move_pages(&indices, insertion) else {
            return;
        };
        self.status = if indices.len() == 1 {
            format!(
                "Страница {} теперь на позиции {}",
                indices[0] + 1,
                target + 1
            )
        } else {
            format!(
                "Перемещено страниц: {} (с позиции {})",
                indices.len(),
                target + 1
            )
        };
        self.record(before);
    }

    /// Переместить указанные страницы (отсортированные индексы) в точку
    /// вставки `insertion` исходного списка. Возвращает новую позицию первой
    /// перемещённой страницы или `None`, если порядок не изменился.
    fn move_pages(&mut self, indices: &[usize], insertion: usize) -> Option<usize> {
        if indices.is_empty() {
            return None;
        }
        let len = self.pages.len();
        if indices.iter().any(|&index| index >= len) {
            return None;
        }
        let insertion = insertion.min(len);
        let first = indices[0];
        let last = *indices.last().expect("список индексов не пуст");
        // Точка вставки внутри самой группы (или сразу после неё) ничего не
        // меняет: группа уже занимает это место.
        if insertion >= first && insertion <= last + 1 {
            return None;
        }
        let before = indices.iter().filter(|&&index| index < insertion).count();
        let target = (insertion - before).min(len - indices.len());
        let old_active = self.selection.active();
        let active_rank = old_active
            .and_then(|active| indices.iter().position(|&index| index == active))
            .unwrap_or(0);

        let mut moving = Vec::with_capacity(indices.len());
        for &index in indices.iter().rev() {
            moving.push(self.pages.remove(index));
        }
        moving.reverse();
        for (offset, page) in moving.into_iter().enumerate() {
            self.pages.insert(target + offset, page);
        }
        self.selection.indices = (target..target + indices.len()).collect();
        self.selection.active = Some(target + active_rank);
        self.selection.anchor = self.selection.active;
        Some(target)
    }

    fn reorder(&mut self, from: usize, insertion: usize) {
        if from >= self.pages.len() {
            return;
        }
        let before = self.snapshot();
        // Если тянут за строку из уже выделенной группы, едет вся группа.
        // Иначе перемещается только эта строка, а выделение сводится к ней.
        let indices: Vec<usize> = if self.selection.contains(from) && self.selection.len() > 1 {
            self.selection.sorted()
        } else {
            vec![from]
        };
        let Some(target) = self.move_pages(&indices, insertion) else {
            return;
        };
        self.status = if indices.len() == 1 {
            format!(
                "Страница {} перемещена на позицию {}",
                indices[0] + 1,
                target + 1
            )
        } else {
            format!(
                "Перемещено страниц: {} (начиная с позиции {})",
                indices.len(),
                target + 1
            )
        };
        self.record(before);
    }

    /// Уникальная временная папка для одной операции (сканирование).
    fn reserve_temp_dir(&mut self, prefix: &str) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.temp_dir)
            .map_err(|error| format!("Не удалось создать временную папку: {error}"))?;
        self.temp_seq += 1;
        let dir = self.temp_dir.join(format!("{prefix}-{:04}", self.temp_seq));
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("Не удалось создать папку «{}»: {error}", dir.display()))?;
        Ok(dir)
    }

    /// Уникальный временный файл (PDF для печати).
    fn reserve_temp_file(&mut self, prefix: &str, extension: &str) -> Result<PathBuf, String> {
        std::fs::create_dir_all(&self.temp_dir)
            .map_err(|error| format!("Не удалось создать временную папку: {error}"))?;
        self.temp_seq += 1;
        Ok(self
            .temp_dir
            .join(format!("{prefix}-{:04}.{extension}", self.temp_seq)))
    }

    fn open_scan_dialog(&mut self, ctx: &egui::Context) {
        if self.scan_job.is_some() {
            self.status = "Сканирование уже идёт".to_owned();
            return;
        }
        let mut dialog = ScanDialog {
            listing: None,
            devices: Vec::new(),
            device_id: None,
            source_id: None,
            dpi: 300,
            color: ScanColor::Color,
            duplex: false,
            message: None,
            just_opened: true,
        };
        dialog.begin_listing(ctx);
        self.scan_dialog = Some(dialog);
    }

    fn begin_scan_from_dialog(&mut self, ctx: &egui::Context) {
        if self.scan_job.is_some() {
            return;
        }
        let Some(dialog) = self.scan_dialog.as_ref() else {
            return;
        };
        let Some(device) = dialog.selected_device() else {
            if let Some(dialog) = &mut self.scan_dialog {
                dialog.message = Some("Сначала выберите сканер".to_owned());
            }
            return;
        };
        let request = ScanRequest {
            device_id: device.id.clone(),
            source_id: dialog.source_id.clone(),
            dpi: dialog.dpi,
            color: dialog.color,
            duplex: dialog.duplex
                && dialog
                    .selected_source()
                    .is_some_and(ScannerSource::supports_duplex),
        };
        let out_dir = match self.reserve_temp_dir("scan") {
            Ok(dir) => dir,
            Err(error) => {
                if let Some(dialog) = &mut self.scan_dialog {
                    dialog.message = Some(error);
                }
                return;
            }
        };
        let (sender, receiver) = mpsc::channel();
        match devices::start_scan(&request, out_dir, sender) {
            Ok(control) => {
                self.scan_job = Some(ScanJob {
                    receiver,
                    control: Some(control),
                    paths: Vec::new(),
                    dpi: request.dpi,
                    progress: "Запуск сканера…".to_owned(),
                    message: None,
                });
                self.status = "Идёт сканирование…".to_owned();
                if let Some(dialog) = &mut self.scan_dialog {
                    dialog.message = None;
                }
            }
            Err(error) => {
                if let Some(dialog) = &mut self.scan_dialog {
                    dialog.message = Some(error.clone());
                }
                self.status = format!("Ошибка сканирования: {error}");
            }
        }
        ctx.request_repaint();
    }

    fn poll_scan_job(&mut self) {
        let mut events = Vec::new();
        if let Some(job) = self.scan_job.as_ref() {
            while let Ok(event) = job.receiver.try_recv() {
                events.push(event);
            }
        }
        for event in events {
            match event {
                ScanEvent::Progress(progress) => {
                    if let Some(job) = &mut self.scan_job {
                        job.progress = progress;
                    }
                }
                ScanEvent::Page(Ok(path)) => {
                    if let Some(job) = &mut self.scan_job {
                        job.paths.push(path);
                    }
                }
                ScanEvent::Page(Err(error)) => {
                    if let Some(job) = &mut self.scan_job {
                        job.message = Some(error);
                    }
                }
                ScanEvent::Done(done) => {
                    if let Some(job) = self.scan_job.take() {
                        self.finish_scan(job, done);
                    }
                    break;
                }
            }
        }
    }

    fn finish_scan(&mut self, job: ScanJob, done: ScanDone) {
        let pages = job.paths.len();
        if !job.paths.is_empty() {
            self.add_paths_with_dpi(job.paths, Some(job.dpi));
        }

        if done.cancelled {
            self.scan_dialog = None;
            self.status = if pages == 0 {
                "Сканирование остановлено".to_owned()
            } else {
                format!("Сканирование остановлено · добавлено страниц: {pages}")
            };
            return;
        }

        let error = done.error.or(job.message);
        if let Some(error) = error {
            if let Some(dialog) = &mut self.scan_dialog {
                dialog.message = Some(error.clone());
            }
            self.status = if pages == 0 {
                format!("Ошибка сканирования: {error}")
            } else {
                format!("Добавлено страниц: {pages} · ошибка сканирования: {error}")
            };
            return;
        }

        if pages == 0 {
            let error = "Сканер не вернул ни одной страницы".to_owned();
            if let Some(dialog) = &mut self.scan_dialog {
                dialog.message = Some(error.clone());
            }
            self.status = format!("Ошибка сканирования: {error}");
            return;
        }

        self.scan_dialog = None;
        self.status = format!("Отсканировано страниц: {pages}");
    }

    fn open_print_dialog(&mut self, ctx: &egui::Context) {
        let mut dialog = PrintDialog {
            listing: None,
            printers: Vec::new(),
            printer: None,
            only_selected: false,
            copies: 1,
            message: None,
            just_opened: true,
        };
        dialog.begin_listing(ctx);
        self.print_dialog = Some(dialog);
    }

    fn start_print(&mut self, ctx: &egui::Context) {
        if self.print_job.is_some() {
            return;
        }
        let Some(dialog) = self.print_dialog.as_ref() else {
            return;
        };
        let Some(printer) = dialog.printer.clone() else {
            if let Some(dialog) = &mut self.print_dialog {
                dialog.message = Some("Сначала выберите принтер".to_owned());
            }
            return;
        };
        let only_selected = dialog.only_selected && !self.selection.is_empty();
        let copies = dialog.copies;
        let pages: Vec<PageRef> = if only_selected {
            self.selection
                .sorted()
                .into_iter()
                .filter_map(|index| self.pages.get(index).cloned())
                .collect()
        } else {
            self.pages.clone()
        };
        if pages.is_empty() {
            let message = if only_selected {
                "Нечего печатать: страницы не выбраны".to_owned()
            } else {
                "Нечего печатать: список страниц пуст".to_owned()
            };
            if let Some(dialog) = &mut self.print_dialog {
                dialog.message = Some(message.clone());
            }
            self.status = message;
            return;
        }

        let temp_pdf = match self.reserve_temp_file("print", "pdf") {
            Ok(path) => path,
            Err(error) => {
                if let Some(dialog) = &mut self.print_dialog {
                    dialog.message = Some(error.clone());
                }
                self.status = format!("Ошибка печати: {error}");
                return;
            }
        };
        let options = self.build_options();
        let page_count = pages.len();
        let printer_for_thread = printer.clone();
        let pdf_for_thread = temp_pdf.clone();
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("pdf-stitch-print".to_owned())
            .spawn(move || {
                let result = devices::print_document(
                    &pages,
                    &options,
                    &printer_for_thread,
                    copies,
                    &pdf_for_thread,
                );
                let _ = std::fs::remove_file(&pdf_for_thread);
                let _ = sender.send(result);
                repaint.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.print_job = Some(PrintJob {
                    receiver,
                    printer: printer.clone(),
                    pages: page_count,
                });
                self.print_dialog = None;
                self.status = format!("Печать: {printer}…");
            }
            Err(error) => {
                let message = format!("Не удалось запустить печать: {error}");
                if let Some(dialog) = &mut self.print_dialog {
                    dialog.message = Some(message.clone());
                }
                self.status = message;
            }
        }
    }

    fn open_printer_properties(&mut self) {
        let Some(printer) = self.print_dialog.as_ref().and_then(|d| d.printer.clone()) else {
            return;
        };
        if let Err(error) = devices::open_printer_preferences(&printer) {
            if let Some(dialog) = &mut self.print_dialog {
                dialog.message = Some(error.clone());
            }
            self.status = format!("Ошибка принтера: {error}");
        }
    }

    fn poll_print_job(&mut self) {
        let Some(job) = self.print_job.as_ref() else {
            return;
        };
        let printer = job.printer.clone();
        let pages = job.pages;
        let received = job.receiver.try_recv();
        match received {
            Ok(Ok(())) => {
                self.print_job = None;
                self.status = format!("Задание отправлено на печать: {printer} · страниц: {pages}");
            }
            Ok(Err(error)) => {
                self.print_job = None;
                self.status = format!("Ошибка печати: {error}");
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.print_job = None;
                self.status = "Ошибка печати: поток печати завершился неожиданно".to_owned();
            }
        }
    }

    fn save(&mut self, only_selected: bool) {
        let pages: Vec<PageRef> = if only_selected {
            self.selection
                .sorted()
                .into_iter()
                .filter_map(|index| self.pages.get(index).cloned())
                .collect()
        } else {
            self.pages.clone()
        };
        if pages.is_empty() {
            self.status = if only_selected {
                "Нечего сохранять: страницы не выбраны".to_owned()
            } else {
                "Нечего сохранять: список страниц пуст".to_owned()
            };
            return;
        }
        let limit_bytes = if self.limit_size {
            if !self.limit_mb.is_finite() || self.limit_mb <= 0.0 {
                self.status = "Лимит размера должен быть больше нуля".to_owned();
                return;
            }
            let bytes = (f64::from(self.limit_mb) * 1_048_576.0).round();
            if bytes < 1.0 {
                self.status = "Лимит размера слишком мал".to_owned();
                return;
            }
            Some(bytes as u64)
        } else {
            None
        };

        let default_name = if only_selected {
            "выбранные.pdf"
        } else {
            "собранный.pdf"
        };
        let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .set_file_name(default_name)
            .save_file()
        else {
            return;
        };

        let options = self.build_options();
        if let Some(limit_bytes) = limit_bytes {
            match build::build_pdf_limited(&pages, &options, &path, limit_bytes) {
                Ok(report) => {
                    self.status = size_limited_status(&path, &report);
                }
                Err(error) => {
                    self.status = format!("Ошибка сохранения: {error}");
                }
            }
            return;
        }

        match build::build_pdf(&pages, &options, &path) {
            Ok(report) => {
                self.status = format!(
                    "Готово: {} · страниц: {} · {:.1} МБ",
                    path.display(),
                    report.pages,
                    report.bytes as f64 / 1_048_576.0
                );
            }
            Err(error) => {
                self.status = format!("Ошибка сохранения: {error}");
            }
        }
    }

    fn open_split_dialog(&mut self) {
        let count = self.pages.len();
        if count == 0 {
            self.status = "Нечего разбивать: список страниц пуст".to_owned();
            return;
        }
        let pages_per_file = if count <= 10 { 1 } else { 10 };
        self.split_dialog = Some(SplitDialog {
            pages_per_file,
            prefix: "часть".to_owned(),
            message: None,
            just_opened: true,
        });
    }

    fn perform_split(&mut self, pages_per_file: usize, prefix: &str) -> SplitAttempt {
        let Some(directory) = rfd::FileDialog::new()
            .set_title("Куда сохранить части")
            .pick_folder()
        else {
            return SplitAttempt::Cancelled;
        };
        let options = self.build_options();
        match build::split_pdf(&self.pages, &options, &directory, prefix, pages_per_file) {
            Ok(report) => {
                let mut status = format!(
                    "Готово: {} файлов · страниц: {} · {:.1} МБ · {}",
                    report.files.len(),
                    report.pages,
                    report.bytes as f64 / 1_048_576.0,
                    directory.display()
                );
                if self.limit_size {
                    status.push_str(" · лимит размера не применялся");
                }
                self.status = status;
                SplitAttempt::Done
            }
            Err(error) => {
                let message = error.to_string();
                self.status = format!("Ошибка разбиения: {message}");
                SplitAttempt::Failed(message)
            }
        }
    }

    fn open_crop_editor(&mut self, ctx: &egui::Context) {
        if self.selection.len() != 1 {
            self.status = "Кадрировать можно одну выбранную страницу".to_owned();
            return;
        }
        let Some(index) = self.selection.active() else {
            return;
        };
        let Some(page) = self.pages.get(index).cloned() else {
            return;
        };
        if !matches!(page.source(), PageSource::Image(_)) {
            self.status = "Кадрировать можно только страницу-изображение".to_owned();
            return;
        }
        // Редактор показывает изображение в естественной ориентации, без
        // поворота и прежнего кадра: координаты кадра — в этих долях.
        let mut base = page.clone();
        base.rotation = 0;
        base.crop = None;
        match preview::preview_page(&base) {
            Ok(image) => {
                let image_size =
                    egui::vec2(image.resolution()[0] as f32, image.resolution()[1] as f32);
                let texture = ctx.load_texture("crop-editor", image, egui::TextureOptions::LINEAR);
                self.crop_editor = Some(CropEditor {
                    index,
                    texture,
                    image_size,
                    rect: page.crop.unwrap_or(CropRect::FULL),
                    drag: None,
                    just_opened: true,
                });
            }
            Err(error) => {
                self.status = format!("Не удалось открыть изображение для кадрирования: {error}");
            }
        }
    }

    fn show_crop_editor(&mut self, ctx: &egui::Context) {
        let Some(editor) = self.crop_editor.take() else {
            return;
        };
        let CropEditor {
            index,
            texture,
            image_size,
            mut rect,
            mut drag,
            mut just_opened,
        } = editor;
        let mut apply = false;
        let mut cancel = false;

        let modal = egui::Modal::new(egui::Id::unique("crop-modal")).show(ctx, |ui| {
            ui.set_max_width(820.0);
            ui.heading(format!("Кадрирование страницы {}", index + 1));
            ui.label("Потяните рамку или её углы. Кадр применяется к изображению до его поворота.");
            ui.add_space(6.0);

            let max_size = egui::vec2(760.0, 520.0);
            let scale = (max_size.x / image_size.x.max(1.0))
                .min(max_size.y / image_size.y.max(1.0))
                .min(2.0);
            let display_size = egui::vec2(
                (image_size.x * scale).max(1.0),
                (image_size.y * scale).max(1.0),
            );
            let (canvas, response) =
                ui.allocate_exact_size(display_size, egui::Sense::click_and_drag());
            let painter = ui.painter().with_clip_rect(canvas);
            painter.image(
                texture.id(),
                canvas,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );

            let crop_rect = |rect: CropRect| -> egui::Rect {
                let (left, top, right, bottom) = rect.fractions();
                egui::Rect::from_min_max(
                    canvas.min + egui::vec2(left * canvas.width(), top * canvas.height()),
                    canvas.min + egui::vec2(right * canvas.width(), bottom * canvas.height()),
                )
            };

            if response.drag_started()
                && let Some(pos) = ui
                    .input(|input| input.pointer.press_origin())
                    .or_else(|| response.interact_pointer_pos())
            {
                let before = crop_rect(rect);
                let handles = [
                    (CropDrag::LeftTop, before.left_top()),
                    (CropDrag::RightTop, before.right_top()),
                    (CropDrag::LeftBottom, before.left_bottom()),
                    (CropDrag::RightBottom, before.right_bottom()),
                ];
                drag = handles
                    .iter()
                    .find(|(_, corner)| corner.distance(pos) <= 12.0)
                    .map(|(kind, _)| *kind)
                    .or_else(|| before.contains(pos).then_some(CropDrag::Move));
            }
            if response.dragged()
                && let Some(kind) = drag
            {
                let dx = response.drag_delta().x / canvas.width().max(1.0);
                let dy = response.drag_delta().y / canvas.height().max(1.0);
                if dx != 0.0 || dy != 0.0 {
                    let (mut left, mut top, mut right, mut bottom) = rect.fractions();
                    let min = 0.02;
                    match kind {
                        CropDrag::Move => {
                            let dx = dx.clamp(-left, 1.0 - right);
                            let dy = dy.clamp(-top, 1.0 - bottom);
                            left += dx;
                            right += dx;
                            top += dy;
                            bottom += dy;
                        }
                        CropDrag::LeftTop => {
                            left = (left + dx).clamp(0.0, right - min);
                            top = (top + dy).clamp(0.0, bottom - min);
                        }
                        CropDrag::RightTop => {
                            right = (right + dx).clamp(left + min, 1.0);
                            top = (top + dy).clamp(0.0, bottom - min);
                        }
                        CropDrag::LeftBottom => {
                            left = (left + dx).clamp(0.0, right - min);
                            bottom = (bottom + dy).clamp(top + min, 1.0);
                        }
                        CropDrag::RightBottom => {
                            right = (right + dx).clamp(left + min, 1.0);
                            bottom = (bottom + dy).clamp(top + min, 1.0);
                        }
                    }
                    rect = CropRect::from_fractions(left, top, right, bottom);
                }
            }
            if response.drag_stopped() {
                drag = None;
            }

            let crop = crop_rect(rect);
            let dim = egui::Color32::from_black_alpha(130);
            let shade = |region: egui::Rect| {
                if region.width() > 0.0 && region.height() > 0.0 {
                    painter.rect_filled(region, 0.0, dim);
                }
            };
            shade(egui::Rect::from_min_max(
                canvas.min,
                egui::pos2(canvas.max.x, crop.min.y),
            ));
            shade(egui::Rect::from_min_max(
                egui::pos2(canvas.min.x, crop.max.y),
                canvas.max,
            ));
            shade(egui::Rect::from_min_max(
                egui::pos2(canvas.min.x, crop.min.y),
                egui::pos2(crop.min.x, crop.max.y),
            ));
            shade(egui::Rect::from_min_max(
                egui::pos2(crop.max.x, crop.min.y),
                egui::pos2(canvas.max.x, crop.max.y),
            ));
            painter.rect_stroke(
                crop,
                0.0,
                egui::Stroke::new(2.0, egui::Color32::WHITE),
                egui::StrokeKind::Inside,
            );
            for corner in [
                crop.left_top(),
                crop.right_top(),
                crop.left_bottom(),
                crop.right_bottom(),
            ] {
                painter.rect_filled(
                    egui::Rect::from_center_size(corner, egui::vec2(10.0, 10.0)),
                    2.0,
                    egui::Color32::WHITE,
                );
            }
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Применить").clicked() {
                    apply = true;
                }
                if ui.button("Сбросить").clicked() {
                    rect = CropRect::FULL;
                }
                if ui.button("Отмена").clicked() {
                    cancel = true;
                }
                ui.label(
                    egui::RichText::new("Отмена или Esc — без изменений")
                        .small()
                        .weak(),
                );
            });
        });

        let close_on_backdrop = !just_opened;
        just_opened = false;
        if apply {
            if self.pages.get(index).is_some() {
                self.set_crop(index, if rect.is_full() { None } else { Some(rect) });
                self.status = if rect.is_full() {
                    format!("Кадрирование страницы {} сброшено", index + 1)
                } else {
                    format!("Страница {} кадрирована", index + 1)
                };
            }
            self.crop_editor = None;
        } else if cancel || (close_on_backdrop && modal.should_close()) {
            self.crop_editor = None;
        } else {
            self.crop_editor = Some(CropEditor {
                index,
                texture,
                image_size,
                rect,
                drag,
                just_opened,
            });
        }
    }

    fn show_split_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.split_dialog.take() else {
            return;
        };
        let SplitDialog {
            mut pages_per_file,
            mut prefix,
            mut message,
            mut just_opened,
        } = dialog;
        let total = self.pages.len();
        let page_max = total.max(1);
        let mut confirm = false;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("split-modal")).show(ctx, |ui| {
            ui.set_max_width(560.0);
            ui.heading("Разбить на файлы");
            ui.label(format!(
                "В списке {total} страниц. Каждая часть сохраняется отдельным PDF; \
                 существующие файлы не перезаписываются."
            ));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Страниц в одном файле:");
                ui.add(
                    egui::DragValue::new(&mut pages_per_file)
                        .range(1..=page_max)
                        .speed(1.0),
                );
            });
            ui.horizontal(|ui| {
                ui.label("Имя файлов:");
                ui.add(
                    egui::TextEdit::singleline(&mut prefix)
                        .desired_width(200.0)
                        .hint_text("часть"),
                );
            });
            let parts = total.div_ceil(pages_per_file.max(1));
            let width = parts.to_string().len().max(2);
            let first_name = format!("{prefix}-{:0width$}.pdf", 1, width = width);
            let last_name = format!("{prefix}-{:0width$}.pdf", parts, width = width);
            ui.label(format!(
                "Получится файлов: {parts} — от «{first_name}» до «{last_name}»."
            ));
            if let Some(message) = &message {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(200, 60, 60), message);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Выбрать папку и разбить…").clicked() {
                    confirm = true;
                }
                if ui.button("Отмена").clicked() {
                    close = true;
                }
            });
        });
        let close_on_backdrop = !just_opened;
        just_opened = false;
        if confirm {
            match self.perform_split(pages_per_file, prefix.trim()) {
                SplitAttempt::Done => {
                    self.split_dialog = None;
                    return;
                }
                SplitAttempt::Cancelled => {}
                SplitAttempt::Failed(error) => {
                    message = Some(error);
                }
            }
        } else if close || (close_on_backdrop && modal.should_close()) {
            self.split_dialog = None;
            return;
        }
        self.split_dialog = Some(SplitDialog {
            pages_per_file,
            prefix,
            message,
            just_opened,
        });
    }

    fn show_scan_dialog(&mut self, ctx: &egui::Context) {
        if let Some(dialog) = self.scan_dialog.as_mut() {
            dialog.poll_listing();
        }
        let Some(mut dialog) = self.scan_dialog.take() else {
            return;
        };
        let scanning = self.scan_job.is_some();
        let (progress, scanned_pages) = match &self.scan_job {
            Some(job) => (job.progress.clone(), job.paths.len()),
            None => (String::new(), 0),
        };
        let mut start_scan = false;
        let mut cancel_scan = false;
        let mut close = false;
        let mut refresh = false;
        let old_device = dialog.device_id.clone();
        let old_source = dialog.source_id.clone();
        let modal = egui::Modal::new(egui::Id::unique("scan-modal")).show(ctx, |ui| {
            ui.set_max_width(560.0);
            ui.heading("Сканирование");
            if scanning {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    if progress.is_empty() {
                        ui.label("Идёт сканирование…");
                    } else {
                        ui.label(&progress);
                    }
                });
                ui.label(format!("Получено страниц: {scanned_pages}"));
                ui.label("Страницы добавятся в список по окончании сканирования.");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Остановить сканирование").clicked() {
                        cancel_scan = true;
                    }
                });
            } else if dialog.listing.is_some() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Поиск сканеров в системе…");
                });
                ui.add_space(8.0);
                if ui.button("Закрыть").clicked() {
                    close = true;
                }
            } else {
                ui.label("Приложение использует установленный в Windows драйвер WIA.");
                ui.add_space(4.0);
                if let Some(message) = &dialog.message {
                    ui.colored_label(egui::Color32::from_rgb(200, 60, 60), message);
                    ui.add_space(4.0);
                }
                if dialog.devices.is_empty() {
                    ui.label("Подключите сканер и обновите список.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Найти сканеры").clicked() {
                            refresh = true;
                        }
                        if ui.button("Закрыть").clicked() {
                            close = true;
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.label("Сканер:");
                        let selected_name = dialog
                            .selected_device()
                            .map(|device| device.name.clone())
                            .unwrap_or_default();
                        egui::ComboBox::from_id_salt("scan-device")
                            .selected_text(selected_name)
                            .width(330.0)
                            .show_ui(ui, |ui| {
                                for device in &dialog.devices {
                                    ui.selectable_value(
                                        &mut dialog.device_id,
                                        Some(device.id.clone()),
                                        &device.name,
                                    );
                                }
                            });
                    });
                    let sources = dialog
                        .selected_device()
                        .map(|device| device.sources.clone())
                        .unwrap_or_default();
                    if sources.is_empty() {
                        ui.label("Источник: авто");
                    } else {
                        ui.horizontal(|ui| {
                            ui.label("Источник:");
                            let selected_label = dialog
                                .selected_source()
                                .map(|source| source.label.clone())
                                .unwrap_or_default();
                            egui::ComboBox::from_id_salt("scan-source")
                                .selected_text(selected_label)
                                .width(330.0)
                                .show_ui(ui, |ui| {
                                    for source in &sources {
                                        ui.selectable_value(
                                            &mut dialog.source_id,
                                            Some(source.id.clone()),
                                            &source.label,
                                        );
                                    }
                                });
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label("DPI:");
                        ui.add(
                            egui::DragValue::new(&mut dialog.dpi)
                                .range(50..=1200)
                                .speed(1.0)
                                .suffix(" dpi"),
                        );
                        if ui.small_button("150").clicked() {
                            dialog.dpi = 150;
                        }
                        if ui.small_button("300").clicked() {
                            dialog.dpi = 300;
                        }
                        if ui.small_button("600").clicked() {
                            dialog.dpi = 600;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Цвет:");
                        ui.radio_value(
                            &mut dialog.color,
                            ScanColor::Color,
                            ScanColor::Color.label(),
                        );
                        ui.radio_value(&mut dialog.color, ScanColor::Gray, ScanColor::Gray.label());
                    });
                    if dialog
                        .selected_source()
                        .is_some_and(ScannerSource::supports_duplex)
                    {
                        ui.checkbox(&mut dialog.duplex, "Сканировать обе стороны");
                    }
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Страницы добавятся в список по окончании сканирования. \
                             DPI скана сохраняется у страниц отдельно от общего DPI картинок.",
                        )
                        .small()
                        .weak(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let has_device = dialog.selected_device().is_some();
                        if ui
                            .add_enabled(has_device, egui::Button::new("Сканировать"))
                            .clicked()
                        {
                            start_scan = true;
                        }
                        if ui.button("Обновить список").clicked() {
                            refresh = true;
                        }
                        if ui.button("Закрыть").clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        let close_on_backdrop = !dialog.just_opened;
        dialog.just_opened = false;
        if dialog.device_id != old_device || dialog.source_id != old_source {
            dialog.normalize_selection();
        }
        self.scan_dialog = Some(dialog);
        if start_scan {
            self.begin_scan_from_dialog(ctx);
            return;
        }
        if refresh {
            if let Some(dialog) = self.scan_dialog.as_mut() {
                dialog.begin_listing(ctx);
            }
            ctx.request_repaint();
            return;
        }
        if cancel_scan
            && let Some(job) = &self.scan_job
            && let Some(control) = &job.control
        {
            control.cancel();
        }
        if close || (close_on_backdrop && !scanning && modal.should_close()) {
            self.scan_dialog = None;
        }
    }

    fn show_print_dialog(&mut self, ctx: &egui::Context) {
        if let Some(dialog) = self.print_dialog.as_mut() {
            dialog.poll_listing();
        }
        let Some(mut dialog) = self.print_dialog.take() else {
            return;
        };
        let total_pages = self.pages.len();
        let has_pages = total_pages > 0;
        let has_selection = !self.selection.is_empty();
        let selected_count = self.selection.len();
        let printing = self.print_job.is_some();
        let mut print_now = false;
        let mut close = false;
        let mut refresh = false;
        let mut properties = false;
        let modal = egui::Modal::new(egui::Id::unique("print-modal")).show(ctx, |ui| {
            ui.set_max_width(560.0);
            ui.heading("Печать");
            if dialog.listing.is_some() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Поиск принтеров в системе…");
                });
                ui.add_space(8.0);
                if ui.button("Закрыть").clicked() {
                    close = true;
                }
                return;
            }
            ui.add_space(4.0);
            ui.label(
                "Печать через установленный в Windows принтер. Используются его текущие \
                 параметры: бумага, ориентация, качество.",
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Принтер:");
                let selected = dialog.printer.clone().unwrap_or_else(|| "—".to_owned());
                egui::ComboBox::from_id_salt("print-printer")
                    .selected_text(selected)
                    .width(330.0)
                    .show_ui(ui, |ui| {
                        for printer in &dialog.printers {
                            ui.selectable_value(
                                &mut dialog.printer,
                                Some(printer.clone()),
                                printer,
                            );
                        }
                    });
            });
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        dialog.printer.is_some(),
                        egui::Button::new("Свойства принтера…"),
                    )
                    .clicked()
                {
                    properties = true;
                }
                if ui.button("Обновить список").clicked() {
                    refresh = true;
                }
            });
            ui.add_space(6.0);
            if has_selection {
                ui.checkbox(
                    &mut dialog.only_selected,
                    format!("Только выделенные страницы ({selected_count})"),
                );
            } else {
                dialog.only_selected = false;
            }
            ui.horizontal(|ui| {
                ui.label("Копий:");
                ui.add(
                    egui::DragValue::new(&mut dialog.copies)
                        .range(1..=99)
                        .speed(1.0),
                );
            });
            let print_count = if dialog.only_selected {
                selected_count
            } else {
                total_pages
            };
            ui.label(format!("К печати: {print_count} стр."));
            if let Some(message) = &dialog.message {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(200, 60, 60), message);
            }
            if printing {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Предыдущее задание ещё отправляется…");
                });
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_print = has_pages && dialog.printer.is_some() && !printing;
                if ui
                    .add_enabled(can_print, egui::Button::new("Печать"))
                    .clicked()
                {
                    print_now = true;
                }
                if ui.button("Закрыть").clicked() {
                    close = true;
                }
            });
        });
        let close_on_backdrop = !dialog.just_opened;
        dialog.just_opened = false;
        self.print_dialog = Some(dialog);
        if properties {
            self.open_printer_properties();
        }
        if refresh {
            if let Some(dialog) = self.print_dialog.as_mut() {
                dialog.begin_listing(ctx);
            }
            ctx.request_repaint();
            return;
        }
        if print_now {
            self.start_print(ctx);
            return;
        }
        if close || (close_on_backdrop && modal.should_close()) {
            self.print_dialog = None;
        }
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let key = self
            .selection
            .active()
            .and_then(|index| self.pages.get(index))
            .cloned();
        if key == self.preview.key {
            return;
        }
        self.preview = Preview {
            key: key.clone(),
            texture: None,
            error: None,
            view: ViewState::default(),
        };
        let Some(page) = key else {
            return;
        };
        match preview::preview_page(&page) {
            Ok(image) => {
                self.preview.texture =
                    Some(ctx.load_texture("page-preview", image, egui::TextureOptions::LINEAR));
            }
            Err(error) => {
                self.preview.error = Some(error);
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_paths(dropped);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Сканы и промежуточный PDF для печати живут только до закрытия окна.
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

/// Содержимое одной строки списка: миниатюра и подписи. Взаимодействие
/// (клик, перетаскивание) обрабатывает вызывающая сторона по прямоугольнику
/// строки.
fn draw_row_content(ui: &mut egui::Ui, index: usize, page: &PageRef, thumb: Thumb) {
    let (thumb_rect, thumb_response) =
        ui.allocate_exact_size(egui::vec2(THUMB_WIDTH, THUMB_HEIGHT), egui::Sense::hover());
    match thumb {
        Thumb::Ready(texture) => {
            let texture_size = texture.resolution_vec2();
            let scale =
                (THUMB_WIDTH / texture_size.x.max(1.0)).min(THUMB_HEIGHT / texture_size.y.max(1.0));
            let image_rect =
                egui::Rect::from_center_size(thumb_rect.center(), texture_size * scale);
            ui.painter().image(
                texture.id(),
                image_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        Thumb::Error(error) => {
            ui.painter()
                .rect_filled(thumb_rect, 4.0, ui.visuals().extreme_bg_color);
            ui.painter().text(
                thumb_rect.center(),
                egui::Align2::CENTER_CENTER,
                "нет превью",
                egui::FontId::proportional(12.0),
                ui.visuals().weak_text_color(),
            );
            thumb_response.on_hover_text(error);
        }
    }

    ui.add_space(6.0);
    ui.vertical(|ui| {
        ui.strong(format!("{}", index + 1));
        ui.add(egui::Label::new(page.file_name()).truncate());
        let mut meta = match page.source() {
            PageSource::Image(_) => "IMG".to_owned(),
            PageSource::Pdf { page: number, .. } => format!("PDF · стр. {}", number + 1),
        };
        if let Some(dpi) = page.dpi {
            meta.push_str(&format!(" · {dpi} dpi"));
        }
        if page.rotation != 0 {
            meta.push_str(&format!(" · {}°", page.rotation));
        }
        ui.add(egui::Label::new(egui::RichText::new(meta).small().weak()).truncate());
    });
}

/// Позиция вставки при перетаскивании: (индекс вставки до изъятия, y линии).
/// Учитываются только видимые строки, чтобы не прыгать в конец длинного списка.
fn drop_target(
    rows: &[(usize, egui::Rect)],
    pointer: egui::Pos2,
    viewport: egui::Rect,
) -> Option<(usize, f32)> {
    if rows.is_empty() || !viewport.contains(pointer) {
        return None;
    }
    let mut best: Option<(usize, f32, f32)> = None;
    for (index, rect) in rows {
        let (insertion, y, distance) = if pointer.y < rect.top() {
            (*index, rect.top(), rect.top() - pointer.y)
        } else if pointer.y > rect.bottom() {
            (*index + 1, rect.bottom(), pointer.y - rect.bottom())
        } else if pointer.y < rect.center().y {
            (*index, rect.top(), 0.0)
        } else {
            (*index + 1, rect.bottom(), 0.0)
        };
        if best.is_none_or(|(_, _, best_distance)| distance < best_distance) {
            best = Some((insertion, y, distance));
        }
    }
    best.map(|(insertion, y, _)| (insertion, y))
}

/// Подпись под курсором во время перетаскивания. Сама строка остаётся на
/// месте: так видно, откуда её берут, а линия вставки — куда положат.
fn paint_drag_ghost(ctx: &egui::Context, pointer: egui::Pos2, label: &str) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("page-drag-ghost"),
    ));
    let galley = painter.layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(14.0),
        egui::Color32::WHITE,
    );
    let rect = egui::Rect::from_min_size(
        pointer + egui::vec2(16.0, 16.0),
        galley.size() + egui::vec2(16.0, 10.0),
    );
    painter.rect_filled(
        rect,
        6.0,
        egui::Color32::from_rgba_unmultiplied(32, 32, 36, 235),
    );
    painter.galley(
        rect.min + egui::vec2(8.0, 5.0),
        galley,
        egui::Color32::WHITE,
    );
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    // В стандартный набор egui входят шрифты без полного кириллического
    // покрытия в некоторых сборках. Свой шрифт делает интерфейс одинаковым
    // на всех машинах, независимо от установленных системных шрифтов.
    fonts.font_data.insert(
        "LiberationSans".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/LiberationSans-Regular.ttf"
        ))),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "LiberationSans".to_owned());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("LiberationSans".to_owned());
    ctx.set_fonts(fonts);
}

impl eframe::App for App {
    fn ui(&mut self, root_ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root_ui.ctx().clone();
        self.handle_dropped_files(&ctx);
        self.poll_scan_job();
        self.poll_print_job();
        #[cfg(windows)]
        {
            handle_window_edges(&ctx);
            show_window_title_bar(root_ui, &ctx);
        }
        let mut action = Action::None;

        // Горячие клавиши не должны перехватывать ввод в полях и работу
        // модальных окон. Сначала проверяем более специфичное сочетание.
        if self.crop_editor.is_none()
            && self.split_dialog.is_none()
            && self.scan_dialog.is_none()
            && self.print_dialog.is_none()
            && !ctx.egui_wants_keyboard_input()
        {
            let (redo, undo, select_all) = ctx.input_mut(|input| {
                let redo = input.consume_key(
                    egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
                    egui::Key::Z,
                ) || input.consume_key(egui::Modifiers::COMMAND, egui::Key::Y);
                let undo = input.consume_key(egui::Modifiers::COMMAND, egui::Key::Z);
                let select_all = input.consume_key(egui::Modifiers::COMMAND, egui::Key::A);
                (redo, undo, select_all)
            });
            if redo {
                action = Action::Redo;
            } else if undo {
                action = Action::Undo;
            } else if select_all {
                action = Action::SelectAll;
            }
        }

        let has_pages = !self.pages.is_empty();
        let has_selection = !self.selection.is_empty();
        let single_selection = self.selection.len() == 1;
        let selected_page = self
            .selection
            .active()
            .and_then(|index| self.pages.get(index));
        let can_crop = single_selection
            && selected_page.is_some_and(|page| matches!(page.source(), PageSource::Image(_)));
        let has_crop = self.selection.sorted().into_iter().any(|index| {
            self.pages
                .get(index)
                .is_some_and(|page| page.crop.is_some())
        });

        egui::Panel::top("toolbar").show(root_ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Добавить сканы…").clicked() {
                    action = Action::AddImages;
                }
                if cfg!(windows)
                    && ui
                        .add_enabled(self.scan_job.is_none(), egui::Button::new("Сканировать…"))
                        .on_hover_text("Сканировать через сканер, установленный в Windows (WIA)")
                        .clicked()
                {
                    action = Action::StartScan;
                }
                if ui.button("Добавить PDF…").clicked() {
                    action = Action::AddPdf;
                }
                if ui.button("Добавить папку…").clicked() {
                    action = Action::AddFolder;
                }
                ui.separator();
                if ui
                    .add_enabled(!self.undo_stack.is_empty(), egui::Button::new("Отменить"))
                    .on_hover_text("Отменить последнее изменение (Ctrl+Z)")
                    .clicked()
                {
                    action = Action::Undo;
                }
                if ui
                    .add_enabled(!self.redo_stack.is_empty(), egui::Button::new("Вернуть"))
                    .on_hover_text("Повторить отменённое изменение (Ctrl+Shift+Z или Ctrl+Y)")
                    .clicked()
                {
                    action = Action::Redo;
                }
                ui.separator();
                if ui
                    .add_enabled(has_pages, egui::Button::new("Выделить все"))
                    .on_hover_text("Выделить все страницы (Ctrl+A)")
                    .clicked()
                {
                    action = Action::SelectAll;
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("Снять"))
                    .on_hover_text("Снять выделение")
                    .clicked()
                {
                    action = Action::SelectNone;
                }
                ui.separator();
                if ui
                    .add_enabled(has_pages, egui::Button::new("Очистить"))
                    .clicked()
                {
                    action = Action::Clear;
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(has_selection, egui::Button::new("Повернуть 90°"))
                    .clicked()
                {
                    action = Action::Rotate;
                }
                if ui
                    .add_enabled(can_crop, egui::Button::new("Кадрировать…"))
                    .on_disabled_hover_text(
                        "Кадрирование доступно для одной выбранной страницы-изображения",
                    )
                    .clicked()
                {
                    action = Action::StartCrop;
                }
                if ui
                    .add_enabled(has_crop, egui::Button::new("Сбросить кадр"))
                    .clicked()
                {
                    action = Action::ResetCrop;
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("Выше"))
                    .clicked()
                {
                    action = Action::MoveUp;
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("Ниже"))
                    .clicked()
                {
                    action = Action::MoveDown;
                }
                ui.separator();
                if ui
                    .add_enabled(has_selection, egui::Button::new("Удалить"))
                    .clicked()
                {
                    action = Action::Remove;
                }
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("DPI картинок:");
                ui.add(
                    egui::DragValue::new(&mut self.image_dpi)
                        .range(72.0..=600.0)
                        .speed(1.0)
                        .suffix(" dpi"),
                )
                .on_hover_text(
                    "Сколько пикселей изображения приходится на дюйм бумаги для \
                     картинок без собственного DPI. Отсканированные страницы \
                     сохраняют DPI сканера.",
                );
                ui.checkbox(&mut self.compress_images, "JPEG-сжатие картинок")
                    .on_hover_text(
                        "Для сканов это сильно уменьшает файл. Снимите флажок, \
                         если нужна потеря без потерь (файл будет больше).",
                    );
                ui.checkbox(&mut self.limit_size, "Ограничить размер")
                    .on_hover_text(
                        "Подобрать качество JPEG и разрешение картинок, чтобы \
                         итоговый PDF уложился в лимит. Применяется к «Сохранить \
                         PDF…» и «Сохранить выбранные…»; «Разбить» не ограничивает. \
                         Файл заменяется только после удачного варианта.",
                    );
                ui.add_enabled(
                    self.limit_size,
                    egui::DragValue::new(&mut self.limit_mb)
                        .range(0.1..=1000.0)
                        .speed(0.1)
                        .suffix(" МБ"),
                )
                .on_hover_text("Максимальный размер итогового PDF");
                ui.separator();
                if ui
                    .add_enabled(has_pages, egui::Button::new("Сохранить PDF…"))
                    .clicked()
                {
                    action = Action::Save;
                }
                if ui
                    .add_enabled(has_selection, egui::Button::new("Сохранить выбранные…"))
                    .clicked()
                {
                    action = Action::SaveSelected;
                }
                if cfg!(windows)
                    && ui
                        .add_enabled(
                            has_pages && self.print_job.is_none(),
                            egui::Button::new("Печать…"),
                        )
                        .on_hover_text("Напечатать страницы на принтере, установленном в Windows")
                        .clicked()
                {
                    action = Action::StartPrint;
                }
                if ui
                    .add_enabled(has_pages, egui::Button::new("Разбить…"))
                    .clicked()
                {
                    action = Action::StartSplit;
                }
            });
            ui.add_space(4.0);
        });

        // Действия из верхней панели применяем до отрисовки списка и превью.
        let top_action = std::mem::replace(&mut action, Action::None);
        self.apply(top_action, &ctx);

        let mut row_action = Action::None;
        let mut row_rects: Vec<(usize, egui::Rect)> = Vec::new();
        egui::Panel::left("pages_panel")
            .resizable(true)
            .default_size(330.0)
            .min_size(220.0)
            .show(root_ui, |ui| {
                ui.add_space(6.0);
                let selected_count = self.selection.len();
                let heading = if selected_count > 1 {
                    format!("Страницы ({}) · выбрано {selected_count}", self.pages.len())
                } else {
                    format!("Страницы ({})", self.pages.len())
                };
                ui.heading(heading);
                if self.pages.len() > 1 {
                    ui.label(
                        egui::RichText::new(
                            "Ctrl/⌘+клик — несколько страниц, Shift+клик — диапазон",
                        )
                        .small()
                        .weak(),
                    );
                }
                ui.separator();
                if self.pages.is_empty() {
                    ui.colored_label(
                        egui::Color32::GRAY,
                        "Пока пусто. Добавьте файлы или перетащите их в окно.",
                    );
                    return;
                }

                let scroll_output = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, ROW_HEIGHT, self.pages.len(), |ui, row_range| {
                        for index in row_range {
                            let page = self.pages[index].clone();
                            let selected = self.selection.contains(index);
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), ROW_HEIGHT),
                                egui::Sense::hover(),
                            );
                            let response = ui
                                .interact(
                                    rect,
                                    egui::Id::unique(("page-row", index)),
                                    egui::Sense::click_and_drag(),
                                )
                                .on_hover_text(source_tooltip(&page));
                            response.dnd_set_drag_payload(index);
                            if response.clicked() {
                                // Берём модификаторы из события отпускания
                                // кнопки: к концу кадра Ctrl/Shift уже могут
                                // быть отпущены, и input.modifiers их не сохранит.
                                let modifiers = ui.input(|input| {
                                    input
                                        .events
                                        .iter()
                                        .rev()
                                        .find_map(|event| match event {
                                            egui::Event::PointerButton {
                                                button: egui::PointerButton::Primary,
                                                pressed: false,
                                                modifiers,
                                                ..
                                            } => Some(*modifiers),
                                            _ => None,
                                        })
                                        .unwrap_or(input.modifiers)
                                });
                                let mode = if modifiers.shift {
                                    SelectMode::Range
                                } else if modifiers.command {
                                    SelectMode::Toggle
                                } else {
                                    SelectMode::Replace
                                };
                                row_action = Action::Select { index, mode };
                            } else if response.drag_started() && !selected {
                                row_action = Action::Select {
                                    index,
                                    mode: SelectMode::Replace,
                                };
                            }

                            let fill = if selected {
                                ui.visuals().selection.bg_fill
                            } else if response.hovered() {
                                ui.visuals().widgets.hovered.bg_fill
                            } else {
                                egui::Color32::TRANSPARENT
                            };
                            ui.painter()
                                .rect_filled(rect.shrink2(egui::vec2(2.0, 2.0)), 6.0, fill);

                            let thumb = self.thumbs.get(&ctx, &page);
                            let mut content = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(rect.shrink2(egui::vec2(6.0, 4.0)))
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            draw_row_content(&mut content, index, &page, thumb);
                            row_rects.push((index, rect));
                        }
                    });

                // Куда встанет страница, если её отпустить сейчас: строка
                // задаёт позицию вставки, а не только соседнюю страницу.
                let mut marker: Option<f32> = None;
                let drag_payload = egui::DragAndDrop::payload::<usize>(&ctx);
                if let (Some(payload), Some(pointer)) = (drag_payload, ctx.pointer_interact_pos()) {
                    if let Some((insertion, y)) =
                        drop_target(&row_rects, pointer, scroll_output.inner_rect)
                    {
                        marker = Some(y);
                        if ctx.input(|input| input.pointer.any_released())
                            && let Some(from) = egui::DragAndDrop::take_payload::<usize>(&ctx)
                        {
                            row_action = Action::Reorder {
                                from: *from,
                                insertion,
                            };
                        }
                    }
                    let label = if self.selection.len() > 1 && self.selection.contains(*payload) {
                        format!("Страниц: {}", self.selection.len())
                    } else {
                        format!("Страница {}", *payload + 1)
                    };
                    paint_drag_ghost(&ctx, pointer, &label);
                }
                if let Some(y) = marker {
                    let painter = ui.painter().with_clip_rect(scroll_output.inner_rect);
                    painter.line_segment(
                        [
                            egui::pos2(scroll_output.inner_rect.left() + 4.0, y),
                            egui::pos2(scroll_output.inner_rect.right() - 4.0, y),
                        ],
                        egui::Stroke::new(3.0, ui.visuals().selection.stroke.color),
                    );
                }
            });

        self.apply(row_action, &ctx);
        self.refresh_preview(&ctx);

        egui::Panel::bottom("status_panel").show(root_ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(&self.status);
            });
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(root_ui, |ui| {
            if self.pages.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    ui.heading("PDF Stitch");
                    ui.add_space(8.0);
                    ui.label("Просмотр и сборка PDF из сканов, фотографий и готовых документов.");
                    ui.add_space(16.0);
                    if cfg!(windows) {
                        ui.label(
                            "1. Перетащите файлы в окно, нажмите «Добавить…» или «Сканировать…».",
                        );
                    } else {
                        ui.label("1. Перетащите файлы в окно или нажмите «Добавить…».");
                    }
                    ui.label("2. Выберите страницу слева — она появится здесь.");
                    ui.label("3. Перетащите страницы в списке, чтобы изменить порядок, и поверните нужные.");
                    ui.label("4. Нажмите «Сохранить PDF…».");
                    ui.add_space(24.0);
                    ui.colored_label(
                        egui::Color32::GRAY,
                        "Всё происходит локально. Файлы никуда не отправляются.",
                    );
                });
                return;
            }

            let Some(index) = self.selection.active() else {
                ui.centered_and_justified(|ui| {
                    ui.label("Выберите страницу слева.");
                });
                return;
            };
            let Some(page) = self.pages.get(index).cloned() else {
                ui.centered_and_justified(|ui| {
                    ui.label("Страница не найдена.");
                });
                return;
            };

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading(format!("Страница {} из {}", index + 1, self.pages.len()));
                ui.label(format!("· {}", page.file_name()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut zoom_factor = 1.0f32;
                    let mut mode = None;
                    let enabled = self.preview.texture.is_some();
                    ui.add_enabled_ui(enabled, |ui| {
                        if ui
                            .button("+")
                            .on_hover_text("Увеличить (Ctrl + колесо мыши)")
                            .clicked()
                        {
                            zoom_factor = 1.25;
                        }
                        let percent =
                            zoom_percent(self.preview.view.scale, self.preview.view.fit_scale);
                        ui.label(format!("{percent:.0}%"));
                        if ui
                            .button("−")
                            .on_hover_text("Уменьшить (Ctrl + колесо мыши)")
                            .clicked()
                        {
                            zoom_factor = 0.8;
                        }
                        if ui
                            .selectable_label(self.preview.view.mode == FitMode::Width, "По ширине")
                            .clicked()
                        {
                            mode = Some(FitMode::Width);
                        }
                        if ui
                            .selectable_label(self.preview.view.mode == FitMode::Page, "Вписать")
                            .clicked()
                        {
                            mode = Some(FitMode::Page);
                        }
                    });
                    if let Some(mode) = mode {
                        self.preview.view.mode = mode;
                        self.preview.view.pan = egui::Vec2::ZERO;
                        self.preview.view.align_top = mode == FitMode::Width;
                    }
                    if zoom_factor != 1.0 {
                        let view = &mut self.preview.view;
                        view.scale = (view.scale.max(MIN_PREVIEW_SCALE) * zoom_factor)
                            .clamp(MIN_PREVIEW_SCALE, MAX_PREVIEW_SCALE);
                        view.mode = FitMode::Manual;
                    }
                });
            });
            ui.separator();

            if let Some(error) = &self.preview.error {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(200, 60, 60),
                        format!("Не удалось показать страницу:\n{error}"),
                    );
                });
            } else if let Some(texture) = self.preview.texture.clone() {
                let available = ui.available_size();
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(available.x.max(1.0), available.y.max(1.0)),
                    egui::Sense::click_and_drag(),
                );
                let texture_size = texture.resolution_vec2();
                let view = &mut self.preview.view;

                let fit_page_scale = (rect.width() / texture_size.x.max(1.0))
                    .min(rect.height() / texture_size.y.max(1.0));
                let mut scale = match view.mode {
                    FitMode::Page => fit_page_scale,
                    FitMode::Width => rect.width() / texture_size.x.max(1.0),
                    FitMode::Manual => view.scale,
                };
                scale = scale.clamp(MIN_PREVIEW_SCALE, MAX_PREVIEW_SCALE);

                if response.hovered() {
                    let zoom_delta = ui.input(|input| input.zoom_delta());
                    if zoom_delta != 1.0 {
                        let new_scale = (scale * zoom_delta)
                            .clamp(MIN_PREVIEW_SCALE, MAX_PREVIEW_SCALE);
                        if let Some(pointer) = response.hover_pos() {
                            // Масштабируем вокруг точки под курсором, а не
                            // вокруг центра окна.
                            view.pan = zoom_to_cursor(rect, view.pan, pointer, scale, new_scale);
                        }
                        view.mode = FitMode::Manual;
                        scale = new_scale;
                    } else {
                        // smooth_scroll_delta описывает, куда двигать
                        // содержимое: вниз/вправо — положительные значения.
                        view.pan += ui.input(|input| input.smooth_scroll_delta);
                    }
                }
                if response.dragged() {
                    // Панорамирование не меняет масштаб: режим «вписать» или
                    // «по ширине» остаётся выбранным и пересчитывается при
                    // изменении размера окна.
                    view.pan += response.drag_delta();
                }
                let max_pan = egui::vec2(
                    ((texture_size.x * scale - rect.width()) / 2.0).max(0.0),
                    ((texture_size.y * scale - rect.height()) / 2.0).max(0.0),
                );
                view.pan.x = view.pan.x.clamp(-max_pan.x, max_pan.x);
                view.pan.y = view.pan.y.clamp(-max_pan.y, max_pan.y);
                if view.align_top {
                    // Центр изображения ниже центра окна — тогда видно
                    // начало страницы.
                    view.pan.y = max_pan.y;
                    view.align_top = false;
                }
                if view.mode == FitMode::Page {
                    view.pan = egui::Vec2::ZERO;
                }
                let scale_changed = (view.scale - scale).abs() > 0.0001
                    || (view.fit_scale - fit_page_scale).abs() > 0.0001;
                view.scale = scale;
                view.fit_scale = fit_page_scale;
                if scale_changed {
                    // Процент в заголовке рисуется до расчёта «вписать»,
                    // поэтому после смены масштаба нужен ещё один кадр.
                    ui.ctx().request_repaint();
                }

                let image_rect =
                    egui::Rect::from_center_size(rect.center() + view.pan, texture_size * scale);
                let painter = ui.painter().with_clip_rect(rect);
                painter.rect_filled(rect, 0.0, egui::Color32::from_gray(28));
                painter.image(
                    texture.id(),
                    image_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
                let cursor = if response.dragged() {
                    egui::CursorIcon::Grabbing
                } else {
                    egui::CursorIcon::Grab
                };
                response.on_hover_cursor(cursor);
            } else {
                ui.centered_and_justified(|ui| {
                    ui.spinner();
                });
            }
        });
        self.show_crop_editor(&ctx);
        self.show_split_dialog(&ctx);
        self.show_scan_dialog(&ctx);
        self.show_print_dialog(&ctx);
        if !self.window_shown {
            self.window_shown = true;
            #[cfg(windows)]
            {
                // Первый кадр уже нарисован в скрытом окне — показываем его
                // целиком, без чёрной вспышки.
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        if self.scan_job.is_some() || self.print_job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

/// На Windows окно рисует собственный заголовок вместо системного.
///
/// Размеры и края окна обрабатываются вручную: `with_decorations(false)`
/// убирает системную рамку, включая полосы изменения размера.
#[cfg(windows)]
fn handle_window_edges(ctx: &egui::Context) {
    let Some(pos) = ctx.pointer_latest_pos() else {
        return;
    };
    let Some((direction, cursor)) = window_resize_direction(ctx, pos) else {
        return;
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|input| input.pointer.button_pressed(egui::PointerButton::Primary)) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
}

/// Направление изменения размера, если указатель у края окна.
#[cfg(windows)]
fn window_resize_direction(
    ctx: &egui::Context,
    pos: egui::Pos2,
) -> Option<(egui::ResizeDirection, egui::CursorIcon)> {
    use egui::{CursorIcon, ResizeDirection};

    let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
    if maximized {
        return None;
    }
    let screen = ctx.content_rect();
    if !screen.contains(pos) {
        return None;
    }
    let edge = 5.0;
    let left = pos.x <= screen.left() + edge;
    let right = pos.x >= screen.right() - edge;
    let top = pos.y <= screen.top() + edge;
    let bottom = pos.y >= screen.bottom() - edge;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe)),
        (_, true, true, _) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw)),
        (true, _, _, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe)),
        (true, _, _, _) => Some((ResizeDirection::West, CursorIcon::ResizeHorizontal)),
        (_, true, _, _) => Some((ResizeDirection::East, CursorIcon::ResizeHorizontal)),
        (_, _, true, _) => Some((ResizeDirection::North, CursorIcon::ResizeVertical)),
        (_, _, _, true) => Some((ResizeDirection::South, CursorIcon::ResizeVertical)),
        _ => None,
    }
}

/// Собственная строка заголовка окна: перетаскивание, двойной клик и кнопки
/// свернуть/развернуть/закрыть. Рисуется в клиентской области, поэтому видна
/// и там, где система не отрисовывает системный заголовок.
#[cfg(windows)]
fn show_window_title_bar(root_ui: &mut egui::Ui, ctx: &egui::Context) {
    const TITLE_BAR_HEIGHT: f32 = 32.0;

    egui::Panel::top("window_title_bar")
        .resizable(false)
        .exact_size(TITLE_BAR_HEIGHT)
        .frame(egui::Frame::NONE.fill(root_ui.visuals().panel_fill))
        .show(root_ui, |ui| {
            let rect = ui.max_rect();
            let response = ui.interact(
                rect,
                egui::Id::unique("window-title-bar"),
                egui::Sense::click_and_drag(),
            );
            let pressed_in_edge = ui
                .input(|input| input.pointer.press_origin())
                .is_some_and(|pos| window_resize_direction(ctx, pos).is_some());
            if response.drag_started_by(egui::PointerButton::Primary) && !pressed_in_edge {
                ui.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if response.double_clicked() {
                let maximized = ui.input(|input| input.viewport().maximized.unwrap_or(false));
                ui.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }

            ui.painter().text(
                egui::pos2(rect.left() + 12.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "PDF Stitch",
                egui::FontId::proportional(14.0),
                ui.visuals().text_color(),
            );

            let maximized = ui.input(|input| input.viewport().maximized.unwrap_or(false));
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(rect.shrink2(egui::vec2(8.0, 5.0)))
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
                |ui| {
                    if window_control_button(ui, "×", "Закрыть").clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    let tooltip = if maximized {
                        "Восстановить"
                    } else {
                        "Развернуть"
                    };
                    if window_control_button(ui, "□", tooltip).clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    }
                    if window_control_button(ui, "—", "Свернуть").clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    }
                },
            );

            ui.painter().line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                egui::Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
            );
        });
}

#[cfg(windows)]
fn window_control_button(ui: &mut egui::Ui, glyph: &str, tooltip: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(glyph).size(16.0)).min_size(egui::vec2(32.0, 22.0)),
    )
    .on_hover_text(tooltip)
}

/// Масштаб в процентах от режима «вписать»: «вписать» — 100 %.
fn zoom_percent(scale: f32, fit_scale: f32) -> f32 {
    scale / fit_scale.max(MIN_PREVIEW_SCALE) * 100.0
}

/// Новый сдвиг превью при масштабировании вокруг курсора: точка страницы,
/// бывшая под курсором, остаётся под ним.
fn zoom_to_cursor(
    rect: egui::Rect,
    pan: egui::Vec2,
    pointer: egui::Pos2,
    old_scale: f32,
    new_scale: f32,
) -> egui::Vec2 {
    let center = rect.center() + pan;
    let page_point = (pointer - center) / old_scale;
    pointer - page_point * new_scale - rect.center()
}

fn source_tooltip(page: &PageRef) -> String {
    match page.source() {
        PageSource::Image(path) => {
            let dpi = page
                .dpi
                .map(|dpi| format!("\nDPI страницы: {dpi}"))
                .unwrap_or_default();
            format!("{}\nОдна страница-изображение{dpi}", path.display())
        }
        PageSource::Pdf { path, page } => {
            format!("{}\nСтраница {} готового PDF", path.display(), page + 1)
        }
    }
}

/// Строка состояния после сохранения с лимитом размера.
fn size_limited_status(path: &Path, report: &build::SizeLimitedReport) -> String {
    let mut parts = vec![
        format!("Готово: {}", path.display()),
        format!("страниц: {}", report.pages),
        format!(
            "{} МБ / лимит {} МБ",
            format_mb(report.bytes as f64 / 1_048_576.0),
            format_mb(report.limit_bytes as f64 / 1_048_576.0)
        ),
    ];
    if !report.has_images {
        parts.push("PDF-страницы не пережимаются".to_owned());
    } else if let Some(quality) = report.jpeg_quality {
        parts.push(format!(
            "JPEG q={quality} · до {} DPI",
            format_dpi(report.output_dpi.unwrap_or(0.0))
        ));
    } else {
        parts.push(format!(
            "без JPEG · до {} DPI",
            format_dpi(report.output_dpi.unwrap_or(0.0))
        ));
    }
    parts.join(" · ")
}

/// Мегабайты с двумя знаками, но без лишнего нуля: `2.0`, `1.84`.
fn format_mb(value: f64) -> String {
    let mut text = format!("{value:.2}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.push('0');
    }
    text
}

/// DPI без дробной части, если она не нужна.
fn format_dpi(dpi: f32) -> String {
    if (dpi - dpi.round()).abs() < 0.05 {
        format!("{dpi:.0}")
    } else {
        format!("{dpi:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(count: usize) -> App {
        App {
            pages: (0..count)
                .map(|index| PageRef::image(format!("page-{index}.png")))
                .collect(),
            selection: Selection::default(),
            preview: Preview::default(),
            thumbs: ThumbCache::default(),
            crop_editor: None,
            split_dialog: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            status: String::new(),
            image_dpi: 150.0,
            compress_images: true,
            limit_size: false,
            limit_mb: 2.0,
            scan_dialog: None,
            scan_job: None,
            print_dialog: None,
            print_job: None,
            temp_dir: std::env::temp_dir().join(format!(
                "pdf-stitch-app-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or(0)
            )),
            temp_seq: 0,
            window_shown: false,
        }
    }

    fn page_names(app: &App) -> Vec<String> {
        app.pages.iter().map(PageRef::file_name).collect()
    }

    #[test]
    fn selection_toggle_range_and_select_all() {
        let mut selection = Selection::default();
        selection.select_only(2);
        assert_eq!(selection.sorted(), vec![2]);
        assert_eq!(selection.active(), Some(2));

        selection.toggle(4, 6);
        assert_eq!(selection.sorted(), vec![2, 4]);
        assert_eq!(selection.active(), Some(4));
        assert_eq!(selection.anchor, Some(4));

        selection.select_range(5, 6);
        assert_eq!(selection.sorted(), vec![4, 5]);
        assert_eq!(selection.active(), Some(5));

        selection.toggle(4, 6);
        assert_eq!(selection.sorted(), vec![5]);
        assert_eq!(selection.active(), Some(5));

        selection.select_all(3);
        assert_eq!(selection.sorted(), vec![0, 1, 2]);
        assert_eq!(selection.active(), Some(0));

        selection.clear();
        assert!(selection.is_empty());
        assert_eq!(selection.active(), None);
    }

    #[test]
    fn move_pages_moves_group_and_tracks_active() {
        let mut app = test_app(5);
        app.selection.select_only(1);
        app.selection.toggle(3, 5);
        assert_eq!(app.selection.sorted(), vec![1, 3]);

        assert_eq!(app.move_pages(&[1, 3], 0), Some(0));
        assert_eq!(
            page_names(&app),
            vec![
                "page-1.png",
                "page-3.png",
                "page-0.png",
                "page-2.png",
                "page-4.png"
            ]
        );
        assert_eq!(app.selection.sorted(), vec![0, 1]);
        // Активной была страница 3 — она стала второй в группе.
        assert_eq!(app.selection.active(), Some(1));

        // Бросок внутрь группы и сразу после неё ничего не меняет.
        assert_eq!(app.move_pages(&[0, 1], 1), None);
        assert_eq!(app.move_pages(&[0, 1], 2), None);
        assert_eq!(page_names(&app)[0], "page-1.png");
    }

    #[test]
    fn undo_redo_restores_pages_and_selection() {
        let mut app = test_app(3);
        app.selection.select_only(1);
        app.rotate_selected();
        assert_eq!(app.pages[1].rotation, 90);
        assert_eq!(app.undo_stack.len(), 1);

        // Смена выделения — не действие для истории.
        app.selection.select_only(2);
        assert_eq!(app.undo_stack.len(), 1);

        app.undo();
        assert_eq!(app.pages[1].rotation, 0);
        assert_eq!(app.selection.active(), Some(1));
        assert_eq!(app.redo_stack.len(), 1);

        app.redo();
        assert_eq!(app.pages[1].rotation, 90);
        // В снимке перед отменой была выделена страница 2.
        assert_eq!(app.selection.active(), Some(2));
    }

    #[test]
    fn remove_group_selects_neighbor_and_undo_restores_group() {
        let mut app = test_app(5);
        app.selection.select_only(1);
        app.selection.toggle(3, 5);
        app.remove_selected();
        assert_eq!(
            page_names(&app),
            vec!["page-0.png", "page-2.png", "page-4.png"]
        );
        // Следующая страница после удалённой группы.
        assert_eq!(app.selection.active(), Some(1));
        assert_eq!(app.selection.sorted(), vec![1]);

        app.undo();
        assert_eq!(
            page_names(&app),
            vec![
                "page-0.png",
                "page-1.png",
                "page-2.png",
                "page-3.png",
                "page-4.png"
            ]
        );
        assert_eq!(app.selection.sorted(), vec![1, 3]);
        assert_eq!(app.selection.active(), Some(3));
    }

    fn temp_png(name: &str) -> PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pdf-stitch-app-{name}-{}-{nanos}.png",
            std::process::id()
        ));
        std::fs::write(&path, b"not an image").unwrap();
        path
    }

    #[test]
    fn nudge_selection_moves_single_group_and_noncontiguous() {
        let mut app = test_app(5);
        app.selection.select_only(2);
        app.nudge_selection(true);
        assert_eq!(
            page_names(&app),
            vec![
                "page-0.png",
                "page-2.png",
                "page-1.png",
                "page-3.png",
                "page-4.png"
            ]
        );
        assert_eq!(app.selection.active(), Some(1));

        // Края списка: сдвиг невозможен, порядок не меняется.
        app.selection.select_only(0);
        let at_top = page_names(&app);
        app.nudge_selection(true);
        assert_eq!(page_names(&app), at_top);
        app.selection.select_only(4);
        app.nudge_selection(false);
        assert_eq!(page_names(&app), at_top);

        // Смежная группа.
        let mut app = test_app(5);
        app.selection.select_only(1);
        app.selection.toggle(2, 5);
        app.selection.toggle(3, 5);
        app.nudge_selection(true);
        assert_eq!(
            page_names(&app),
            vec![
                "page-1.png",
                "page-2.png",
                "page-3.png",
                "page-0.png",
                "page-4.png"
            ]
        );
        assert_eq!(app.selection.sorted(), vec![0, 1, 2]);

        // Несмежное выделение сдвигается как блок и становится непрерывным.
        let mut app = test_app(5);
        app.selection.select_only(1);
        app.selection.toggle(3, 5);
        app.nudge_selection(true);
        assert_eq!(
            page_names(&app),
            vec![
                "page-1.png",
                "page-3.png",
                "page-0.png",
                "page-2.png",
                "page-4.png"
            ]
        );
        assert_eq!(app.selection.sorted(), vec![0, 1]);
    }

    #[test]
    fn nudge_selection_down_moves_group_one_step() {
        let mut app = test_app(5);
        app.selection.select_only(1);
        app.selection.toggle(2, 5);
        app.nudge_selection(false);
        assert_eq!(
            page_names(&app),
            vec![
                "page-0.png",
                "page-3.png",
                "page-1.png",
                "page-2.png",
                "page-4.png"
            ]
        );
        assert_eq!(app.selection.active(), Some(3));
    }

    #[test]
    fn size_limit_formatting_is_readable() {
        assert_eq!(format_mb(1.84), "1.84");
        assert_eq!(format_mb(2.0), "2.0");
        assert_eq!(format_mb(2.5), "2.5");
        assert_eq!(format_mb(100.0), "100.0");
        assert_eq!(format_dpi(120.0), "120");
        assert_eq!(format_dpi(120.5), "120.5");
    }

    #[test]
    fn size_limited_status_shows_size_limit_and_parameters() {
        let report = build::SizeLimitedReport {
            pages: 3,
            bytes: 1_929_380,
            limit_bytes: 2 * 1_048_576,
            attempts: 4,
            has_images: true,
            output_dpi: Some(120.0),
            jpeg_quality: Some(60),
            compress_images: true,
        };
        assert_eq!(
            size_limited_status(Path::new("out.pdf"), &report),
            "Готово: out.pdf · страниц: 3 · 1.84 МБ / лимит 2.0 МБ · JPEG q=60 · до 120 DPI"
        );

        let no_images = build::SizeLimitedReport {
            pages: 1,
            bytes: 100_000,
            limit_bytes: 2 * 1_048_576,
            attempts: 1,
            has_images: false,
            output_dpi: None,
            jpeg_quality: None,
            compress_images: true,
        };
        assert!(
            size_limited_status(Path::new("pdf.pdf"), &no_images)
                .contains("PDF-страницы не пережимаются")
        );
    }

    #[test]
    fn scanned_pages_keep_their_dpi_and_selection() {
        let path = temp_png("scan-dpi");
        let mut app = test_app(0);
        app.add_paths_with_dpi([path.clone()], Some(300));
        assert_eq!(app.pages.len(), 1);
        assert_eq!(app.pages[0].dpi, Some(300));
        assert_eq!(app.selection.active(), Some(0));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn undo_redo_covers_add_and_clear() {
        let new_path = temp_png("add");
        let mut app = test_app(2);
        app.selection.select_only(1);

        app.add_paths([new_path.clone()]);
        assert_eq!(app.selection.active(), Some(1));
        assert_eq!(page_names(&app).len(), 3);
        assert_eq!(app.undo_stack.len(), 1);

        app.undo();
        assert_eq!(page_names(&app).len(), 2);
        assert_eq!(app.selection.active(), Some(1));
        app.redo();
        assert_eq!(page_names(&app).len(), 3);
        assert_eq!(app.selection.active(), Some(1));

        app.clear_pages();
        assert!(app.pages.is_empty());
        assert!(app.selection.is_empty());
        app.undo();
        assert_eq!(page_names(&app).len(), 3);
        assert_eq!(app.selection.sorted(), vec![1]);
        app.redo();
        assert!(app.pages.is_empty());

        let _ = std::fs::remove_file(new_path);
    }

    #[test]
    fn undo_redo_restores_reorder() {
        let mut app = test_app(4);
        app.selection.select_only(2);
        app.reorder(2, 0);
        assert_eq!(
            page_names(&app),
            vec!["page-2.png", "page-0.png", "page-1.png", "page-3.png"]
        );
        assert_eq!(app.selection.active(), Some(0));

        app.undo();
        assert_eq!(
            page_names(&app),
            vec!["page-0.png", "page-1.png", "page-2.png", "page-3.png"]
        );
        assert_eq!(app.selection.active(), Some(2));

        app.redo();
        assert_eq!(page_names(&app)[0], "page-2.png");
        assert_eq!(app.selection.active(), Some(0));
    }

    #[test]
    fn undo_redo_covers_crop_apply_and_reset() {
        let mut app = test_app(3);
        app.selection.select_only(1);
        let crop = CropRect::from_fractions(0.1, 0.1, 0.9, 0.9);

        app.set_crop(1, Some(crop));
        assert_eq!(app.pages[1].crop, Some(crop));
        app.undo();
        assert_eq!(app.pages[1].crop, None);
        app.redo();
        assert_eq!(app.pages[1].crop, Some(crop));

        app.reset_selected_crop();
        assert_eq!(app.pages[1].crop, None);
        app.undo();
        assert_eq!(app.pages[1].crop, Some(crop));
        app.redo();
        assert_eq!(app.pages[1].crop, None);
    }

    #[test]
    fn drop_target_inserts_before_or_after_rows() {
        let row = |top: f32, bottom: f32, index: usize| {
            (
                index,
                egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(100.0, bottom)),
            )
        };
        let rows = [row(0.0, 100.0, 0), row(100.0, 200.0, 1)];
        let viewport = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 300.0));
        let insertion =
            |y: f32| drop_target(&rows, egui::pos2(50.0, y), viewport).map(|(index, _)| index);

        assert_eq!(insertion(10.0), Some(0));
        assert_eq!(insertion(60.0), Some(1));
        assert_eq!(insertion(120.0), Some(1));
        assert_eq!(insertion(180.0), Some(2));
        // Ниже последней видимой строки, но внутри области прокрутки.
        assert_eq!(insertion(250.0), Some(2));
        // Вне области прокрутки и без строк — цели нет.
        assert_eq!(insertion(350.0), None);
        assert_eq!(drop_target(&[], egui::pos2(50.0, 10.0), viewport), None);
    }

    #[test]
    fn zoom_anchor_keeps_point_and_percent_is_relative_to_fit() {
        let rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 600.0));
        let pan = egui::vec2(30.0, -20.0);
        let pointer = egui::pos2(500.0, 300.0);
        let old_scale = 0.5;
        let new_scale = 1.0;
        let new_pan = zoom_to_cursor(rect, pan, pointer, old_scale, new_scale);
        let center_before = rect.center() + pan;
        let center_after = rect.center() + new_pan;
        let point_before = (pointer - center_before) / old_scale;
        let point_after = (pointer - center_after) / new_scale;
        assert!((point_before.x - point_after.x).abs() < 1e-4);
        assert!((point_before.y - point_after.y).abs() < 1e-4);

        assert!((zoom_percent(0.5, 0.5) - 100.0).abs() < 0.01);
        assert!((zoom_percent(1.0, 0.5) - 200.0).abs() < 0.01);
        // Нулевой fit-масштаб не даёт деления на ноль.
        assert!(zoom_percent(0.5, 0.0).is_finite());
    }
}
