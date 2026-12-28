use std::collections::BTreeMap;
use std::path::PathBuf;

use eframe::egui;
use lopdf::{dictionary, Document, Object, ObjectId, Stream};

#[derive(Clone, PartialEq)]
enum SourceItem {
    Image(PathBuf),
    Pdf(PathBuf),
}

impl SourceItem {
    fn path(&self) -> &PathBuf {
        match self {
            SourceItem::Image(p) | SourceItem::Pdf(p) => p,
        }
    }

    fn tag(&self) -> &'static str {
        match self {
            SourceItem::Image(_) => "[IMG]",
            SourceItem::Pdf(_) => "[PDF]",
        }
    }
}

#[derive(Default)]
struct App {
    items: Vec<SourceItem>,
    selected: Option<usize>,
    preview_tex: Option<egui::TextureHandle>,
    status: String,
}

impl App {
    fn select_index(&mut self, ctx: &egui::Context, idx: Option<usize>) {
        self.selected = idx;
        self.preview_tex = None;

        if let Some(i) = idx {
            if let Some(SourceItem::Image(path)) = self.items.get(i) {
                match load_preview_texture(ctx, path, i) {
                    Ok(tex) => self.preview_tex = Some(tex),
                    Err(e) => self.status = format!("Ошибка превью: {e}"),
                }
            }
        }
    }

    fn sync_selection_after_edit(&mut self, ctx: &egui::Context) {
        if self.items.is_empty() {
            self.selected = None;
            self.preview_tex = None;
            return;
        }

        let next_idx = match self.selected {
            Some(i) if i < self.items.len() => Some(i),
            Some(_) => Some(self.items.len() - 1),
            None => Some(0),
        };
        self.select_index(ctx, next_idx);
    }

    fn add_paths<I: IntoIterator<Item = PathBuf>>(&mut self, ctx: &egui::Context, paths: I) {
        let mut added = 0;
        for p in paths {
            if !p.is_file() {
                continue;
            }
            let new_item = if is_supported_image(&p) {
                Some(SourceItem::Image(p))
            } else if is_pdf(&p) {
                Some(SourceItem::Pdf(p))
            } else {
                None
            };

            if let Some(item) = new_item {
                if !self.items.contains(&item) {
                    self.items.push(item);
                    added += 1;
                }
            }
        }

        if added > 0 {
            self.status = format!("Добавлено файлов: {added}");
            if self.selected.is_none() {
                self.select_index(ctx, Some(0));
            }
        }
    }

    fn export_pdf(&mut self, output_path: PathBuf) {
        if self.items.is_empty() {
            self.status = "Список пуст".into();
            return;
        }

        match build_combined_pdf(&self.items) {
            Ok((mut doc, total_pages)) => {
                if let Err(e) = doc.save(&output_path) {
                    self.status = format!("Ошибка сохранения PDF: {e}");
                } else {
                    self.status = format!(
                        "Готово: {} (итого страниц: {total_pages})",
                        output_path.display()
                    );
                }
            }
            Err(e) => {
                self.status = format!("Ошибка сборки/объединения PDF: {e}");
            }
        }
    }
}

fn load_preview_texture(
    ctx: &egui::Context,
    path: &PathBuf,
    slot: usize,
) -> Result<egui::TextureHandle, String> {
    let mut dyn_img = image::open(path)
        .map_err(|e| format!("Не удалось открыть {}: {e}", path.display()))?;

    dyn_img = dyn_img.thumbnail(900, 900);

    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let color_image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);

    Ok(ctx.load_texture(
        format!("preview_slot_{slot}"),
        color_image,
        egui::TextureOptions::LINEAR,
    ))
}

fn has_ext(path: &PathBuf, expected: &[&str]) -> bool {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_lowercase())
    {
        Some(ext) => expected.iter().any(|e| ext == *e),
        None => false,
    }
}

fn is_supported_image(path: &PathBuf) -> bool {
    has_ext(path, &["png", "jpg", "jpeg", "webp", "bmp"])
}

fn is_pdf(path: &PathBuf) -> bool {
    has_ext(path, &["pdf"])
}

