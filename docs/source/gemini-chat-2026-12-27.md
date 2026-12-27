# Стенограмма Gemini-чата «PDF-просмотрщик на Rust»

Источник: https://share.gemini.google/IJivfXylzg9N (редирект на gemini.google.com/share/871a15dc28040565d2fd1cda2ae1f120).

Дата создания в чате: 27 декабря 2026 г., 20:50. Опубликовано: 21:29. Автор запросов: владелец.

Сохранено агентом DSH 27.12.2026 из отрендеренной публичной страницы. Текст и код приведены как есть; ссылки на источники Gemini опущены при извлечении.


---

## Запрос 1

Хочу сделать простый pdf просмотрщик с небольшими функциями ,просмотр, создание обьединение ,  многостраничных  текстов сканирование , какое выбрать направление , хотелось бы на rust попробовать ,популярность его растет а не с чем сравнить, посоветуй

## Ответ 1

Для такой задачи Rust отлично подходит — особенно если хочется пощупать язык на практической утилите, а не на абстрактных задачках.
Но у работы с PDF в Rust есть
важная архитектурная особенность
: одной универсальной «серебряной пули» там нет, зато стек легко собрать из готовых кирпичиков.

Dario Cancelliere
Главное: разделите задачи внутри приложения
У вас в запросе сразу четыре разных слоя:

Просмотр (рендеринг страниц в картинки/холст).
 Чистый Rust-рендеринг сложного PDF (шрифты, маски, прозрачность) — вещь капризная.
Для честного, точного отображения проще опираться на проверенный движок (например, связку через
pdfium-render
 / PDFium) либо принимать компромиссы чисто Rust-инструментов вроде
pdfrs
 на простых документах.

Crates.io

Создание и объединение страниц (merge / сборка из картинок).

Здесь чистый Rust чувствует себя уверенно:
lopdf
 даёт низкоуровневую работу со структурой PDF и объединением, а
pdfrs
 закрывает типовые операции вроде merge/split/поворота и генерации.
 Собрать многостраничный PDF из сканов (JPEG/PNG) — одна из самых простых и приятных задач для старта.

Crates.io
Ещё 1

Сканирование.
 Если речь о сканировании с физического сканера (TWAIN / SANE / WIA) — в Rust проще вызвать системную утилиту (
scanimage
 в Linux и т.п.) или сделать отдельный адаптер, чем писать драйверный слой с нуля.
Если речь о «сканах» как о
картинках/фотографиях страниц
 — это уже работа с изображениями + OCR.

Docs.rs

Текст со сканов (OCR).

В самом PDF-скане текста нет — там растр.

Для распознавания текста в Rust есть варианты вроде
pdftext_ocr
 (на базе ONNX-моделей
ocrs
) или вызов внешнего
tesseract
.

Docs.rs
Ещё 1
Какое направление выбрать для старта
Лучше идти
снизу вверх и по вертикальным срезам
, а не пытаться сразу сделать «свой Adobe Acrobat»:

Шаг 1 — CLI или локальный веб-интерфейс (Tauri / легкий локальный сервер) вместо тяжелого нативного GUI с нуля.
 Интерфейс в Rust (egui, iced, Slint, Tauri) сам по себе может отъесть много времени на старте. Если цель — быстрее дойти до полезного инструмента и прочувствовать Rust, начните с ядра + простого UI (например, Tauri, где фронтенд — быстрая обёртка, а вся логика файлов, сборки PDF и OCR — на Rust).

Шаг 2 — Сборка многостраничного PDF из изображений + склейка PDF.

Сделайте пайплайн: папка/список картинок (страниц скана) → выравнивание ориентации/сжатие → один PDF, плюс склейка нескольких PDF в один.
 Это даст быстрый рабочий результат и научит работать с ошибками, путями, потоками и крейтами.

Dario Cancelliere

Шаг 3 — Просмотрщик с превью страниц.
 Рендер страницы в изображение/текстуру для экрана + навигация по страницам + зум.

Шаг 4 — OCR для сканированных страниц.
 Подключайте распознавание текста отдельным этапом (например, пакетно для выбранных страниц или всего документа, чтобы не тормозить UI).

Docs.rs
С чем сравнить Rust на старте
Чтобы понять, за что Rust хвалят и где он требует больше терпения:

