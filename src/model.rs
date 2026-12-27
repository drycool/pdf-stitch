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

/// Описание одной страницы в рабочем списке.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PageRef {
    pub source: PageSource,
    /// Поворот по часовой стрелке: 0, 90, 180 или 270 градусов.
    pub rotation: u16,
}

impl PageRef {
    pub fn image(path: impl Into<PathBuf>) -> Self {
        Self {
            source: PageSource::Image(path.into()),
            rotation: 0,
        }
    }

    pub fn pdf(path: impl Into<PathBuf>, page: u32) -> Self {
        Self {
            source: PageSource::Pdf {
                path: path.into(),
                page,
            },
            rotation: 0,
        }
    }

    pub fn source(&self) -> &PageSource {
        &self.source
    }

    /// Повернуть страницу на 90° по часовой стрелке.
    pub fn rotate_cw(&mut self) {
        self.rotation = (self.rotation + 90) % 360;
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
