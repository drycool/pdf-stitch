//! Окно приложения: список страниц слева, превью по центру, действия сверху.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

use pdf_stitch::build::{self, BuildOptions};
use pdf_stitch::model::{PageRef, PageSource, is_image_path, is_pdf_path};
use pdf_stitch::preview;

const IMAGE_FILTER: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff"];

#[derive(Default)]
struct Preview {
    key: Option<PageRef>,
    texture: Option<egui::TextureHandle>,
    error: Option<String>,
}

pub struct App {
    pages: Vec<PageRef>,
    selected: Option<usize>,
    preview: Preview,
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
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_paths: Vec<PathBuf>) -> Self {
        install_fonts(&cc.egui_ctx);
        let mut app = Self {
            pages: Vec::new(),
            selected: None,
            preview: Preview::default(),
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

    fn apply(&mut self, action: Action) {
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

    fn page_label(index: usize, page: &PageRef) -> String {
        let source = match page.source() {
            PageSource::Image(path) => {
                format!("IMG · {}", file_name_or_path(path))
            }
            PageSource::Pdf { path, page } => {
                format!("PDF · {} · стр. {}", file_name_or_path(path), page + 1)
            }
        };
        let rotation = if page.rotation != 0 {
            format!(" · поворот {}°", page.rotation)
        } else {
            String::new()
        };
        format!("{}. {source}{rotation}", index + 1)
    }
}

fn file_name_or_path(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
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
        self.apply(top_action);

        let mut row_action = Action::None;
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
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (index, page) in self.pages.iter().enumerate() {
                            let selected = self.selected == Some(index);
                            let label = Self::page_label(index, page);
                            let response = ui
                                .selectable_label(selected, label)
                                .on_hover_text(source_tooltip(page));
                            if response.clicked() {
                                row_action = Action::Select(index);
                            }
                        }
                    });
            });

        self.apply(row_action);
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
                    ui.label("3. Переставьте и поверните нужные страницы.");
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
            let Some(page) = self.pages.get(index) else {
                ui.centered_and_justified(|ui| {
                    ui.label("Страница не найдена.");
                });
                return;
            };

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading(format!("Страница {} из {}", index + 1, self.pages.len()));
                ui.label(format!("· {}", page.file_name()));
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
            } else if let Some(texture) = &self.preview.texture {
                let available = ui.available_size();
                let texture_size = texture.resolution_vec2();
                let scale = (available.x / texture_size.x.max(1.0))
                    .min(available.y / texture_size.y.max(1.0))
                    .max(0.05);
                let draw_size = texture_size * scale;
                ui.centered_and_justified(|ui| {
                    ui.image(egui::load::SizedTexture::new(texture.id(), draw_size));
                });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.spinner();
                });
            }
        });
    }
}

fn source_tooltip(page: &PageRef) -> String {
    match page.source() {
        PageSource::Image(path) => format!("{}\nОдна страница-изображение", path.display()),
        PageSource::Pdf { path, page } => {
            format!("{}\nСтраница {} готового PDF", path.display(), page + 1)
        }
    }
}