fn append_image_page(
    doc: &mut Document,
    pages_id: ObjectId,
    page_ids: &mut Vec<ObjectId>,
    path: &PathBuf,
) -> Result<(), String> {
    let dyn_img = image::open(path)
        .map_err(|e| format!("Не удалось открыть {}: {e}", path.display()))?;
    let rgb = dyn_img.to_rgb8();
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        return Err(format!("Нулевой размер у {}", path.display()));
    }

    let width_pt = (w as f64) * 0.75;
    let height_pt = (h as f64) * 0.75;

    let mut img_stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        rgb.into_raw(),
    );
    let _ = img_stream.compress();
    let img_id = doc.add_object(img_stream);

    let content_ops = format!(
        "q\n{width_pt:.2} 0 0 {height_pt:.2} 0 0 cm\n/Im0 Do\nQ\n"
    );
    let mut content_stream = Stream::new(dictionary! {}, content_ops.into_bytes());
    let _ = content_stream.compress();
    let content_id = doc.add_object(content_stream);

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![
            Object::Integer(0),
            Object::Integer(0),
            Object::Real(width_pt as f32),
            Object::Real(height_pt as f32),
        ],
        "Resources" => dictionary! {
            "XObject" => dictionary! {
                "Im0" => img_id,
            },
        },
        "Contents" => content_id,
    });

    page_ids.push(page_id);
    Ok(())
}

fn remap_object(obj: &Object, id_map: &BTreeMap<ObjectId, ObjectId>) -> Object {
    match obj {
        Object::Reference(old_id) => {
            if let Some(&new_id) = id_map.get(old_id) {
                Object::Reference(new_id)
            } else {
                Object::Reference(*old_id)
            }
        }
        Object::Array(arr) => {
            Object::Array(arr.iter().map(|item| remap_object(item, id_map)).collect())
        }
        Object::Dictionary(dict) => {
            let mut new_dict = lopdf::Dictionary::new();
            for (k, v) in dict.iter() {
                new_dict.set(k.clone(), remap_object(v, id_map));
            }
            Object::Dictionary(new_dict)
        }
        Object::Stream(stream) => {
            let mut new_stream = stream.clone();
            let mut new_dict = lopdf::Dictionary::new();
            for (k, v) in stream.dict.iter() {
                new_dict.set(k.clone(), remap_object(v, id_map));
            }
            new_stream.dict = new_dict;
            Object::Stream(new_stream)
        }
        other => other.clone(),
    }
}

fn append_pdf_pages(
    target: &mut Document,
    pages_id: ObjectId,
    page_ids: &mut Vec<ObjectId>,
    pdf_path: &PathBuf,
) -> Result<(), String> {
    let mut src = Document::load(pdf_path)
        .map_err(|e| format!("Не удалось прочитать PDF {}: {e}", pdf_path.display()))?;

    if src.is_encrypted() {
        return Err(format!("Зашифрованный PDF не поддерживается: {}", pdf_path.display()));
    }

    // Приводим дерево страниц исходного документа к актуальному состоянию
    let ordered_src_pages: Vec<ObjectId> = src.get_pages().into_values().collect();
    if ordered_src_pages.is_empty() {
        return Err(format!("В файле {} нет страниц", pdf_path.display()));
    }

    let mut id_map: BTreeMap<ObjectId, ObjectId> = BTreeMap::new();
    for old_id in src.objects.keys() {
        id_map.insert(*old_id, target.new_object_id());
    }

    for (old_id, obj) in &src.objects {
        let new_id = id_map[old_id];
        let mut remapped = remap_object(obj, &id_map);

        if let Object::Dictionary(ref mut dict) = remapped {
            if let Ok(Object::Name(ref type_name)) = dict.get(b"Type") {
                if type_name == b"Page" {
                    dict.set("Parent", Object::Reference(pages_id));
                    // Убираем ссылки на аннотации/родительские структуры из чужого каталога, чтобы избежать битых связей
                    dict.remove(b"Annots");
                    dict.remove(b"StructParents");
                }
            }
        }

        target.objects.insert(new_id, remapped);
    }

    for old_page_id in ordered_src_pages {
        let new_page_id = id_map[&old_page_id];
        page_ids.push(new_page_id);
    }

    Ok(())
}

