//! Сборка итогового PDF из списка страниц.
//!
//! Здесь живёт вся «неприятная» логика PDF:
//! * изображения встраиваются как страницы (с учётом DPI и поворота);
//! * страницы готовых PDF переносятся с разрешением наследуемых атрибутов
//!   (`MediaBox`, `CropBox`, `Resources`, `Rotate`) и перепривязкой ссылок;
//! * результат записывается атомарно: сначала во временный файл, потом rename.
//!
//! Аннотации (`/Annots`) намеренно не переносятся: ссылки, формы и комментарии
//! требуют отдельной, гораздо более сложной логики. Это явно записано в
//! документации проекта, чтобы пользователь не ждал их сохранения.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ExtendedColorType, GenericImageView};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::model::{PageRef, PageSource};

/// Ошибка сборки с уже готовым сообщением для пользователя.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildError(pub String);

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BuildError {}

fn error(message: impl Into<String>) -> BuildError {
    BuildError(message.into())
}

/// Параметры сборки, общие для всех страниц.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuildOptions {
    /// DPI изображений: сколько пикселей приходится на дюйм бумаги.
    /// Для сканов обычно 300, для фото — 150. По умолчанию 150.
    pub image_dpi: f32,
    /// Качество JPEG для изображений (1..=100).
    pub jpeg_quality: u8,
    /// Сжимать изображения в JPEG. `false` — хранить RGB без потерь (Flate).
    pub compress_images: bool,
    /// Верхняя граница DPI для пикселей изображений. `None` — не уменьшать
    /// разрешение. Размер страницы при этом по-прежнему считается по
    /// `image_dpi` (или по явному DPI страницы), поэтому уменьшение пикселей
    /// не меняет физический размер листа.
    pub output_dpi: Option<f32>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            image_dpi: 150.0,
            jpeg_quality: 88,
            compress_images: true,
            output_dpi: None,
        }
    }
}

/// Краткий отчёт об успешной сборке.
#[derive(Clone, Debug)]
pub struct BuildReport {
    pub pages: usize,
    pub bytes: u64,
}

/// Отчёт о разбиении списка страниц на несколько PDF.
#[derive(Clone, Debug)]
pub struct SplitReport {
    /// Созданные файлы в порядке частей.
    pub files: Vec<PathBuf>,
    /// Сколько всего страниц разложено по файлам.
    pub pages: usize,
    /// Суммарный размер созданных файлов.
    pub bytes: u64,
}

/// Количество страниц в готовом PDF. Ошибка — это текст для пользователя.
pub fn pdf_page_count(path: &Path) -> Result<u32, String> {
    let doc = Document::load(path)
        .map_err(|e| format!("Не удалось открыть PDF «{}»: {e}", path.display()))?;
    if doc.is_encrypted() {
        return Err(format!(
            "PDF «{}» защищён паролем — такие файлы пока не поддерживаются",
            path.display()
        ));
    }
    let count = doc.get_pages().len() as u32;
    if count == 0 {
        return Err(format!("В файле «{}» нет страниц", path.display()));
    }
    Ok(count)
}

fn validate_options(options: &BuildOptions) -> Result<(), BuildError> {
    if !(options.image_dpi.is_finite() && options.image_dpi > 0.0) {
        return Err(error("DPI должно быть положительным числом"));
    }
    if !(1..=100).contains(&options.jpeg_quality) {
        return Err(error("Качество JPEG должно быть в диапазоне 1..100"));
    }
    if let Some(output_dpi) = options.output_dpi
        && !(output_dpi.is_finite() && output_dpi > 0.0)
    {
        return Err(error("DPI изображений должно быть положительным числом"));
    }
    Ok(())
}

/// Собрать страницы в один PDF и записать его в `output`.
///
/// Запись атомарная: результат оказывается в `output` только после того, как
/// временный файл полностью записан.
pub fn build_pdf(
    pages: &[PageRef],
    options: &BuildOptions,
    output: &Path,
) -> Result<BuildReport, BuildError> {
    if pages.is_empty() {
        return Err(error("Нет страниц для сохранения"));
    }
    validate_options(options)?;

    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let mut page_ids: Vec<ObjectId> = Vec::with_capacity(pages.len());
    let mut sources: HashMap<PathBuf, SourcePdf> = HashMap::new();

    for page in pages {
        match page.source() {
            PageSource::Image(path) => {
                let page_id = append_image_page(&mut doc, pages_id, path, page, options)?;
                page_ids.push(page_id);
            }
            PageSource::Pdf { path, page: index } => {
                if page.crop.is_some() {
                    return Err(error("Кадрирование страниц готового PDF не поддерживается"));
                }
                if !sources.contains_key(path) {
                    let source = SourcePdf::load(path)?;
                    sources.insert(path.clone(), source);
                }
                let source = sources.get(path).expect("только что вставили");
                let source_page = source.page_ids.get(&(index + 1)).copied().ok_or_else(|| {
                    error(format!(
                        "В PDF «{}» нет страницы {}",
                        path.display(),
                        index + 1
                    ))
                })?;
                let page_id = copy_pdf_page(
                    &mut doc,
                    pages_id,
                    &source.doc,
                    source_page,
                    page.rotation,
                    path,
                    index + 1,
                )?;
                page_ids.push(page_id);
            }
        }
    }

    let total_pages = page_ids.len();
    let kids: Vec<Object> = page_ids.into_iter().map(Object::Reference).collect();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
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

    let tmp_path = temp_path(output)?;
    doc.save(&tmp_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        error(format!("Не удалось записать «{}»: {e}", tmp_path.display()))
    })?;

    // Замена атомарная на уровне ОС: std::fs::rename заменяет существующий
    // файл и на Unix, и на Windows (MoveFileExW с REPLACE_EXISTING). Поэтому
    // старый результат не удаляем сами: при любом сбое он остаётся целым,
    // а временный файл убирается.
    if let Err(e) = fs::rename(&tmp_path, output) {
        let _ = fs::remove_file(&tmp_path);
        return Err(error(format!(
            "Не удалось записать «{}»: {e}",
            output.display()
        )));
    }

    let bytes = fs::metadata(output)
        .map(|meta| meta.len())
        .unwrap_or_default();
    Ok(BuildReport {
        pages: total_pages,
        bytes,
    })
}

/// Отчёт о сборке с ограничением размера.
#[derive(Clone, Debug)]
pub struct SizeLimitedReport {
    pub pages: usize,
    /// Размер итогового файла.
    pub bytes: u64,
    pub limit_bytes: u64,
    /// Сколько вариантов пришлось собрать, включая победителя.
    pub attempts: usize,
    pub has_images: bool,
    /// Верхняя граница DPI, применённая к изображениям; `None`, если картинок нет.
    pub output_dpi: Option<f32>,
    /// Качество JPEG победителя; `None` для PDF-страниц и режима без JPEG.
    pub jpeg_quality: Option<u8>,
    pub compress_images: bool,
}