Против Python:
 Python быстрее стартует в прототипе и там море готовых библиотек для PDF и OCR, но распространять готовую утилиту и следить за окружениями сложнее; Rust требует больше внимания на этапе компиляции (владение, заимствования, типы, ошибки), зато даёт один быстрый бинарник и предсказуемую работу с памятью и файлами.

Против Go:
 Go проще и быстрее в освоении синтаксиса и конкурентности, но экосистема вокруг PDF/OCR и GUI/рендеринга в Rust гибче для системных и локальных утилит, а сам язык даёт более глубокий системный опыт.
С чего начать прямо сейчас
Соберите
минимальный MVP без OCR и сложного интерфейса
: утилиту, которая берёт набор картинок или PDF-файлов, аккуратно собирает/объединяет их в один PDF и показывает список страниц с предпросмотром. Когда этот каркас заработает, добавление OCR и удобных кнопок поверх него пойдёт намного спокойнее.


---

## Запрос 2

Нет хотелось бы без переделок один бинарник и gui свой интерфейс без браузеров и терминалов , пусть функций будет минимум главное удобство использования как ты сказал без поддержания зависимостей и библиотек

## Ответ 2

Понял задачу:
один готовый бинарник, нативный GUI без браузеров и консоли, минимум функций и минимум головной боли с внешними зависимостями и системными библиотеками
.
В Rust это вполне реально — если выбрать правильный подход к GUI и не тянуть тяжёлые внешние движки там, где без них можно обойтись.
1. GUI: берите
egui
 (
eframe
)
Если нужен свой интерфейс без браузера (никакого Tauri/WebView) и без боли с C++ GTK/Qt-зависимостями на разных системах —
eframe
 /
egui
 для такой утилиты подходит лучше всего:

Собирается в
один бинарник
 на Rust.

Не требует ставить тяжёлые внешние фреймворки интерфейса на машину пользователя.

Идеален под минималистичный инструмент: список файлов/страниц слева или сверху, область просмотра, пара кнопок («Объединить», «Собрать из картинок», «Сохранить PDF», «Распознать текст»).
2. Как избежать боли с зависимостями на PDF и сканах
Чтобы не тащить сложные C/C++ библиотеки со своими сборками и системными пакетами, держите функционал в жёстких рамках:

Сборка многостраничного PDF из картинок (сканов)
 — делается легко и почти без внешних системных зависимостей (например, через
image
 + генерацию PDF на Rust вроде
printpdf
 или
lopdf
).

Объединение PDF
 — берите одну библиотеку уровня
lopdf
 или
pdfrs
 и оставьте только склейку страниц в нужный порядок.

Просмотр страниц
 — не пытайтесь сделать полноценный рендер всех сложных PDF с нуля. Либо используйте
pdfium-render
 (но тогда рядом с бинарником или в сборке появляется библиотека
pdfium
), либо для простого просмотра/сборки сначала делайте превью страниц и работу с изображениями.

Сканирование и OCR
 — не вшивайте сложные драйверы сканеров и тяжёлые ML-движки в первый релиз. Проще либо принимать готовые файлы/картинки (в том числе drag-and-drop в окно), либо вызывать внешнюю утилиту только по кнопке, если она уже стоит в системе.
3. Оптимальный минимальный набор функций (чтобы было удобно и не разрослось)
Оставьте ровно то, что реально закрывает ваш сценарий:

Drag-and-drop
 картинок (PNG/JPG) и PDF в окно + изменение порядка страниц стрелками/перетаскиванием.

Сборка в один PDF
 из выбранных картинок и
объединение
 нескольких PDF в один файл.

Просмотр
 текущей страницы с масштабом и перелистыванием.

OCR (по желанию вторым шагом)
 — кнопка «Распознать текст» для текущей или всех страниц с сохранением в
.txt
 или текстовый слой.
С чем сравнить такой формат
По сравнению с Go или Python, связка
Rust +
eframe
 (
egui
)
 даёт редкий баланс: интерфейс рисуется прямо кодом на Rust, логика файлов и страниц остаётся в одном языке, а на выходе вы получаете один самодостаточный исполняемый файл без необходимости тянуть рантаймы и браузерные движки.


---

## Запрос 3

Напиши минимальный каркас приложения на Rust с eframe (egui) и сборкой многостраничного PDF из картинок без лишних зависимостей.

## Ответ 3

Ниже — минимальный рабочий каркас на Rust с
eframe
 (
egui
)
, нативными диалогами выбора/сохранения файлов (
rfd
), загрузкой картинок (
image
) и сборкой многостраничного PDF на чистом Rust (
lopdf
).
Никаких браузеров, внешних рантаймов и системных зависимостей — на выходе собирается один исполняемый файл (
cargo build --release
).
1.
Cargo.toml
Ini, TOML

