//! Подготовка превью страницы для экрана.
//!
//! Изображения читаются крейтом `image`, страницы PDF рисуются чистым
//! Rust-рендерером `hayro`. Оба пути отдают `egui::ColorImage`, поэтому
//! интерфейсу всё равно, что именно открыто.

use std::fs;
use std::path::Path;

use eframe::egui;

use crate::model::{CropRect, PageRef};

/// Максимальная сторона превью в пикселях. Этого достаточно для окна,
/// а память и время рендера остаются предсказуемыми.
const PREVIEW_MAX_SIDE: f32 = 1600.0;

/// Максимальная сторона миниатюры для списка страниц. Рендер идёт тем же
/// путём, что и превью, но с меньшим масштабом: список не обязан читать
/// каждую страницу в полном размере.
const THUMBNAIL_MAX_SIDE: f32 = 144.0;

pub fn preview_page(page: &PageRef) -> Result<egui::ColorImage, String> {
    render_page(page, PREVIEW_MAX_SIDE)
}

/// Уменьшенная копия страницы для списка. Учитывает поворот страницы, как и
/// большое превью, поэтому миниатюра и превью всегда совпадают.
pub fn thumbnail_page(page: &PageRef) -> Result<egui::ColorImage, String> {
    render_page(page, THUMBNAIL_MAX_SIDE)
}

fn render_page(page: &PageRef, max_side: f32) -> Result<egui::ColorImage, String> {
    match page.source() {
        crate::model::PageSource::Image(path) => {
            preview_image(path, page.rotation, page.crop, max_side)
        }
        crate::model::PageSource::Pdf { path, page: index } => {
            if page.crop.is_some() {
                return Err("Кадрирование страниц готового PDF не поддерживается".to_owned());
            }
            preview_pdf_page(path, *index, page.rotation, max_side)
        }
    }
}

fn preview_image(
    path: &Path,
    rotation: u16,
    crop: Option<CropRect>,
    max_side: f32,
) -> Result<egui::ColorImage, String> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("Не удалось открыть «{}»: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("Не удалось определить формат «{}»: {e}", path.display()))?;
    let image = reader
        .decode()
        .map_err(|e| format!("Не удалось декодировать «{}»: {e}", path.display()))?;
    let image = match crop {
        Some(crop) if !crop.is_full() => {
            let (x, y, width, height) = crop.pixel_box(image.width(), image.height());
            image.crop_imm(x, y, width, height)
        }
        _ => image,
    };
    let image = match rotation % 360 {
        90 => image.rotate90(),
        180 => image.rotate180(),
        270 => image.rotate270(),
        _ => image,
    };
    let image = image.thumbnail(max_side as u32, max_side as u32);
    let rgb = flatten_to_rgb(&image);
    let (width, height) = (image.width() as usize, image.height() as usize);
    Ok(egui::ColorImage::from_rgb([width, height], &rgb))
}

fn preview_pdf_page(
    path: &Path,
    page_index: u32,
    rotation: u16,
    max_side: f32,
) -> Result<egui::ColorImage, String> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings, render};

    let data =
        fs::read(path).map_err(|e| format!("Не удалось прочитать «{}»: {e}", path.display()))?;
    let pdf = hayro::hayro_syntax::Pdf::new(data)
        .map_err(|e| format!("Не удалось открыть PDF «{}»: {e}", path.display()))?;
    let page = pdf
        .pages()
        .get(page_index as usize)
        .ok_or_else(|| format!("В PDF «{}» нет страницы {}", path.display(), page_index + 1))?;

    let (width, height) = page.render_dimensions();
    let longest = width.max(height).max(1.0);
    let scale = (max_side / longest).clamp(0.02, 2.0);

    let cache = RenderCache::new();
    let pixmap = render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );

    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let rgba = pixmap.data_as_u8_slice().to_vec();
    let (rotated, width, height) = rotate_rgba(&rgba, width, height, rotation);
    Ok(egui::ColorImage::from_rgba_premultiplied(
        [width, height],
        &rotated,
    ))
}

fn flatten_to_rgb(image: &image::DynamicImage) -> Vec<u8> {
    if !image.color().has_alpha() {
        return image.to_rgb8().into_raw();
    }
    let rgba = image.to_rgba8();
    let mut rgb = Vec::with_capacity(rgba.width() as usize * rgba.height() as usize * 3);
    for pixel in rgba.pixels() {
        let alpha = pixel[3] as u16;
        for channel in 0..3 {
            rgb.push(((pixel[channel] as u16 * alpha + 255 * (255 - alpha)) / 255) as u8);
        }
    }
    rgb
}