/// Собрать PDF, уложившись в `limit_bytes`.
///
/// Варианты (качество JPEG и, при необходимости, разрешение картинок)
/// собираются в один временный файл в каталоге результата. В `output` файл
/// попадает только после того, как найден вариант не больше лимита; при
/// неудаче старый `output` остаётся нетронутым. PDF-страницы не
/// пережимаются: их размер этими настройками не уменьшить.
pub fn build_pdf_limited(
    pages: &[PageRef],
    options: &BuildOptions,
    output: &Path,
    limit_bytes: u64,
) -> Result<SizeLimitedReport, BuildError> {
    if pages.is_empty() {
        return Err(error("Нет страниц для сохранения"));
    }
    if limit_bytes == 0 {
        return Err(error("Лимит размера должен быть больше нуля"));
    }
    validate_options(options)?;

    let (candidates, has_images) = size_limit_candidates(options, pages);
    let candidate_path = limited_candidate_path(output)?;
    let result = (|| -> Result<SizeLimitedReport, BuildError> {
        let mut attempts = 0usize;
        let mut build_at = |index: usize| -> Result<BuildReport, BuildError> {
            attempts += 1;
            build_pdf(pages, &candidates[index], &candidate_path)
        };

        let best = build_at(0)?;
        let last = candidates.len().saturating_sub(1);
        let chosen;
        let final_report;
        if best.bytes <= limit_bytes {
            chosen = 0;
            final_report = best;
        } else if last == 0 {
            return Err(size_limit_error(
                limit_bytes,
                candidates[0],
                best.bytes,
                has_images,
            ));
        } else {
            let worst = build_at(last)?;
            if worst.bytes > limit_bytes {
                return Err(size_limit_error(
                    limit_bytes,
                    candidates[last],
                    worst.bytes,
                    has_images,
                ));
            }
            // Размер монотонно падает вместе с качеством и DPI: ищем лучший
            // (самый ранний) вариант, который уже помещается в лимит.
            let mut low = 0usize;
            let mut high = last;
            while high - low > 1 {
                let mid = (low + high) / 2;
                let report = build_at(mid)?;
                if report.bytes <= limit_bytes {
                    high = mid;
                } else {
                    low = mid;
                }
            }
            chosen = high;
            final_report = build_at(chosen)?;
            if final_report.bytes > limit_bytes {
                return Err(size_limit_error(
                    limit_bytes,
                    candidates[chosen],
                    final_report.bytes,
                    has_images,
                ));
            }
        }

        fs::rename(&candidate_path, output)
            .map_err(|e| error(format!("Не удалось записать «{}»: {e}", output.display())))?;
        let bytes = fs::metadata(output)
            .map(|meta| meta.len())
            .unwrap_or(final_report.bytes);
        let winner = candidates[chosen];
        Ok(SizeLimitedReport {
            pages: final_report.pages,
            bytes,
            limit_bytes,
            attempts,
            has_images,
            output_dpi: if has_images { winner.output_dpi } else { None },
            jpeg_quality: if has_images && winner.compress_images {
                Some(winner.jpeg_quality)
            } else {
                None
            },
            compress_images: winner.compress_images,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&candidate_path);
    }
    result
}

/// Временный файл, в котором перебираются варианты. Лежит рядом с итоговым,
/// поэтому финальный rename атомарен.
fn limited_candidate_path(output: &Path) -> Result<PathBuf, BuildError> {
    let name = output.file_name().ok_or_else(|| {
        error(format!(
            "Некорректный путь сохранения: {}",
            output.display()
        ))
    })?;
    Ok(output.with_file_name(format!(
        ".{}.{}.limit.tmp",
        name.to_string_lossy(),
        std::process::id()
    )))
}

/// Кандидаты от лучшего к худшему. Сначала пробуем текущие настройки, потом
/// снижаем качество JPEG до 60, затем разрешение картинок и уже в конце
/// дополнительно снижаем качество на минимальном DPI. Порядок монотонный:
/// и качество, и DPI не растут, поэтому размер файла тоже не растёт.
fn size_limit_candidates(options: &BuildOptions, pages: &[PageRef]) -> (Vec<BuildOptions>, bool) {
    let image_dpis: Vec<f64> = pages
        .iter()
        .filter_map(|page| match page.source() {
            PageSource::Image(_) => Some(match page.dpi {
                Some(dpi) => f64::from(dpi),
                None => options.image_dpi as f64,
            }),
            PageSource::Pdf { .. } => None,
        })
        .collect();
    if image_dpis.is_empty() {
        return (
            vec![BuildOptions {
                output_dpi: None,
                ..*options
            }],
            false,
        );
    }

    let max_source = image_dpis.iter().copied().fold(0.0_f64, f64::max);
    let default_top = max_source as f32;
    let mut top_cap = options
        .output_dpi
        .map(|dpi| dpi.min(default_top))
        .unwrap_or(default_top);
    if top_cap <= 0.0 {
        top_cap = options.image_dpi;
    }

    let mut candidates = Vec::new();
    let mut push = |output_dpi: f32, jpeg_quality: u8| {
        let candidate = BuildOptions {
            output_dpi: Some(output_dpi),
            jpeg_quality,
            ..*options
        };
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    };

    let lower_caps: Vec<f32> = [
        1000.0, 800.0, 600.0, 500.0, 400.0, 300.0, 240.0, 200.0, 160.0, 120.0, 100.0, 72.0, 50.0,
    ]
    .into_iter()
    .filter(|cap| *cap < top_cap)
    .collect();
    let lowest_cap = lower_caps.last().copied().unwrap_or(top_cap);

    if options.compress_images {
        let top_q = options.jpeg_quality;
        let mid_q = top_q.min(60);
        let mut qualities = vec![top_q, 80, 70, 60];
        qualities.retain(|quality| *quality <= top_q && *quality >= mid_q && *quality >= 1);
        qualities.sort_unstable_by(|a, b| b.cmp(a));
        qualities.dedup();
        for quality in qualities {
            push(top_cap, quality);
        }
        for cap in &lower_caps {
            push(*cap, mid_q);
        }
        for quality in [50u8, 40, 30] {
            if quality < mid_q {
                push(lowest_cap, quality);
            }
        }
    } else {
        push(top_cap, options.jpeg_quality);
        for cap in &lower_caps {
            push(*cap, options.jpeg_quality);
        }
    }
    (candidates, true)
}

fn size_limit_error(
    limit_bytes: u64,
    candidate: BuildOptions,
    min_bytes: u64,
    has_images: bool,
) -> BuildError {
    let detail = if !has_images {
        "в списке только PDF-страницы, их размер этими настройками не уменьшить".to_owned()
    } else {
        let dpi = candidate.output_dpi.unwrap_or(0.0);
        if candidate.compress_images {
            format!("JPEG q={}, до {dpi:.0} DPI", candidate.jpeg_quality)
        } else {
            format!("без JPEG, до {dpi:.0} DPI")
        }
    };
    error(format!(
        "Не удалось уложиться в лимит {:.2} МБ: минимальный вариант {:.2} МБ ({}). Файл не изменён",
        limit_bytes as f64 / 1_048_576.0,
        min_bytes as f64 / 1_048_576.0,
        detail
    ))
}

/// Разбить список страниц на файлы по `pages_per_file` страниц.
///
/// Файлы называются `{prefix}-01.pdf`, `{prefix}-02.pdf` и лежат в `directory`.
/// Существующие файлы не перезаписываются: имена резервируются атомарно через
/// `create_new`, а не по отдельной проверке `exists`. Все части сначала
/// собираются во временные файлы; только после успешной сборки каждой части
/// имена резервируются и временные файлы переименовываются в итоговые. При
/// сбое на любом шаге созданные этим вызовом части и временные файлы
/// удаляются, поэтому недособранный набор не остаётся на диске.
pub fn split_pdf(
    pages: &[PageRef],
    options: &BuildOptions,
    directory: &Path,
    prefix: &str,
    pages_per_file: usize,
) -> Result<SplitReport, BuildError> {
    split_pdf_with_hooks(
        pages,
        options,
        directory,
        prefix,
        pages_per_file,
        || {},
        || {},
    )
}

/// Та же операция с двумя точками внедрения. Они нужны тестам: одна
/// воспроизводит появление целевого файла после быстрой проверки, другая —
/// сбой переименования после того, как часть файлов уже встала на место.
fn split_pdf_with_hooks(
    pages: &[PageRef],
    options: &BuildOptions,
    directory: &Path,
    prefix: &str,
    pages_per_file: usize,
    before_reserve: impl FnOnce(),
    before_publish: impl FnOnce(),
) -> Result<SplitReport, BuildError> {
    if pages.is_empty() {
        return Err(error("Нет страниц для разбиения"));
    }
    if pages_per_file == 0 {
        return Err(error("Число страниц в файле должно быть больше нуля"));
    }
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err(error("Укажите имя файлов"));
    }
    if prefix.contains('/') || prefix.contains('\\') || prefix == "." || prefix == ".." {
        return Err(error("Имя файлов не должно содержать разделители пути"));
    }
    if prefix.contains('\0') {
        return Err(error("Имя файлов содержит недопустимый символ"));
    }
    if !directory.is_dir() {
        return Err(error(format!(
            "Папка «{}» недоступна для записи",
            directory.display()
        )));
    }

    let part_count = pages.len().div_ceil(pages_per_file);
    let width = part_count.to_string().len().max(2);
    let outputs: Vec<PathBuf> = (0..part_count)
        .map(|part| directory.join(format!("{prefix}-{:0width$}.pdf", part + 1, width = width)))
        .collect();

    // Быстрая проверка ради понятной ошибки до тяжёлой сборки. Защита от
    // перезаписи находится ниже, в атомарном резервировании имён.
    for output in &outputs {
        if output.exists() {
            return Err(error(format!(
                "Файл «{}» уже существует — выберите другое имя или папку",
                output.display()
            )));
        }
    }

    let mut temps: Vec<PathBuf> = Vec::with_capacity(part_count);
    for (part_index, output) in outputs.iter().enumerate() {
        let start = part_index * pages_per_file;
        let end = (start + pages_per_file).min(pages.len());
        let tmp = temp_path(output)?;
        if let Err(e) = build_pdf(&pages[start..end], options, &tmp) {
            for temp in &temps {
                let _ = fs::remove_file(temp);
            }
            let _ = fs::remove_file(&tmp);
            return Err(error(format!(
                "Не удалось подготовить часть {} из {part_count}: {e}",
                part_index + 1
            )));
        }
        temps.push(tmp);
    }

    before_reserve();

    // Атомарно занимаем итоговые имена: `create_new` не перезапишет файл,
    // даже если он появился после проверки выше. Пустые файлы-заглушки
    // принадлежат этому вызову и на следующем шаге заменяются частями.
    let mut reserved: Vec<PathBuf> = Vec::with_capacity(part_count);
    for output in &outputs {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
        {
            Ok(_) => reserved.push(output.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                for path in &reserved {
                    let _ = fs::remove_file(path);
                }
                for temp in &temps {
                    let _ = fs::remove_file(temp);
                }
                return Err(error(format!(
                    "Файл «{}» уже существует — выберите другое имя или папку",
                    output.display()
                )));
            }
            Err(e) => {
                for path in &reserved {
                    let _ = fs::remove_file(path);
                }
                for temp in &temps {
                    let _ = fs::remove_file(temp);
                }
                return Err(error(format!(
                    "Не удалось создать файл «{}»: {e}",
                    output.display()
                )));
            }
        }
    }

    before_publish();

    for (index, (temp, output)) in temps.iter().zip(outputs.iter()).enumerate() {
        if let Err(e) = fs::rename(temp, output) {
            for temp in &temps[index..] {
                let _ = fs::remove_file(temp);
            }
            for path in &reserved {
                let _ = fs::remove_file(path);
            }
            return Err(error(format!(
                "Не удалось сохранить часть {} из {part_count}: {e}",
                index + 1
            )));
        }
    }

    let bytes = outputs
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|meta| meta.len())
        .sum();
    Ok(SplitReport {
        files: outputs,
        pages: pages.len(),
        bytes,
    })
}

