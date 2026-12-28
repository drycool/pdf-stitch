//! Ядро PDF Stitch: модель страниц, сборка PDF, рендер превью.
//!
//! Интерфейс (egui/eframe) лежит в бинарнике и использует этот крейт.
//! Отдельное ядро позволяет тестировать сборку PDF без окна и дисплея.

pub mod build;
pub mod devices;
pub mod model;
pub mod preview;