/// Повернуть RGBA-буфер по часовой стрелке на 0/90/180/270 градусов.
/// Возвращает (данные, новая ширина, новая высота).
pub fn rotate_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    degrees: u16,
) -> (Vec<u8>, usize, usize) {
    let degrees = degrees % 360;
    if degrees == 0 || width == 0 || height == 0 {
        return (data.to_vec(), width, height);
    }
    if data.len() != width * height * 4 {
        return (data.to_vec(), width, height);
    }

    let (new_width, new_height) = match degrees {
        90 | 270 => (height, width),
        180 => (width, height),
        _ => return (data.to_vec(), width, height),
    };
    let mut output = vec![0u8; data.len()];

    for y in 0..height {
        for x in 0..width {
            let (nx, ny) = match degrees {
                90 => (height - 1 - y, x),
                180 => (width - 1 - x, height - 1 - y),
                270 => (y, width - 1 - x),
                _ => unreachable!(),
            };
            let src = (y * width + x) * 4;
            let dst = (ny * new_width + nx) * 4;
            output[dst..dst + 4].copy_from_slice(&data[src..src + 4]);
        }
    }

    (output, new_width, new_height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_pdf(name: &str, media_box: [i64; 4]) -> PathBuf {
        use lopdf::{Document, Object, dictionary};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pdf-stitch-preview-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.pdf");

        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(lopdf::Stream::new(dictionary! {}, b"".to_vec()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![
                Object::Integer(media_box[0]),
                Object::Integer(media_box[1]),
                Object::Integer(media_box[2]),
                Object::Integer(media_box[3]),
            ],
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(&path).unwrap();
        path
    }

    #[test]
    fn pdf_page_renders_through_hayro() {
        let path = unique_pdf("render", [0, 0, 200, 300]);
        let image = preview_page(&PageRef::pdf(&path, 0)).unwrap();
        // Масштаб ограничен двойным увеличением: 200×300 pt → 400×600 px.
        assert_eq!(image.resolution(), [400, 600]);
    }

    #[test]
    fn thumbnail_is_smaller_than_preview() {
        let path = unique_pdf("thumbnail", [0, 0, 200, 300]);
        let page = PageRef::pdf(&path, 0);
        let thumbnail = thumbnail_page(&page).unwrap();
        assert_eq!(thumbnail.resolution(), [96, 144]);
        let preview = preview_page(&page).unwrap();
        assert_eq!(preview.resolution(), [400, 600]);
    }

    #[test]
    fn image_crop_changes_preview_aspect_ratio() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pdf-stitch-preview-crop-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scan.png");
        RgbImage::from_pixel(400, 200, Rgb([10, 20, 30]))
            .save(&path)
            .unwrap();

        let mut page = PageRef::image(&path);
        assert_eq!(preview_page(&page).unwrap().resolution(), [1600, 800]);
        // Левая половина изображения 400x200 — квадрат 200x200.
        page.crop = Some(CropRect::from_fractions(0.0, 0.0, 0.5, 1.0));
        assert_eq!(preview_page(&page).unwrap().resolution(), [1600, 1600]);
    }

    #[test]
    fn pdf_preview_applies_extra_rotation() {
        let path = unique_pdf("rotate", [0, 0, 200, 300]);
        let mut page = PageRef::pdf(&path, 0);
        page.rotate_cw();
        let image = preview_page(&page).unwrap();
        assert_eq!(image.resolution(), [600, 400]);
    }

    #[test]
    fn pdf_preview_rejects_missing_page() {
        let path = unique_pdf("missing", [0, 0, 200, 300]);
        let error = preview_page(&PageRef::pdf(&path, 5)).unwrap_err();
        assert!(error.contains("нет страницы 6"), "{error}");
    }

    #[test]
    fn rotate_90_moves_corner_pixels() {
        // 2x1: [A, B]
        let data = vec![1, 1, 1, 255, 2, 2, 2, 255];
        let (rotated, width, height) = rotate_rgba(&data, 2, 1, 90);
        assert_eq!((width, height), (1, 2));
        // Полоса A B, повёрнутая по часовой, становится столбцом:
        // бывший левый A оказывается сверху, B — снизу.
        assert_eq!(&rotated[0..4], &[1, 1, 1, 255]);
        assert_eq!(&rotated[4..8], &[2, 2, 2, 255]);
    }

    #[test]
    fn rotate_180_reverses_pixels() {
        let data = vec![1, 1, 1, 255, 2, 2, 2, 255];
        let (rotated, width, height) = rotate_rgba(&data, 2, 1, 180);
        assert_eq!((width, height), (2, 1));
        assert_eq!(&rotated[0..4], &[2, 2, 2, 255]);
        assert_eq!(&rotated[4..8], &[1, 1, 1, 255]);
    }

    #[test]
    fn rotate_360_is_identity() {
        let data = vec![7, 7, 7, 255];
        let (rotated, width, height) = rotate_rgba(&data, 1, 1, 360);
        assert_eq!((width, height), (1, 1));
        assert_eq!(rotated, data);
    }
}