fn temp_path(output: &Path) -> Result<PathBuf, BuildError> {
    let name = output.file_name().ok_or_else(|| {
        error(format!(
            "Некорректный путь сохранения: {}",
            output.display()
        ))
    })?;
    let temp_name = format!(".{}.{}.tmp", name.to_string_lossy(), std::process::id());
    Ok(output.with_file_name(temp_name))
}

/// Загруженный исходный PDF: документ и соответствие «номер страницы → объект».
struct SourcePdf {
    doc: Document,
    /// Ключ — номер страницы с единицы, как в lopdf.
    page_ids: BTreeMap<u32, ObjectId>,
}

impl SourcePdf {
    fn load(path: &Path) -> Result<Self, BuildError> {
        let doc = Document::load(path)
            .map_err(|e| error(format!("Не удалось открыть PDF «{}»: {e}", path.display())))?;
        if doc.is_encrypted() {
            return Err(error(format!(
                "PDF «{}» защищён паролем — такие файлы пока не поддерживаются",
                path.display()
            )));
        }
        let page_ids = doc.get_pages();
        if page_ids.is_empty() {
            return Err(error(format!("В файле «{}» нет страниц", path.display())));
        }
        Ok(Self { doc, page_ids })
    }
}

fn append_image_page(
    target: &mut Document,
    pages_id: ObjectId,
    path: &Path,
    page: &PageRef,
    options: &BuildOptions,
) -> Result<ObjectId, BuildError> {
    let image = open_image(path)?;
    let image = match page.crop {
        Some(crop) if !crop.is_full() => {
            let (width, height) = image.dimensions();
            let (x, y, width, height) = crop.pixel_box(width, height);
            image.crop_imm(x, y, width, height)
        }
        _ => image,
    };
    let image = rotate_image(image, page.rotation);
    let (source_width, source_height) = image.dimensions();
    if source_width == 0 || source_height == 0 {
        return Err(error(format!(
            "Нулевой размер изображения «{}»",
            path.display()
        )));
    }

    let source_dpi = match page.dpi {
        Some(0) => return Err(error("DPI страницы должно быть положительным числом")),
        Some(dpi) => f64::from(dpi),
        None => options.image_dpi as f64,
    };
    let width_pt = source_width as f64 * 72.0 / source_dpi;
    let height_pt = source_height as f64 * 72.0 / source_dpi;

    // Размер страницы остаётся прежним, а пиксели уменьшаются: так лимит
    // размера файла не меняет физический формат листа.
    let image = match options.output_dpi {
        Some(target_dpi) => {
            let target_dpi = f64::from(target_dpi);
            if target_dpi < source_dpi {
                let scale = target_dpi / source_dpi;
                let target_width = ((f64::from(source_width) * scale).round() as u32).max(1);
                let target_height = ((f64::from(source_height) * scale).round() as u32).max(1);
                if target_width < source_width || target_height < source_height {
                    image.resize(
                        target_width,
                        target_height,
                        image::imageops::FilterType::Lanczos3,
                    )
                } else {
                    image
                }
            } else {
                image
            }
        }
        None => image,
    };
    let (width, height) = image.dimensions();
    let rgb = flatten_to_rgb(&image);

    let image_stream = if options.compress_images {
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut bytes, options.jpeg_quality);
        encoder
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .map_err(|e| {
                error(format!(
                    "Не удалось сжать изображение «{}» в JPEG: {e}",
                    path.display()
                ))
            })?;
        Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => width as i64,
                "Height" => height as i64,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            bytes,
        )
    } else {
        let mut stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => width as i64,
                "Height" => height as i64,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            rgb,
        );
        stream
            .compress()
            .map_err(|e| error(format!("Не удалось сжать изображение: {e}")))?;
        stream
    };
    let image_id = target.add_object(image_stream);

    let content = format!("q\n{width_pt:.3} 0 0 {height_pt:.3} 0 0 cm\n/Im0 Do\nQ\n");
    let mut content_stream = Stream::new(dictionary! {}, content.into_bytes());
    content_stream
        .compress()
        .map_err(|e| error(format!("Не удалось сжать содержимое страницы: {e}")))?;
    let content_id = target.add_object(content_stream);

    let page_id = target.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![
            Object::Integer(0),
            Object::Integer(0),
            Object::Real(width_pt),
            Object::Real(height_pt),
        ],
        "Resources" => dictionary! {
            "XObject" => dictionary! {
                "Im0" => image_id,
            },
        },
        "Contents" => content_id,
    });
    Ok(page_id)
}

