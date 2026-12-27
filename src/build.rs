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
#[derive(Clone, Copy, Debug)]
pub struct BuildOptions {
    /// DPI изображений: сколько пикселей приходится на дюйм бумаги.
    /// Для сканов обычно 300, для фото — 150. По умолчанию 150.
    pub image_dpi: f32,
    /// Качество JPEG для изображений (1..=100).
    pub jpeg_quality: u8,
    /// Сжимать изображения в JPEG. `false` — хранить RGB без потерь (Flate).
    pub compress_images: bool,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            image_dpi: 150.0,
            jpeg_quality: 88,
            compress_images: true,
        }
    }
}

/// Краткий отчёт об успешной сборке.
#[derive(Clone, Debug)]
pub struct BuildReport {
    pub pages: usize,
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
    if !(options.image_dpi.is_finite() && options.image_dpi > 0.0) {
        return Err(error("DPI должно быть положительным числом"));
    }
    if !(1..=100).contains(&options.jpeg_quality) {
        return Err(error("Качество JPEG должно быть в диапазоне 1..100"));
    }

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

    if let Err(e) = fs::rename(&tmp_path, output) {
        // На Windows rename не заменяет существующий файл. Удаляем старый
        // только после того, как новый уже полностью записан.
        if output.exists() {
            fs::remove_file(output).map_err(|remove_err| {
                let _ = fs::remove_file(&tmp_path);
                error(format!(
                    "Не удалось заменить «{}»: {e}; удаление старого файла тоже не удалось: {remove_err}",
                    output.display()
                ))
            })?;
            fs::rename(&tmp_path, output).map_err(|rename_err| {
                let _ = fs::remove_file(&tmp_path);
                error(format!(
                    "Не удалось записать «{}»: {rename_err}",
                    output.display()
                ))
            })?;
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(error(format!(
                "Не удалось записать «{}»: {e}",
                output.display()
            )));
        }
    }

    let bytes = fs::metadata(output)
        .map(|meta| meta.len())
        .unwrap_or_default();
    Ok(BuildReport {
        pages: total_pages,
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
    let image = rotate_image(image, page.rotation);
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err(error(format!(
            "Нулевой размер изображения «{}»",
            path.display()
        )));
    }

    let rgb = flatten_to_rgb(&image);
    let dpi = options.image_dpi as f64;
    let width_pt = width as f64 * 72.0 / dpi;
    let height_pt = height as f64 * 72.0 / dpi;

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
    if page_dict.get(b"MediaBox").is_err() {
        return Err(error(format!(
            "У страницы {} файла «{}» нет MediaBox — файл повреждён",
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
            if !page.has(key)
                && let Ok(value) = parent.get(key)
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

    fn make_pdf(path: &Path, media_box: [i64; 4], inherited: bool, rotate: i64) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
        };
        if !inherited {
            page.set(
                "MediaBox",
                vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(media_box[2]),
                    Object::Integer(media_box[3]),
                ],
            );
        }
        if rotate != 0 {
            page.set("Rotate", Object::Integer(rotate));
        }
        let page_id = doc.add_object(page);
        let mut pages = dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1i64,
        };
        if inherited {
            // MediaBox лежит на узле Pages, а не на самой странице.
            pages.set(
                "MediaBox",
                vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(media_box[2]),
                    Object::Integer(media_box[3]),
                ],
            );
        }
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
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
    fn empty_list_is_an_error() {
        let output = std::env::temp_dir().join("pdf-stitch-empty.pdf");
        assert!(build_pdf(&[], &BuildOptions::default(), &output).is_err());
    }

    #[test]
    fn count_pages_rejects_missing_file() {
        assert!(pdf_page_count(Path::new("/nonexistent/pdf-stitch.pdf")).is_err());
    }
}
