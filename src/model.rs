//! Модель данных: страница — единица всего интерфейса.
//!
//! В отличие от «списка файлов», приложение хранит список страниц. Изображение
//! даёт одну страницу, готовый PDF — по странице на каждую свою страницу.
//! Это позволяет одинаково переставлять, поворачивать и удалять страницы из
//! разных источников.

use std::path::{Path, PathBuf};

/// Откуда взята страница.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PageSource {
    /// Файл-изображение целиком (одна страница).
    Image(PathBuf),
    /// Страница готового PDF. `page` — индекс с нуля, как в интерфейсе hayro.
    Pdf { path: PathBuf, page: u32 },
}

/// Прямоугольник кадрирования в десятитысячных долях исходного
/// изображения (0..=10000), в его естественной ориентации — до поворота
/// страницы. Целые числа выбраны, чтобы `PageRef` оставался `Eq + Hash`:
/// по нему индексируется кэш миниатюр и превью.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CropRect {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

impl CropRect {
    pub const FULL: Self = Self {
        left: 0,
        top: 0,
        right: 10_000,
        bottom: 10_000,
    };

    pub fn is_full(&self) -> bool {
        *self == Self::FULL
    }

    /// Доли от ширины и высоты: (left, top, right, bottom), каждое 0..=1.
    pub fn from_fractions(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        fn part(value: f32) -> u16 {
            (value.clamp(0.0, 1.0) * 10_000.0).round() as u16
        }
        let mut left = part(left);
        let mut right = part(right);
        if left > right {
            std::mem::swap(&mut left, &mut right);
        }
        let mut top = part(top);
        let mut bottom = part(bottom);
        if top > bottom {
            std::mem::swap(&mut top, &mut bottom);
        }
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn fractions(&self) -> (f32, f32, f32, f32) {
        (
            f32::from(self.left) / 10_000.0,
            f32::from(self.top) / 10_000.0,
            f32::from(self.right) / 10_000.0,
            f32::from(self.bottom) / 10_000.0,
        )
    }

    /// Пиксельный прямоугольник (x, y, ширина, высота) для изображения
    /// заданного размера. Гарантирует непустую область, если изображение
    /// непустое.
    pub fn pixel_box(&self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        if width == 0 || height == 0 {
            return (0, 0, 0, 0);
        }
        let scale = 10_000u64;
        let in_width = u64::from(width);
        let in_height = u64::from(height);
        let x0 = (u64::from(self.left) * in_width / scale) as u32;
        let y0 = (u64::from(self.top) * in_height / scale) as u32;
        let x1 = (u64::from(self.right) * in_width).div_ceil(scale) as u32;
        let y1 = (u64::from(self.bottom) * in_height).div_ceil(scale) as u32;
        let x0 = x0.min(width - 1);
        let y0 = y0.min(height - 1);
        let x1 = x1.clamp(x0 + 1, width);
        let y1 = y1.clamp(y0 + 1, height);
        (x0, y0, x1 - x0, y1 - y0)
    }
}

/// Описание одной страницы в рабочем списке.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PageRef {
    pub source: PageSource,
    /// Поворот по часовой стрелке: 0, 90, 180 или 270 градусов.
    pub rotation: u16,
    /// Кадрирование страницы-изображения. `None` — страница целиком.
    pub crop: Option<CropRect>,
    /// Явный DPI страницы-изображения. `None` — используется общий DPI из
    /// панели. Сканер задаёт его сам, чтобы страницы 300 dpi не зависели от
    /// настройки, оставшейся от фотографий.
    pub dpi: Option<u32>,
}

impl PageRef {
    pub fn image(path: impl Into<PathBuf>) -> Self {
        Self {
            source: PageSource::Image(path.into()),
            rotation: 0,
            crop: None,
            dpi: None,
        }
    }

    pub fn pdf(path: impl Into<PathBuf>, page: u32) -> Self {
        Self {
            source: PageSource::Pdf {
                path: path.into(),
                page,
            },
            rotation: 0,
            crop: None,
            dpi: None,
        }
    }

    pub fn source(&self) -> &PageSource {
        &self.source
    }

    /// Повернуть страницу на 90° по часовой стрелке.
    pub fn rotate_cw(&mut self) {
        self.rotation = (self.rotation + 90) % 360;
    }

    /// Задать явный DPI страницы (например, для только что отсканированной).
    pub fn with_dpi(mut self, dpi: u32) -> Self {
        self.dpi = Some(dpi);
        self
    }

    pub fn file_name(&self) -> String {
        let path = match &self.source {
            PageSource::Image(path) => path,
            PageSource::Pdf { path, .. } => path,
        };
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }
}

pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff"];

pub fn is_image_path(path: &Path) -> bool {
    has_extension(path, IMAGE_EXTENSIONS)
}

pub fn is_pdf_path(path: &Path) -> bool {
    has_extension(path, &["pdf"])
}

fn has_extension(path: &Path, expected: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| expected.iter().any(|item| ext.eq_ignore_ascii_case(item)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_are_case_insensitive() {
        assert!(is_image_path(Path::new("Скан.JPG")));
        assert!(is_pdf_path(Path::new("документ.PDF")));
        assert!(!is_pdf_path(Path::new("документ.docx")));
        assert!(!is_image_path(Path::new("кадр.heic")));
    }

    #[test]
    fn crop_rect_fractions_and_pixels() {
        assert!(CropRect::FULL.is_full());
        let crop = CropRect::from_fractions(0.25, 0.125, 0.75, 0.875);
        assert_eq!(crop.fractions(), (0.25, 0.125, 0.75, 0.875));
        assert!(!crop.is_full());
        assert_eq!(crop.pixel_box(400, 800), (100, 100, 200, 600));
    }

    #[test]
    fn crop_rect_reorders_reversed_corners() {
        let crop = CropRect::from_fractions(0.8, 0.7, 0.2, 0.3);
        assert_eq!(crop, CropRect::from_fractions(0.2, 0.3, 0.8, 0.7));
    }

    #[test]
    fn crop_pixel_box_is_never_empty() {
        let crop = CropRect::from_fractions(0.0, 0.0, 0.0001, 0.0001);
        for (width, height) in [(1u32, 1u32), (2, 3), (500, 800)] {
            let (_, _, box_width, box_height) = crop.pixel_box(width, height);
            assert!(
                box_width >= 1 && box_width <= width,
                "{box_width} из {width}"
            );
            assert!(
                box_height >= 1 && box_height <= height,
                "{box_height} из {height}"
            );
        }
        assert_eq!(CropRect::FULL.pixel_box(0, 0), (0, 0, 0, 0));
    }

    #[test]
    fn explicit_dpi_is_optional_and_settable() {
        assert_eq!(PageRef::image("scan.jpg").dpi, None);
        assert_eq!(PageRef::image("scan.jpg").with_dpi(300).dpi, Some(300));
        // У страницы PDF собственного DPI нет: размер задаёт её MediaBox.
        assert_eq!(PageRef::pdf("doc.pdf", 0).dpi, None);
    }

    #[test]
    fn rotation_wraps_around() {
        let mut page = PageRef::image("scan.jpg");
        for _ in 0..4 {
            page.rotate_cw();
        }
        assert_eq!(page.rotation, 0);
        page.rotate_cw();
        assert_eq!(page.rotation, 90);
    }
}