fn open_image(path: &Path) -> Result<DynamicImage, BuildError> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| error(format!("Не удалось открыть «{}»: {e}", path.display())))?
        .with_guessed_format()
        .map_err(|e| {
            error(format!(
                "Не удалось определить формат «{}»: {e}",
                path.display()
            ))
        })?;
    let image = reader
        .decode()
        .map_err(|e| error(format!("Не удалось декодировать «{}»: {e}", path.display())))?;
    Ok(image)
}

fn rotate_image(image: DynamicImage, degrees: u16) -> DynamicImage {
    match degrees % 360 {
        90 => image.rotate90(),
        180 => image.rotate180(),
        270 => image.rotate270(),
        _ => image,
    }
}

/// Привести изображение к RGB. Прозрачность накладывается на белый фон:
/// при печати и в большинстве просмотрщиков «ничего» — это лист бумаги.
fn flatten_to_rgb(image: &DynamicImage) -> Vec<u8> {
    if !image.color().has_alpha() {
        return image.to_rgb8().into_raw();
    }
    let rgba = image.to_rgba8();
    let mut rgb = Vec::with_capacity(rgba.width() as usize * rgba.height() as usize * 3);
    for pixel in rgba.pixels() {
        let alpha = pixel[3] as u16;
        for channel in 0..3 {
            let value = (pixel[channel] as u16 * alpha + 255 * (255 - alpha)) / 255;
            rgb.push(value as u8);
        }
    }
    rgb
}

/// Скопировать одну страницу из исходного PDF в целевой документ.
///
/// Копируются только объекты, достижимые со страницы. Страница получает
/// собственные (уже разрешённые) `MediaBox`, `CropBox`, `Resources` и `Rotate`,
/// а ссылки внутри переносятся с новой нумерацией объектов.
fn copy_pdf_page(
    target: &mut Document,
    pages_id: ObjectId,
    source: &Document,
    source_page_id: ObjectId,
    rotation: u16,
    source_path: &Path,
    source_page_number: u32,
) -> Result<ObjectId, BuildError> {
    let mut page_dict = materialize_inherited(source, source_page_id, source_path)?;
    // MediaBox может отсутствовать, быть null или ссылкой на null — по
    // ISO 32000-1 это одно и то же. Без корректного массива из четырёх
    // чисел с ненулевой площадью страницу нельзя безопасно перенести.
    if !page_dict
        .get(b"MediaBox")
        .is_ok_and(|object| is_valid_media_box(source, object))
    {
        return Err(error(format!(
            "У страницы {} файла «{}» нет корректного MediaBox — файл повреждён",
            source_page_number,
            source_path.display()
        )));
    }

    let source_rotate = page_dict
        .get(b"Rotate")
        .ok()
        .and_then(|object| resolve_integer(source, object))
        .unwrap_or(0);
    let total_rotate = (source_rotate + rotation as i64).rem_euclid(360);

    // Объекты, которые сознательно не переносим. Аннотации ссылаются на
    // оформление, формы и дерево структуры — без отдельной поддержки они
    // превращаются в битые ссылки. Thumb — устаревшая миниатюра, лишний вес.
    for key in [b"Parent".as_slice(), b"Annots", b"StructParents", b"Thumb"] {
        page_dict.remove(key);
    }

    let new_page_id = target.new_object_id();
    let mut id_map: HashMap<ObjectId, ObjectId> = HashMap::new();
    id_map.insert(source_page_id, new_page_id);

    let mut copied = deep_copy_object(
        &Object::Dictionary(page_dict),
        source,
        target,
        &mut id_map,
        source_path,
    )?;
    let copied_dict = copied
        .as_dict_mut()
        .map_err(|e| error(format!("Внутренняя ошибка копирования страницы: {e}")))?;
    copied_dict.set("Parent", Object::Reference(pages_id));
    if total_rotate != 0 {
        copied_dict.set("Rotate", Object::Integer(total_rotate));
    } else {
        copied_dict.remove(b"Rotate");
    }

    target.objects.insert(new_page_id, copied);
    Ok(new_page_id)
}

/// Разрешить наследуемые атрибуты страницы (ISO 32000-1, 7.7.3.4).
fn materialize_inherited(
    source: &Document,
    page_id: ObjectId,
    source_path: &Path,
) -> Result<Dictionary, BuildError> {
    let mut page = source
        .get_dictionary(page_id)
        .map_err(|e| {
            error(format!(
                "Не удалось прочитать страницу в «{}»: {e}",
                source_path.display()
            ))
        })?
        .clone();

    let mut current = page
        .get(b"Parent")
        .ok()
        .and_then(|object| resolve_dict(source, object))
        .cloned();

    let mut depth = 0;
    while let Some(parent) = current {
        depth += 1;
        if depth > 64 {
            return Err(error(format!(
                "Слишком глубокое дерево страниц в «{}» — файл повреждён",
                source_path.display()
            )));
        }
        for key in [b"MediaBox".as_slice(), b"CropBox", b"Resources", b"Rotate"] {
            if is_absent(source, &page, key)
                && let Ok(value) = parent.get(key)
                && !matches!(resolve_object(source, value), None | Some(Object::Null))
            {
                page.set(key.to_vec(), value.clone());
            }
        }
        current = parent
            .get(b"Parent")
            .ok()
            .and_then(|object| resolve_dict(source, object))
            .cloned();
    }

    Ok(page)
}

fn resolve_dict<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    match object {
        Object::Reference(id) => doc.get_object(*id).ok().and_then(|o| o.as_dict().ok()),
        other => other.as_dict().ok(),
    }
}