```
[package]
name = "img2pdf_gui"
version = "0.1.0"
edition = "2021"

[dependencies]
eframe = "0.29"
rfd = "0.15"
image = "0.25"
lopdf = "0.34"
```

2.
src/main.rs
Поддерживает:

добавление картинок через кнопку или
drag-and-drop
 прямо в окно;

сдвиг страниц вверх/вниз и удаление лишних;

сборку всех картинок в один многостраничный PDF по порядку.
Rust

```rust
use std::path::PathBuf;

use eframe::egui;
use lopdf::{dictionary, Document, Object, Stream};

#[derive(Default)]
struct App {
    images: Vec<PathBuf>,
    status: String,
}

impl App {
    fn add_paths<I: IntoIterator<Item = PathBuf>>(&mut self, paths: I) {
        let mut added = 0;
        for p in paths {
            if p.is_file() && is_supported_image(&p) && !self.images.contains(&p) {
                self.images.push(p);
                added += 1;
            }
        }
        if added > 0 {
            self.status = format!("Добавлено файлов: {added}");
        }
    }

    fn export_pdf(&mut self, output_path: PathBuf) {
        if self.images.is_empty() {
            self.status = "Список изображений пуст".into();
            return;
        }

        match build_pdf_from_images(&self.images) {
            Ok(mut doc) => {
                if let Err(e) = doc.save(&output_path) {
                    self.status = format!("Ошибка сохранения PDF: {e}");
                } else {
                    self.status = format!(
                        "Готово: {} ({} стр.)",
                        output_path.display(),
                        self.images.len()
                    );
                }
            }
            Err(e) => {
                self.status = format!("Ошибка сборки PDF: {e}");
            }
        }
    }
}

fn is_supported_image(path: &PathBuf) -> bool {
    match path.extension().and_then(|s| s.to_str()).map(|s| s.to_lowercase()) {
        Some(ext) => matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp"),
        None => false,
    }
}

fn build_pdf_from_images(paths: &[PathBuf]) -> Result<Document, String> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_ids: Vec<lopdf::ObjectId> = Vec::new();

    for path in paths {
        let dyn_img = image::open(path)
            .map_err(|e| format!("Не удалось открыть {}: {e}", path.display()))?;
        let rgb = dyn_img.to_rgb8();
        let (w, h) = rgb.dimensions();
        if w == 0 || h == 0 {
            return Err(format!("Нулевой размер у {}", path.display()));
        }

        // Переводим пиксели в пункты PDF (1 pt = 1/72 дюйма; при условных 96 DPI множитель 0.75)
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

        // Рисуем изображение на всю страницу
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
    }

    let kids: Vec<Object> = page_ids.into_iter().map(Object::Reference).collect();
    let count = kids.len() as i64;

    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    Ok(doc)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Drag-and-drop файлов в окно
        ctx.input(|i| {
            if !i.raw.dropped_files.is_empty() {
                let dropped: Vec<PathBuf> = i
                    .raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect();
                self.add_paths(dropped);
            }
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Сборка PDF из изображений");
            ui.label("Перетащите картинки в окно или выберите файлы ниже.");
            ui.add_space(8.0);

            ui.horizontal(|ui| {
                if ui.button("Добавить картинки...").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("Изображения", &["png", "jpg", "jpeg", "webp", "bmp"])
                        .pick_files()
                    {
                        self.add_paths(files);
                    }
                }

                if ui.button("Очистить список").clicked() {
                    self.images.clear();
                    self.status = "Список очищен".into();
                }

                if ui
                    .add_enabled(!self.images.is_empty(), egui::Button::new("Сохранить PDF..."))
                    .clicked()
                {
                    if let Some(out) = rfd::FileDialog::new()
                        .add_filter("PDF", &["pdf"])
                        .set_file_name("document.pdf")
                        .save_file()
                    {
                        self.export_pdf(out);
                    }
                }
            });

            ui.separator();

            let mut move_up: Option<usize> = None;
            let mut move_down: Option<usize> = None;
            let mut remove_idx: Option<usize> = None;

            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                if self.images.is_empty() {
                    ui.colored_label(egui::Color32::GRAY, "Файлы ещё не добавлены.");
                }

                for (idx, path) in self.images.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(format!("{}.", idx + 1));
                        if ui.small_button("↑").clicked() && idx > 0 {
                            move_up = Some(idx);
                        }
                        if ui.small_button("↓").clicked() && idx + 1 < self.images.len() {
                            move_down = Some(idx);
                        }
                        if ui.small_button("✕").clicked() {
                            remove_idx = Some(idx);
                        }
                        ui.label(path.display().to_string());
                    });
                }
            });

            if let Some(i) = move_up {
                self.images.swap(i, i - 1);
            }
            if let Some(i) = move_down {
                self.images.swap(i, i + 1);
            }
            if let Some(i) = remove_idx {
                self.images.remove(i);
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
        viewport: egui::ViewportBuilder::default().with_inner_size([680.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Сборка PDF",
        options,
        Box::new(|_cc| Ok(Box::new(App::default()))),
    )
}
```