fn build_combined_pdf(items: &[SourceItem]) -> Result<(Document, usize), String> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_ids: Vec<ObjectId> = Vec::new();

    for item in items {
        match item {
            SourceItem::Image(path) => append_image_page(&mut doc, pages_id, &mut page_ids, path)?,
            SourceItem::Pdf(path) => append_pdf_pages(&mut doc, pages_id, &mut page_ids, path)?,
        }
    }

    let total_pages = page_ids.len();
    let kids: Vec<Object> = page_ids.into_iter().map(Object::Reference).collect();

    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => total_pages as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    Ok((doc, total_pages))
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.input(|i| {
            if !i.raw.dropped_files.is_empty() {
                let dropped: Vec<PathBuf> = i
                    .raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect();
                self.add_paths(ctx, dropped);
            }
        });

        egui::SidePanel::right("preview_panel")
            .resizable(true)
            .default_width(360.0)
            .min_width(220.0)
            .show(ctx, |ui| {
                ui.heading("Превью");
                ui.separator();

                match (self.selected, self.selected.and_then(|i| self.items.get(i))) {
                    (Some(idx), Some(SourceItem::Image(path))) => {
                        let file_name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("");
                        ui.label(format!("Позиция {}: {file_name}", idx + 1));
                        ui.add_space(6.0);

                        if let Some(tex) = &self.preview_tex {
                            let avail = ui.available_size();
                            let tex_size = tex.size_vec2();
                            let scale = (avail.x / tex_size.x.max(1.0))
                                .min(avail.y / tex_size.y.max(1.0))
                                .min(1.0);
                            let draw_size = tex_size * scale;

                            ui.centered_and_justified(|ui| {
                                ui.image(egui::load::SizedTexture::new(tex.id(), draw_size));
                            });
                        }
                    }
                    (Some(idx), Some(SourceItem::Pdf(path))) => {
                        let file_name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("document.pdf");
                        ui.label(format!("Позиция {}: {file_name}", idx + 1));
                        ui.add_space(8.0);
                        ui.label("Готовый PDF-файл.");
                        ui.label("При сохранении его страницы будут добавлены в итоговый документ на этой позиции.");
                    }
                    _ => {
                        ui.colored_label(
                            egui::Color32::GRAY,
                            "Выберите файл в списке, чтобы увидеть информацию или превью.",
                        );
                    }
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Сборка и объединение PDF");
            ui.label("Перетащите картинки или PDF в окно либо добавьте их кнопками.");
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                if ui.button("Добавить картинки...").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("Изображения", &["png", "jpg", "jpeg", "webp", "bmp"])
                        .pick_files()
                    {
                        self.add_paths(ctx, files);
                    }
                }

                if ui.button("Добавить PDF...").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("PDF", &["pdf"])
                        .pick_files()
                    {
                        self.add_paths(ctx, files);
                    }
                }

                if ui.button("Очистить").clicked() {
                    self.items.clear();
                    self.selected = None;
                    self.preview_tex = None;
                    self.status = "Список очищен".into();
                }

                if ui
                    .add_enabled(!self.items.is_empty(), egui::Button::new("Сохранить PDF..."))
                    .clicked()
                {
                    if let Some(out) = rfd::FileDialog::new()
                        .add_filter("PDF", &["pdf"])
                        .set_file_name("merged.pdf")
                        .save_file()
                    {
                        self.export_pdf(out);
                    }
                }
            });

            ui.separator();

            let mut clicked_idx: Option<usize> = None;
            let mut move_up: Option<usize> = None;
            let mut move_down: Option<usize> = None;
            let mut remove_idx: Option<usize> = None;

            egui::ScrollArea::vertical().show(ui, |ui| {
                if self.items.is_empty() {
                    ui.colored_label(egui::Color32::GRAY, "Файлы ещё не добавлены.");
                }

                for (idx, item) in self.items.iter().enumerate() {
                    let is_sel = self.selected == Some(idx);
                    ui.horizontal(|ui| {
                        ui.label(format!("{}.", idx + 1));
                        if ui.small_button("↑").clicked() && idx > 0 {
                            move_up = Some(idx);
                        }
                        if ui.small_button("↓").clicked() && idx + 1 < self.items.len() {
                            move_down = Some(idx);
                        }
                        if ui.small_button("✕").clicked() {
                            remove_idx = Some(idx);
                        }

                        let path = item.path();
                        let file_name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or_else(|| path.to_str().unwrap_or("файл"));
                        let text = format!("{} {file_name}", item.tag());
                        let resp = ui
                            .selectable_label(is_sel, text)
                            .on_hover_text(path.display().to_string());
                        if resp.clicked() {
                            clicked_idx = Some(idx);
                        }
                    });
                }
            });

            if let Some(i) = clicked_idx {
                self.select_index(ctx, Some(i));
            }
            if let Some(i) = move_up {
                self.items.swap(i, i - 1);
                if self.selected == Some(i) {
                    self.selected = Some(i - 1);
                } else if self.selected == Some(i - 1) {
                    self.selected = Some(i);
                }
                self.sync_selection_after_edit(ctx);
            }
            if let Some(i) = move_down {
                self.items.swap(i, i + 1);
                if self.selected == Some(i) {
                    self.selected = Some(i + 1);
                } else if self.selected == Some(i + 1) {
                    self.selected = Some(i);
                }
                self.sync_selection_after_edit(ctx);
            }
            if let Some(i) = remove_idx {
                self.items.remove(i);
                if self.selected == Some(i) {
                    self.selected = None;
                } else if let Some(sel) = self.selected {
                    if sel > i {
                        self.selected = Some(sel - 1);
                    }
                }
                self.sync_selection_after_edit(ctx);
            }

            if !self.status.is_empty() {
                ui.separator();
                ui.label(&self.status);
            }
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Сборка и объединение PDF",
        options,
        Box::new(|_cc| Ok(Box::new(App::default()))),
    )
}