/// Разрешить ссылку на объект (одна ступень). `None` — ссылка битая.
fn resolve_object<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    match object {
        Object::Reference(id) => doc.get_object(*id).ok(),
        other => Some(other),
    }
}

/// Ключ отсутствует или равен null (в том числе через ссылку). По
/// ISO 32000-1 значение null в словаре эквивалентно отсутствующему ключу.
fn is_absent(doc: &Document, dictionary: &Dictionary, key: &[u8]) -> bool {
    match dictionary.get(key) {
        Ok(object) => matches!(resolve_object(doc, object), None | Some(Object::Null)),
        Err(_) => true,
    }
}

fn resolve_number(doc: &Document, object: &Object) -> Option<f64> {
    match resolve_object(doc, object)? {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) => Some(*value),
        _ => None,
    }
}

/// MediaBox — массив из четырёх чисел с ненулевой площадью.
fn is_valid_media_box(doc: &Document, object: &Object) -> bool {
    let Some(Object::Array(items)) = resolve_object(doc, object) else {
        return false;
    };
    if items.len() != 4 {
        return false;
    }
    let mut numbers = [0.0f64; 4];
    for (slot, item) in numbers.iter_mut().zip(items) {
        match resolve_number(doc, item) {
            Some(value) => *slot = value,
            None => return false,
        }
    }
    let width = (numbers[2] - numbers[0]).abs();
    let height = (numbers[3] - numbers[1]).abs();
    width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()
}

fn resolve_integer(doc: &Document, object: &Object) -> Option<i64> {
    let resolved = match object {
        Object::Reference(id) => doc.get_object(*id).ok()?,
        other => other,
    };
    match resolved {
        Object::Integer(value) => Some(*value),
        Object::Real(value) => Some(*value as i64),
        _ => None,
    }
}

