//! Окно приложения: список страниц слева, превью по центру, действия сверху.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

use pdf_stitch::build::{self, BuildOptions};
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

pub struct App {
    pages: Vec<PageRef>,
    selected: Option<usize>,
    preview: Preview,
    thumbs: ThumbCache,
    crop_editor: Option<CropEditor>,
    status: String,
    image_dpi: f32,
    compress_images: bool,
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
    Select(usize),
    Reorder { from: usize, insertion: usize },
    StartCrop,
    ResetCrop,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_paths: Vec<PathBuf>) -> Self {
        install_fonts(&cc.egui_ctx);
        let mut app = Self {
            pages: Vec::new(),
            selected: None,
            preview: Preview::default(),
            thumbs: ThumbCache::default(),
            crop_editor: None,
            status: "Перетащите в окно фотографии, сканы или PDF — либо добавьте их кнопками."
                .to_owned(),
            image_dpi: 150.0,
            compress_images: true,
        };
        if !initial_paths.is_empty() {
            app.add_paths(initial_paths);
        }
        app
    }

    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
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
                        &mut added,
                        &mut duplicates,
                        &mut unsupported,
                        &mut errors,
                    );
                }
            } else if path.is_file() {
                self.add_file(
                    path,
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

        if added > 0 && self.selected.is_none() && !self.pages.is_empty() {
            self.selected = Some(0);
        }
    }

    fn add_file(
        &mut self,
        path: PathBuf,
        added: &mut usize,
        duplicates: &mut usize,
        unsupported: &mut usize,
        errors: &mut Vec<String>,
    ) {
        if is_image_path(&path) {
            let page = PageRef::image(path);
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
            Action::Rotate => {
                if let Some(index) = self.selected
                    && let Some(page) = self.pages.get_mut(index)
                {
                    page.rotate_cw();
                    self.status = format!(
                        "Страница {} повёрнута на 90° (теперь {}°)",
                        index + 1,
                        page.rotation
                    );
                }
            }
            Action::MoveUp => {
                if let Some(index) = self.selected
                    && index > 0
                {
                    self.pages.swap(index, index - 1);
                    self.selected = Some(index - 1);
                    self.status = format!("Страница {index} поднята выше");
                }
            }
            Action::MoveDown => {
                if let Some(index) = self.selected
                    && index + 1 < self.pages.len()
                {
                    self.pages.swap(index, index + 1);
                    self.selected = Some(index + 1);
                    self.status = format!("Страница {} опущена ниже", index + 1);
                }
            }
            Action::Remove => {
                if let Some(index) = self.selected
                    && index < self.pages.len()
                {
                    self.pages.remove(index);
                    self.selected = if self.pages.is_empty() {
                        None
                    } else {
                        Some(index.min(self.pages.len() - 1))
                    };
                    self.status = format!("Удалена страница {}", index + 1);
                }
            }
            Action::Clear => {
                self.pages.clear();
                self.selected = None;
                self.status = "Список очищен".to_owned();
            }
            Action::Save => self.save_as(),
            Action::Select(index) => {
                if index < self.pages.len() {
                    self.selected = Some(index);
                }
            }
            Action::Reorder { from, insertion } => self.reorder(from, insertion),
            Action::StartCrop => {
                self.open_crop_editor(ctx);
            }
            Action::ResetCrop => {
                if let Some(index) = self.selected
                    && let Some(page) = self.pages.get_mut(index)
                    && page.crop.take().is_some()
                {
                    self.status = format!("Кадрирование страницы {} сброшено", index + 1);
                }
            }
        }
    }

    fn open_crop_editor(&mut self, ctx: &egui::Context) {
        let Some(index) = self.selected else {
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

    /// Переставить страницу: `insertion` — позиция в списке до изъятия
    /// страницы (0 — в начало, `pages.len()` — в конец).
    fn reorder(&mut self, from: usize, insertion: usize) {
        let Some(target) = reorder_target(from, insertion, self.pages.len()) else {
            return;
        };
        let page = self.pages.remove(from);
        self.pages.insert(target, page);
        self.selected = Some(target);
        self.status = format!("Страница {} перемещена на позицию {}", from + 1, target + 1);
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
            let mut status = None;
            if let Some(page) = self.pages.get_mut(index) {
                page.crop = if rect.is_full() { None } else { Some(rect) };
                status = Some(if rect.is_full() {
                    format!("Кадрирование страницы {} сброшено", index + 1)
                } else {
                    format!("Страница {} кадрирована", index + 1)
                });
            }
            if let Some(status) = status {
                self.status = status;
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

    fn save_as(&mut self) {
        if self.pages.is_empty() {
            self.status = "Нечего сохранять: список страниц пуст".to_owned();
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .set_file_name("собранный.pdf")
            .save_file()
        else {
            return;
        };

        let options = BuildOptions {
            image_dpi: self.image_dpi,
            jpeg_quality: 88,
            compress_images: self.compress_images,
        };
        match build::build_pdf(&self.pages, &options, &path) {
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

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let key = self
            .selected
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
fn paint_drag_ghost(ctx: &egui::Context, pointer: egui::Pos2, index: usize) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("page-drag-ghost"),
    ));
    let galley = painter.layout_no_wrap(
        format!("Страница {}", index + 1),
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
        let mut action = Action::None;

        egui::Panel::top("toolbar").show(root_ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Добавить сканы…").clicked() {
                    action = Action::AddImages;
                }
                if ui.button("Добавить PDF…").clicked() {
                    action = Action::AddPdf;
                }
                if ui.button("Добавить папку…").clicked() {
                    action = Action::AddFolder;
                }
                ui.separator();
                if ui.button("Повернуть 90°").clicked() {
                    action = Action::Rotate;
                }
                let selected_page = self.selected.and_then(|index| self.pages.get(index));
                let can_crop =
                    selected_page.is_some_and(|page| matches!(page.source(), PageSource::Image(_)));
                let has_crop = selected_page.is_some_and(|page| page.crop.is_some());
                if ui
                    .add_enabled(can_crop, egui::Button::new("Кадрировать…"))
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
                if ui.button("Выше").clicked() {
                    action = Action::MoveUp;
                }
                if ui.button("Ниже").clicked() {
                    action = Action::MoveDown;
                }
                if ui.button("Удалить").clicked() {
                    action = Action::Remove;
                }
                ui.separator();
                if ui.button("Очистить").clicked() {
                    action = Action::Clear;
                }
                if ui
                    .add_enabled(!self.pages.is_empty(), egui::Button::new("Сохранить PDF…"))
                    .clicked()
                {
                    action = Action::Save;
                }
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label("DPI картинок:");
                ui.add(
                    egui::DragValue::new(&mut self.image_dpi)
                        .range(72.0..=600.0)
                        .speed(1.0)
                        .suffix(" dpi"),
                )
                .on_hover_text(
                    "Сколько пикселей изображения приходится на дюйм бумаги. \
                     Сканы обычно 300 dpi, фото — 150 dpi.",
                );
                ui.checkbox(&mut self.compress_images, "JPEG-сжатие картинок")
                    .on_hover_text(
                        "Для сканов это сильно уменьшает файл. Снимите флажок, \
                         если нужна потеря без потерь (файл будет больше).",
                    );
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
                ui.heading(format!("Страницы ({})", self.pages.len()));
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
                            let selected = self.selected == Some(index);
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
                            if response.clicked() || response.drag_started() {
                                row_action = Action::Select(index);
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
                    paint_drag_ghost(&ctx, pointer, *payload);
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
                    ui.label("1. Перетащите файлы в окно или нажмите «Добавить…».");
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

            let Some(index) = self.selected else {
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
    }
}

/// Куда встанет страница после перестановки. `insertion` — позиция в списке
/// до изъятия; `None` — перестановка ничего не меняет.
fn reorder_target(from: usize, insertion: usize, len: usize) -> Option<usize> {
    if from >= len {
        return None;
    }
    let insertion = insertion.min(len);
    if insertion == from || insertion == from + 1 {
        return None;
    }
    Some(if insertion > from {
        insertion - 1
    } else {
        insertion
    })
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
        PageSource::Image(path) => format!("{}\nОдна страница-изображение", path.display()),
        PageSource::Pdf { path, page } => {
            format!("{}\nСтраница {} готового PDF", path.display(), page + 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorder_target_handles_up_down_end_and_noop() {
        // Из конца в начало.
        assert_eq!(reorder_target(2, 0, 3), Some(0));
        // Из начала в конец: позиция вставки до изъятия — за последней.
        assert_eq!(reorder_target(0, 3, 3), Some(2));
        // На одну позицию вниз.
        assert_eq!(reorder_target(0, 2, 3), Some(1));
        // На одну позицию вверх.
        assert_eq!(reorder_target(2, 1, 3), Some(1));
        // Вставка на своё же место и сразу после себя — no-op.
        assert_eq!(reorder_target(1, 1, 3), None);
        assert_eq!(reorder_target(1, 2, 3), None);
        // Индекс вне списка.
        assert_eq!(reorder_target(3, 0, 3), None);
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