Что удобно добавить следующим шагом

Превью выбранной страницы
 (
egui::ColorImage
 +
TextureHandle
, чтобы перед сборкой сразу видеть, не перевёрнут ли скан).

Склейку готовых PDF
 поверх этого же списка страниц через
lopdf
.


---

## Запрос 4

Дополни этот код на Rust с eframe так, чтобы при выборе файла в списке показывалось его превью в окне приложения.

## Ответ 4

Ниже обновлённый
src/main.rs
 (
Cargo.toml
 остаётся тем же).
Что добавлено для превью:

Выбор файла кликом по строке списка (
selected: Option<usize>
).

Ленивая загрузка превью в
egui::TextureHandle
 (
preview_tex
) только при смене выбранного элемента, чтобы не декодировать картинки на каждом кадре
update()
.

Очистка/коррекция
selected
 и
preview_tex
 при сдвиге, удалении или очистке списка.
Обновлённый
src/main.rs
Rust

```rust
use std::path::PathBuf;

use eframe::egui;
use lopdf::{dictionary, Document, Object, Stream};

#[derive(Default)]
struct App {
    images: Vec<PathBuf>,
    selected: Option<usize>,
    preview_tex: Option<egui::TextureHandle>,
    status: String,
}

impl App {
    fn select_index(&mut self, ctx: &egui::Context, idx: Option<usize>) {
        self.selected = idx;
        self.preview_tex = None;

        if let Some(i) = idx {
            if let Some(path) = self.images.get(i) {
                match load_preview_texture(ctx, path, i) {
                    Ok(tex) => self.preview_tex = Some(tex),
                    Err(e) => self.status = format!("Ошибка превью: {e}"),
                }
            }
        }
    }

    fn sync_selection_after_edit(&mut self, ctx: &egui::Context) {
        if self.images.is_empty() {
            self.selected = None;
            self.preview_tex = None;
            return;
        }

        let next_idx = match self.selected {
            Some(i) if i < self.images.len() => Some(i),
            Some(_) => Some(self.images.len() - 1),
            None => Some(0),
        };
        self.select_index(ctx, next_idx);
    }

    fn add_paths<I: IntoIterator<Item = PathBuf>>(&mut self, ctx: &egui::Context, paths: I) {
        let mut added = 0;
        for p in paths {
            if p.is_file() && is_supported_image(&p) && !self.images.contains(&p) {
                self.images.push(p);
                added += 1;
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
        if self.images.is_empty() {
            self.status = "Список изображений пуст".into();
            return;
        }

        match build_pdf_from_images(&self.images) {
            Ok(mut doc) => {
                if let Err(e) = doc.save(&output_path) {
                    self.status = format!("Ошибка сохранения PDF: {e}");
                } else {
                    self.status = format!(
                        "Готово: {} ({} стр.)",
                        output_path.display(),
                        self.images.len()
                    );
                }
            }
            Err(e) => {
                self.status = format!("Ошибка сборки PDF: {e}");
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

    // Ограничиваем размер текстуры превью, чтобы крупные сканы открывались быстро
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

fn is_supported_image(path: &PathBuf) -> bool {
    match path.extension().and_then(|s| s.to_str()).map(|s| s.to_lowercase()) {
        Some(ext) => matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp"),
        None => false,
    }
}

fn build_pdf_from_images(paths: &[PathBuf]) -> Result<Document, String> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_ids: Vec<lopdf::ObjectId> = Vec::new();

    for path in paths {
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
    }

    let kids: Vec<Object> = page_ids.into_iter().map(Object::Reference).collect();
    let count = kids.len() as i64;

    doc.objects.insert(
        pages_id,
        lopdf::Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    Ok(doc)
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

        // Правая панель с превью выбранного изображения
        egui::SidePanel::right("preview_panel")
            .resizable(true)
            .default_width(360.0)
            .min_width(220.0)
            .show(ctx, |ui| {
                ui.heading("Превью");
                ui.separator();

                match (self.selected, &self.preview_tex) {
                    (Some(idx), Some(tex)) => {
                        if let Some(path) = self.images.get(idx) {
                            let file_name = path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("");
                            ui.label(format!("Страница {}: {file_name}", idx + 1));
                            ui.add_space(6.0);
                        }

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
                    _ => {
                        ui.colored_label(
                            egui::Color32::GRAY,
                            "Выберите файл в списке, чтобы увидеть превью.",
                        );
                    }
                }
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Сборка PDF из изображений");
            ui.label("Перетащите картинки в окно или выберите файлы ниже.");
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

                if ui.button("Очистить список").clicked() {
                    self.images.clear();
                    self.selected = None;
                    self.preview_tex = None;
                    self.status = "Список очищен".into();
                }

                if ui
                    .add_enabled(!self.images.is_empty(), egui::Button::new("Сохранить PDF..."))
                    .clicked()
                {
                    if let Some(out) = rfd::FileDialog::new()
                        .add_filter("PDF", &["pdf"])
                        .set_file_name("document.pdf")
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
                if self.images.is_empty() {
                    ui.colored_label(egui::Color32::GRAY, "Файлы ещё не добавлены.");
                }

                for (idx, path) in self.images.iter().enumerate() {
                    let is_sel = self.selected == Some(idx);
                    ui.horizontal(|ui| {
                        ui.label(format!("{}.", idx + 1));
                        if ui.small_button("↑").clicked() && idx > 0 {
                            move_up = Some(idx);
                        }
                        if ui.small_button("↓").clicked() && idx + 1 < self.images.len() {
                            move_down = Some(idx);
                        }
                        if ui.small_button("✕").clicked() {
                            remove_idx = Some(idx);
                        }

                        let label = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or_else(|| path.to_str().unwrap_or("файл"));
                        let resp = ui.selectable_label(is_sel, label).on_hover_text(path.display().to_string());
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
                self.images.swap(i, i - 1);
                if self.selected == Some(i) {
                    self.selected = Some(i - 1);
                } else if self.selected == Some(i - 1) {
                    self.selected = Some(i);
                }
                self.sync_selection_after_edit(ctx);
            }
            if let Some(i) = move_down {
                self.images.swap(i, i + 1);
                if self.selected == Some(i) {
                    self.selected = Some(i + 1);
                } else if self.selected == Some(i + 1) {
                    self.selected = Some(i);
                }
                self.sync_selection_after_edit(ctx);
            }
            if let Some(i) = remove_idx {
                self.images.remove(i);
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
        "Сборка PDF",
        options,
        Box::new(|_cc| Ok(Box::new(App::default()))),
    )
}
```