/// Глубокое копирование объекта с перенумерацией ссылок.
fn deep_copy_object(
    object: &Object,
    source: &Document,
    target: &mut Document,
    id_map: &mut HashMap<ObjectId, ObjectId>,
    source_path: &Path,
) -> Result<Object, BuildError> {
    match object {
        Object::Reference(old_id) => {
            let new_id = if let Some(id) = id_map.get(old_id) {
                *id
            } else {
                let new_id = target.new_object_id();
                id_map.insert(*old_id, new_id);
                let source_object = source.get_object(*old_id).map_err(|e| {
                    error(format!(
                        "Битая ссылка {:?} в «{}»: {e}",
                        old_id,
                        source_path.display()
                    ))
                })?;
                let copied = deep_copy_object(source_object, source, target, id_map, source_path)?;
                target.objects.insert(new_id, copied);
                new_id
            };
            Ok(Object::Reference(new_id))
        }
        Object::Array(array) => {
            let mut copied = Vec::with_capacity(array.len());
            for item in array {
                copied.push(deep_copy_object(item, source, target, id_map, source_path)?);
            }
            Ok(Object::Array(copied))
        }
        Object::Dictionary(dictionary) => {
            let mut copied = Dictionary::new();
            for (key, value) in dictionary.iter() {
                copied.set(
                    key.clone(),
                    deep_copy_object(value, source, target, id_map, source_path)?,
                );
            }
            Ok(Object::Dictionary(copied))
        }
        Object::Stream(stream) => {
            let mut copied = stream.clone();
            let mut dictionary = Dictionary::new();
            for (key, value) in stream.dict.iter() {
                dictionary.set(
                    key.clone(),
                    deep_copy_object(value, source, target, id_map, source_path)?,
                );
            }
            copied.dict = dictionary;
            Ok(Object::Stream(copied))
        }
        other => Ok(other.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("pdf-stitch-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn box_array(media_box: [i64; 4]) -> Vec<Object> {
        media_box
            .iter()
            .map(|value| Object::Integer(*value))
            .collect()
    }

    /// Создать одностраничный PDF; `setup_page` и `setup_pages` добавляют
    /// нужные ключи на страницу и на узел Pages соответственно.
    fn make_pdf_with(
        path: &Path,
        setup_page: impl FnOnce(&mut Dictionary),
        setup_pages: impl FnOnce(&mut Dictionary),
    ) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
        };
        setup_page(&mut page);
        let page_id = doc.add_object(page);
        let mut pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1i64,
        };
        setup_pages(&mut pages);
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    fn make_pdf(path: &Path, media_box: [i64; 4], inherited: bool, rotate: i64) {
        make_pdf_with(
            path,
            move |page| {
                if !inherited {
                    page.set("MediaBox", box_array(media_box));
                }
                if rotate != 0 {
                    page.set("Rotate", Object::Integer(rotate));
                }
            },
            move |pages| {
                if inherited {
                    // MediaBox лежит на узле Pages, а не на самой странице.
                    pages.set("MediaBox", box_array(media_box));
                }
            },
        );
    }

    fn page_box_values(doc: &Document, key: &[u8]) -> Vec<i64> {
        let page_id = *doc.get_pages().values().next().unwrap();
        let value = doc.get_dictionary(page_id).unwrap().get(key).unwrap();
        let array = match value {
            Object::Reference(id) => doc.get_object(*id).unwrap().as_array().unwrap(),
            other => other.as_array().unwrap(),
        };
        array.iter().map(|item| item.as_i64().unwrap()).collect()
    }

    #[test]
    fn inherited_media_box_is_copied_to_page() {
        let dir = unique_dir("inherit");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf(&source, [0, 0, 200, 300], true, 0);

        let pages = vec![PageRef::pdf(&source, 0)];
        build_pdf(&pages, &BuildOptions::default(), &output).unwrap();

        let doc = Document::load(&output).unwrap();
        let page_ids = doc.get_pages();
        assert_eq!(page_ids.len(), 1);
        let page = doc
            .get_dictionary(*page_ids.values().next().unwrap())
            .unwrap();
        let media_box = page.get(b"MediaBox").unwrap().as_array().unwrap();
        let values: Vec<i64> = media_box
            .iter()
            .map(|item| match item {
                Object::Integer(value) => *value,
                _ => panic!("ожидался Integer"),
            })
            .collect();
        assert_eq!(values, vec![0, 0, 200, 300]);
    }

    #[test]
    fn page_rotation_is_accumulated() {
        let dir = unique_dir("rotate");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf(&source, [0, 0, 100, 100], false, 90);

        let mut page = PageRef::pdf(&source, 0);
        page.rotate_cw();
        let out = build_pdf(&[page], &BuildOptions::default(), &output).unwrap();
        assert_eq!(out.pages, 1);

        let doc = Document::load(&output).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        assert_eq!(page.get(b"Rotate").unwrap().as_i64().unwrap(), 180);
    }

    #[test]
    fn multiple_sources_keep_order_and_count() {
        let dir = unique_dir("order");
        let first = dir.join("first.pdf");
        let second = dir.join("second.pdf");
        let output = dir.join("out.pdf");
        make_pdf(&first, [0, 0, 100, 100], false, 0);
        make_pdf(&second, [0, 0, 200, 200], true, 0);

        let pages = vec![PageRef::pdf(&second, 0), PageRef::pdf(&first, 0)];
        let out = build_pdf(&pages, &BuildOptions::default(), &output).unwrap();
        assert_eq!(out.pages, 2);

        let doc = Document::load(&output).unwrap();
        let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
        let first_box = doc
            .get_dictionary(page_ids[0])
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        let second_box = doc
            .get_dictionary(page_ids[1])
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        let max = |array: &[Object]| match &array[2] {
            Object::Integer(value) => *value,
            _ => 0,
        };
        assert_eq!(max(first_box), 200);
        assert_eq!(max(second_box), 100);
    }

    #[test]
    fn image_page_uses_dpi_and_rotation() {
        let dir = unique_dir("image");
        let image_path = dir.join("page.png");
        let image = RgbImage::from_pixel(100, 50, Rgb([255, 0, 0]));
        image.save(&image_path).unwrap();
        let output = dir.join("out.pdf");

        let mut page = PageRef::image(&image_path);
        page.rotate_cw();
        let options = BuildOptions {
            image_dpi: 72.0,
            compress_images: false,
            ..Default::default()
        };
        build_pdf(&[page], &options, &output).unwrap();

        let doc = Document::load(&output).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        let box_array = page.get(b"MediaBox").unwrap().as_array().unwrap();
        // 100x50 пикселей при 72 dpi — это 100x50 pt; после поворота 50x100.
        assert_eq!(box_array[2].as_float().unwrap(), 50.0);
        assert_eq!(box_array[3].as_float().unwrap(), 100.0);
        assert!(page.get(b"Rotate").is_err());
    }

    #[test]
    fn page_dpi_overrides_global_dpi() {
        let dir = unique_dir("page-dpi");
        let image_path = dir.join("page.png");
        RgbImage::from_pixel(300, 150, Rgb([0, 0, 255]))
            .save(&image_path)
            .unwrap();
        let output = dir.join("out.pdf");

        // Общий DPI — 72, но у страницы явно 300: 300x150 пикселей при 300 dpi
        // дают 72x36 pt, а не 300x150 pt.
        let page = PageRef::image(&image_path).with_dpi(300);
        let options = BuildOptions {
            image_dpi: 72.0,
            compress_images: false,
            ..Default::default()
        };
        build_pdf(&[page], &options, &output).unwrap();

        let doc = Document::load(&output).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        let box_array = page.get(b"MediaBox").unwrap().as_array().unwrap();
        assert_eq!(box_array[2].as_float().unwrap(), 72.0);
        assert_eq!(box_array[3].as_float().unwrap(), 36.0);
    }

    #[test]
    fn crop_on_pdf_page_is_rejected() {
        let dir = unique_dir("pdf-crop");
        let source = dir.join("source.pdf");
        make_pdf(&source, [0, 0, 200, 300], false, 0);
        let mut page = PageRef::pdf(&source, 0);
        page.crop = Some(crate::model::CropRect::from_fractions(0.0, 0.0, 0.5, 1.0));
        let output = dir.join("out.pdf");
        let error = build_pdf(&[page], &BuildOptions::default(), &output).unwrap_err();
        assert!(error.to_string().contains("Кадрирование"), "{error}");
        assert!(!output.exists());
    }

    #[test]
    fn image_crop_shrinks_page_and_keeps_dpi() {
        let dir = unique_dir("crop");
        let image_path = dir.join("page.png");
        RgbImage::from_pixel(100, 100, Rgb([0, 128, 0]))
            .save(&image_path)
            .unwrap();
        let output = dir.join("out.pdf");

        let mut page = PageRef::image(&image_path);
        page.crop = Some(crate::model::CropRect::from_fractions(0.0, 0.0, 0.5, 1.0));
        page.rotate_cw();
        let options = BuildOptions {
            image_dpi: 72.0,
            compress_images: false,
            ..Default::default()
        };
        build_pdf(&[page], &options, &output).unwrap();

        let doc = Document::load(&output).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        let box_array = page.get(b"MediaBox").unwrap().as_array().unwrap();
        // Кадр 50x100 пикселей при 72 dpi, затем поворот — 100x50 pt.
        assert_eq!(box_array[2].as_float().unwrap(), 100.0);
        assert_eq!(box_array[3].as_float().unwrap(), 50.0);
    }

    #[test]
    fn empty_list_is_an_error() {
        let output = std::env::temp_dir().join("pdf-stitch-empty.pdf");
        assert!(build_pdf(&[], &BuildOptions::default(), &output).is_err());
    }

    #[test]
    fn count_pages_rejects_missing_file() {
        assert!(pdf_page_count(Path::new("/nonexistent/pdf-stitch.pdf")).is_err());
    }

    #[test]
    fn inherited_attributes_are_resolved_and_rotation_is_added() {
        let dir = unique_dir("attributes");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf_with(
            &source,
            |_| {},
            |pages| {
                pages.set("MediaBox", box_array([0, 0, 200, 300]));
                pages.set("CropBox", box_array([10, 20, 110, 220]));
                pages.set("Rotate", Object::Integer(90));
                pages.set("Resources", Object::Dictionary(dictionary! {}));
            },
        );

        let mut page = PageRef::pdf(&source, 0);
        page.rotate_cw();
        build_pdf(&[page], &BuildOptions::default(), &output).unwrap();

        let doc = Document::load(&output).unwrap();
        assert_eq!(page_box_values(&doc, b"MediaBox"), vec![0, 0, 200, 300]);
        assert_eq!(page_box_values(&doc, b"CropBox"), vec![10, 20, 110, 220]);
        let page_id = *doc.get_pages().values().next().unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        assert_eq!(page.get(b"Rotate").unwrap().as_i64().unwrap(), 180);
        assert!(page.get(b"Resources").is_ok());
    }

    #[test]
    fn missing_media_box_is_an_error() {
        let dir = unique_dir("no-box");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf_with(&source, |_| {}, |_| {});

        let error = build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("MediaBox"), "{error}");
        assert!(!output.exists());
    }

    #[test]
    fn null_media_box_means_absent_and_is_inherited() {
        let dir = unique_dir("null-inherit");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf_with(
            &source,
            |page| {
                page.set("MediaBox", Object::Null);
            },
            |pages| {
                pages.set("MediaBox", box_array([0, 0, 150, 150]));
            },
        );

        build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap();
        let doc = Document::load(&output).unwrap();
        assert_eq!(page_box_values(&doc, b"MediaBox"), vec![0, 0, 150, 150]);
    }

    #[test]
    fn null_only_media_box_is_an_error() {
        let dir = unique_dir("null-box");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf_with(
            &source,
            |_| {},
            |pages| {
                pages.set("MediaBox", Object::Null);
            },
        );

        let error = build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("MediaBox"), "{error}");
    }

    #[test]
    fn zero_area_media_box_is_an_error() {
        let dir = unique_dir("zero-box");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf_with(
            &source,
            |page| {
                page.set("MediaBox", box_array([0, 0, 0, 100]));
            },
            |_| {},
        );

        let error = build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("корректного MediaBox"), "{error}");
    }

    #[test]
    fn broken_reference_is_an_error() {
        let dir = unique_dir("broken-ref");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_pdf_with(
            &source,
            |page| {
                page.set("MediaBox", box_array([0, 0, 100, 100]));
                page.set("Contents", Object::Reference((9999, 0)));
            },
            |_| {},
        );

        let error = build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("Битая ссылка"), "{error}");
        assert!(!output.exists());
    }

    #[test]
    fn encrypted_pdf_is_rejected() {
        let dir = unique_dir("encrypted");
        let source = dir.join("source.pdf");
        make_pdf(&source, [0, 0, 100, 100], false, 0);

        let mut doc = Document::load(&source).unwrap();
        let encrypt_id = doc.add_object(dictionary! { "Filter" => "Standard" });
        doc.trailer.set("Encrypt", Object::Reference(encrypt_id));
        doc.save(&source).unwrap();

        let error = pdf_page_count(&source).unwrap_err();
        assert!(error.contains("паролем"), "{error}");
        let output = dir.join("out.pdf");
        let error = build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("паролем"), "{error}");
        assert!(!output.exists());
    }

    #[test]
    fn failed_build_keeps_existing_output_and_removes_temp() {
        let dir = unique_dir("keep-old");
        let output = dir.join("out.pdf");
        fs::write(&output, b"OLD-RESULT").unwrap();

        let missing = dir.join("missing.png");
        let error = build_pdf(
            &[PageRef::image(&missing)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("Не удалось открыть"), "{error}");
        assert_eq!(fs::read(&output).unwrap(), b"OLD-RESULT");
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn successful_build_replaces_existing_output() {
        let dir = unique_dir("replace");
        let source = dir.join("source.pdf");
        make_pdf(&source, [0, 0, 100, 100], false, 0);
        let output = dir.join("out.pdf");
        fs::write(&output, b"OLD-RESULT").unwrap();

        build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap();
        assert!(fs::read(&output).unwrap().starts_with(b"%PDF"));
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn failed_rename_keeps_old_output_and_removes_temp() {
        let dir = unique_dir("rename-fail");
        let source = dir.join("source.pdf");
        make_pdf(&source, [0, 0, 100, 100], false, 0);

        // Цель — существующий непустой каталог: сборка доходит до записи
        // временного файла, а rename файла поверх каталога обязан упасть.
        let output = dir.join("target.pdf");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("marker"), b"OLD").unwrap();

        let error = build_pdf(
            &[PageRef::pdf(&source, 0)],
            &BuildOptions::default(),
            &output,
        )
        .unwrap_err();
        assert!(error.0.contains("Не удалось записать"), "{error}");
        assert_eq!(fs::read(output.join("marker")).unwrap(), b"OLD");
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    /// Страница, у которой MediaBox/CropBox/Rotate — null через ссылку, а
    /// значения лежат на узле Pages, причём MediaBox и CropBox — тоже
    /// косвенные ссылки на массивы.
    fn make_indirect_pdf(path: &Path) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let media_box_id = doc.add_object(Object::Array(box_array([0, 0, 300, 300])));
        let crop_box_id = doc.add_object(Object::Array(box_array([10, 20, 110, 220])));
        let null_id = doc.add_object(Object::Null);

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "MediaBox" => Object::Reference(null_id),
            "CropBox" => Object::Reference(null_id),
            "Rotate" => Object::Reference(null_id),
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1i64,
                "MediaBox" => Object::Reference(media_box_id),
                "CropBox" => Object::Reference(crop_box_id),
                "Rotate" => Object::Integer(180),
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    #[test]
    fn indirect_null_means_absent_and_references_are_resolved() {
        let dir = unique_dir("indirect");
        let source = dir.join("source.pdf");
        let output = dir.join("out.pdf");
        make_indirect_pdf(&source);

        let mut page = PageRef::pdf(&source, 0);
        page.rotate_cw();
        build_pdf(&[page], &BuildOptions::default(), &output).unwrap();

        let doc = Document::load(&output).unwrap();
        assert_eq!(page_box_values(&doc, b"MediaBox"), vec![0, 0, 300, 300]);
        assert_eq!(page_box_values(&doc, b"CropBox"), vec![10, 20, 110, 220]);
        let page_id = *doc.get_pages().values().next().unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        assert_eq!(page.get(b"Rotate").unwrap().as_i64().unwrap(), 270);
    }

    #[test]
    fn split_writes_numbered_parts_and_reports_totals() {
        let dir = unique_dir("split");
        let mut pages = Vec::new();
        for index in 0..5 {
            let path = dir.join(format!("page-{index}.png"));
            RgbImage::from_pixel(40, 40, Rgb([index * 40, 80, 160]))
                .save(&path)
                .unwrap();
            pages.push(PageRef::image(path));
        }
        let options = BuildOptions {
            compress_images: false,
            ..Default::default()
        };

        let report = split_pdf(&pages, &options, &dir, "часть", 3).unwrap();
        assert_eq!(report.pages, 5);
        assert_eq!(report.files.len(), 2);
        assert_eq!(
            report.files,
            vec![dir.join("часть-01.pdf"), dir.join("часть-02.pdf")]
        );
        assert_eq!(pdf_page_count(&report.files[0]).unwrap(), 3);
        assert_eq!(pdf_page_count(&report.files[1]).unwrap(), 2);
        assert!(report.bytes > 0);
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);

        // Существующие части не перезаписываются.
        let error = split_pdf(&pages, &options, &dir, "часть", 3).unwrap_err();
        assert!(error.0.contains("уже существует"), "{error}");
        assert_eq!(pdf_page_count(&report.files[0]).unwrap(), 3);
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn split_failure_removes_partial_parts_and_temps() {
        let dir = unique_dir("split-fail");
        let first = dir.join("first.png");
        let second = dir.join("second.png");
        RgbImage::from_pixel(40, 40, Rgb([255, 0, 0]))
            .save(&first)
            .unwrap();
        RgbImage::from_pixel(40, 40, Rgb([0, 255, 0]))
            .save(&second)
            .unwrap();
        let pages = vec![
            PageRef::image(&first),
            PageRef::image(&second),
            PageRef::image(dir.join("missing.png")),
        ];

        // Первая часть (две картинки) собирается, вторая падает на
        // отсутствующем файле — на диске не должно остаться ни одной части.
        let error = split_pdf(&pages, &BuildOptions::default(), &dir, "часть", 2).unwrap_err();
        assert!(error.0.contains("часть 2"), "{error}");
        assert!(!dir.join("часть-01.pdf").exists());
        assert!(!dir.join("часть-02.pdf").exists());
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn split_race_rolls_back_and_keeps_existing_target() {
        let dir = unique_dir("split-race");
        let mut pages = Vec::new();
        for index in 0..4 {
            let path = dir.join(format!("page-{index}.png"));
            RgbImage::from_pixel(40, 40, Rgb([20, 40, 60]))
                .save(&path)
                .unwrap();
            pages.push(PageRef::image(path));
        }
        let target = dir.join("часть-02.pdf");
        let race_target = target.clone();

        // Имитируем гонку: вторая часть появляется уже после быстрой
        // проверки и сборки, но до атомарного резервирования имён.
        let error = split_pdf_with_hooks(
            &pages,
            &BuildOptions::default(),
            &dir,
            "часть",
            2,
            move || {
                fs::write(&race_target, b"RACE").unwrap();
            },
            || {},
        )
        .unwrap_err();
        assert!(error.0.contains("уже существует"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"RACE");
        // Заглушка первой части убрана, временные файлы — тоже.
        assert!(!dir.join("часть-01.pdf").exists());
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn split_rename_failure_after_first_part_rolls_back_everything() {
        let dir = unique_dir("split-rename-fail");
        let mut pages = Vec::new();
        for index in 0..4 {
            let path = dir.join(format!("page-{index}.png"));
            RgbImage::from_pixel(40, 40, Rgb([60, 80, 100]))
                .save(&path)
                .unwrap();
            pages.push(PageRef::image(path));
        }
        let second_output = dir.join("часть-02.pdf");
        let second_temp = temp_path(&second_output).unwrap();

        // После резервирования имён удаляем временный файл второй части:
        // первая часть успеет переименоваться, вторая упадёт с ошибкой.
        let error = split_pdf_with_hooks(
            &pages,
            &BuildOptions::default(),
            &dir,
            "часть",
            2,
            || {},
            move || {
                fs::remove_file(&second_temp).unwrap();
            },
        )
        .unwrap_err();
        assert!(error.0.contains("часть 2"), "{error}");
        assert!(!dir.join("часть-01.pdf").exists());
        assert!(!second_output.exists());
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    fn noisy_image(width: u32, height: u32) -> RgbImage {
        RgbImage::from_fn(width, height, |x, y| {
            Rgb([
                ((x * 7 + y * 3) % 256) as u8,
                ((x * 5 + y * 11) % 256) as u8,
                ((x * 13 + y * 2) % 256) as u8,
            ])
        })
    }

    fn embedded_image_size(doc: &Document, page_id: ObjectId) -> (i64, i64) {
        let page = doc.get_dictionary(page_id).unwrap();
        let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
        let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
        let image_id = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
        let image = doc.get_object(image_id).unwrap().as_stream().unwrap();
        (
            image.dict.get(b"Width").unwrap().as_i64().unwrap(),
            image.dict.get(b"Height").unwrap().as_i64().unwrap(),
        )
    }

    #[test]
    fn output_dpi_downscales_image_and_keeps_page_box() {
        let dir = unique_dir("output-dpi");
        let image_path = dir.join("page.png");
        RgbImage::from_pixel(400, 200, Rgb([40, 80, 120]))
            .save(&image_path)
            .unwrap();
        let output = dir.join("out.pdf");

        let page = PageRef::image(&image_path).with_dpi(200);
        let options = BuildOptions {
            output_dpi: Some(100.0),
            compress_images: false,
            ..Default::default()
        };
        build_pdf(&[page], &options, &output).unwrap();

        let doc = Document::load(&output).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let box_array = doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        // 400x200 при 200 dpi — по-прежнему 144x72 pt.
        assert_eq!(box_array[2].as_float().unwrap(), 144.0);
        assert_eq!(box_array[3].as_float().unwrap(), 72.0);
        // А пикселей в картинке стало вдвое меньше.
        assert_eq!(embedded_image_size(&doc, page_id), (200, 100));
    }

    #[test]
    fn limited_build_fits_and_reports_parameters() {
        let dir = unique_dir("limited-ok");
        let image_path = dir.join("page.png");
        noisy_image(400, 300).save(&image_path).unwrap();
        let page = PageRef::image(&image_path).with_dpi(300);
        let output = dir.join("out.pdf");
        let limit = 10 * 1_048_576;

        let report = build_pdf_limited(&[page], &BuildOptions::default(), &output, limit).unwrap();
        assert!(report.has_images);
        assert_eq!(report.pages, 1);
        assert_eq!(report.output_dpi, Some(300.0));
        assert_eq!(report.jpeg_quality, Some(88));
        assert!(report.compress_images);
        assert_eq!(report.attempts, 1);
        assert!(report.bytes <= limit);
        assert_eq!(fs::metadata(&output).unwrap().len(), report.bytes);
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn limited_build_reduces_quality_when_needed() {
        let dir = unique_dir("limited-quality");
        let image_path = dir.join("page.png");
        noisy_image(600, 450).save(&image_path).unwrap();
        let page = PageRef::image(&image_path).with_dpi(300);
        let options = BuildOptions::default();
        let baseline = dir.join("baseline.pdf");
        let base = build_pdf(std::slice::from_ref(&page), &options, &baseline).unwrap();

        let output = dir.join("limited.pdf");
        let limit = base.bytes - 1;
        let report =
            build_pdf_limited(std::slice::from_ref(&page), &options, &output, limit).unwrap();
        assert!(report.bytes <= limit);
        assert!(report.attempts > 1, "лимит должен был потребовать подбора");
        assert!(
            report.jpeg_quality.unwrap_or(88) < 88 || report.output_dpi.unwrap_or(300.0) < 300.0,
            "параметры не изменились: {:?}",
            report
        );
        assert_eq!(fs::metadata(&output).unwrap().len(), report.bytes);
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn limited_build_failure_keeps_existing_output_and_cleans_up() {
        let dir = unique_dir("limited-fail");
        let image_path = dir.join("page.png");
        noisy_image(300, 200).save(&image_path).unwrap();
        let page = PageRef::image(&image_path).with_dpi(300);
        let output = dir.join("out.pdf");
        build_pdf(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &output,
        )
        .unwrap();
        let old = fs::read(&output).unwrap();

        let error = build_pdf_limited(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &output,
            1,
        )
        .unwrap_err();
        assert!(error.0.contains("лимит"), "{error}");
        assert!(error.0.contains("Файл не изменён"), "{error}");
        assert_eq!(fs::read(&output).unwrap(), old);
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn limited_build_without_images_reports_pdf_only() {
        let dir = unique_dir("limited-pdf");
        let source = dir.join("source.pdf");
        make_pdf(&source, [0, 0, 200, 300], false, 0);
        let page = PageRef::pdf(&source, 0);
        let output = dir.join("out.pdf");

        let report = build_pdf_limited(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &output,
            10 * 1_048_576,
        )
        .unwrap();
        assert!(!report.has_images);
        assert_eq!(report.output_dpi, None);
        assert_eq!(report.jpeg_quality, None);
        assert!(report.bytes <= 10 * 1_048_576);

        let error = build_pdf_limited(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &output,
            1,
        )
        .unwrap_err();
        assert!(error.0.contains("PDF-страницы"), "{error}");
        assert!(!dir_has_temp(&dir), "временный файл остался в {:?}", dir);
    }

    #[test]
    fn split_validates_arguments() {
        let dir = unique_dir("split-args");
        let page = PageRef::image(dir.join("page.png"));

        let error = split_pdf(&[], &BuildOptions::default(), &dir, "часть", 1).unwrap_err();
        assert!(error.0.contains("Нет страниц"), "{error}");

        let error = split_pdf(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &dir,
            "часть",
            0,
        )
        .unwrap_err();
        assert!(error.0.contains("больше нуля"), "{error}");

        let error = split_pdf(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &dir,
            "  ",
            1,
        )
        .unwrap_err();
        assert!(error.0.contains("Укажите имя"), "{error}");

        let error = split_pdf(
            std::slice::from_ref(&page),
            &BuildOptions::default(),
            &dir,
            "a/b",
            1,
        )
        .unwrap_err();
        assert!(error.0.contains("разделители пути"), "{error}");

        let missing = PageRef::image(dir.join("missing.png"));
        let error = split_pdf(&[missing], &BuildOptions::default(), &dir, "часть", 1).unwrap_err();
        assert!(error.0.contains("часть 1"), "{error}");
        assert!(!dir.join("часть-01.pdf").exists());
    }

    fn dir_has_temp(dir: &Path) -> bool {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
    }
}