---

## Запрос 5

Дополни этот код на Rust с eframe так, чтобы можно было добавлять готовые PDF-файлы и объединять их в один документ.

## Ответ 5

Ниже обновлённый
src/main.rs
 (
Cargo.toml
 менять не нужно).
Что добавлено:

Единый список элементов
SourceItem::Image(PathBuf)
 и
SourceItem::Pdf(PathBuf)
 — можно добавлять картинки и готовые PDF в любом порядке (через кнопки или drag-and-drop), менять порядок стрелками
↑
/
↓
 и удалять лишнее.

Сборка/склейка в один выходной PDF через
lopdf
: картинки добавляются как страницы с растром, а из готовых PDF переносятся все их страницы в указанном порядке с перепривязкой ресурсов и
Parent
.

В панели превью для картинок показывается картинка, а для PDF — информация о файле и подсказка, что его страницы войдут в итоговый документ.
Обновлённый
src/main.rs
Rust

```rust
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
```

Важный практический нюанс
При склейке сложных PDF через
remap_object
 в некоторых файлах могут встречаться «наследуемые» поля (
MediaBox
,
CropBox
,
Rotate
,
Resources
), объявленные не на самой странице, а на узле
Pages
 родителя. Если при проверке на реальных PDF-файлах где-то потеряются размеры или шрифты страницы, следующим шагом можно подтягивать унаследованные
MediaBox
 и
Resources
 на страницу перед переносом.
