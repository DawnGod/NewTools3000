//! User-configurable OCR inference and image-preprocessing options.
//!
//! The underlying PP-OCR model determines its supported language set. These
//! options intentionally expose only controls implemented by this wrapper;
//! they do not pretend that the engine can switch dictionaries at runtime.

use anyhow::{ensure, Result};
use image::{imageops::{self, FilterType}, DynamicImage, GenericImageView};

use crate::{ImageRect, OcrTextRegion};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrRotation {
    #[default]
    None,
    Clockwise90,
    HalfTurn,
    CounterClockwise90,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct OcrPreprocessOptions {
    /// Convert the source to luminance before inference.
    pub grayscale: bool,
    /// Contrast adjustment in percentage points; 0 keeps the source unchanged.
    pub contrast: f32,
    /// Enlarge small text before inference. Valid range: 1.0..=2.5.
    pub upscale: f32,
    /// Maximum edge length after preprocessing. Valid range: 1024..=8192.
    pub max_dimension: u32,
    /// Optional luminance threshold for high-contrast document scans.
    pub binarize_threshold: Option<u8>,
}

impl Default for OcrPreprocessOptions {
    fn default() -> Self {
        Self { grayscale: false, contrast: 12.0, upscale: 1.0, max_dimension: 4096, binarize_threshold: None }
    }
}

impl OcrPreprocessOptions {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.contrast.is_finite() && (-50.0..=100.0).contains(&self.contrast),
            "OCR contrast must be between -50 and 100");
        ensure!(self.upscale.is_finite() && (1.0..=2.5).contains(&self.upscale),
            "OCR upscale must be between 1.0 and 2.5");
        ensure!((1024..=8192).contains(&self.max_dimension),
            "OCR maximum dimension must be between 1024 and 8192");
        ensure!(self.binarize_threshold.is_none_or(|value| (1..=254).contains(&value)),
            "OCR binarization threshold must be between 1 and 254");
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct OcrOptions {
    pub rotation: OcrRotation,
    pub preprocess: OcrPreprocessOptions,
}

impl OcrOptions {
    pub fn validate(&self) -> Result<()> {
        self.preprocess.validate()
    }
}

/// A preprocessed image and the geometry needed to map OCR boxes back.
pub(crate) struct PreparedOcrImage {
    pub image: DynamicImage,
    original_width: u32,
    original_height: u32,
    rotated_width: u32,
    rotated_height: u32,
    scale_x: f64,
    scale_y: f64,
    rotation: OcrRotation,
}

impl PreparedOcrImage {
    pub fn new(source: &DynamicImage, options: &OcrOptions) -> Result<Self> {
        options.validate()?;
        let (original_width, original_height) = source.dimensions();
        ensure!(original_width > 0 && original_height > 0, "OCR input image has zero dimensions");

        let mut image = match options.rotation {
            OcrRotation::None => source.clone(),
            OcrRotation::Clockwise90 => source.rotate90(),
            OcrRotation::HalfTurn => source.rotate180(),
            OcrRotation::CounterClockwise90 => source.rotate270(),
        };
        let (rotated_width, rotated_height) = image.dimensions();
        if options.preprocess.grayscale {
            image = image.grayscale();
        }
        if options.preprocess.contrast.abs() > f32::EPSILON {
            image = image.adjust_contrast(options.preprocess.contrast);
        }

        let max_edge = rotated_width.max(rotated_height).max(1);
        let maximum_scale = options.preprocess.max_dimension as f64 / max_edge as f64;
        let requested_scale = options.preprocess.upscale as f64;
        let scale = requested_scale.min(maximum_scale).max(1.0 / max_edge as f64);
        let target_width = ((rotated_width as f64 * scale).round() as u32).max(1);
        let target_height = ((rotated_height as f64 * scale).round() as u32).max(1);
        ensure!(u64::from(target_width) * u64::from(target_height) <= 50_000_000,
            "预处理后的 OCR 图片超过 5000 万像素限制");

        if target_width != rotated_width || target_height != rotated_height {
            image = DynamicImage::ImageRgba8(imageops::resize(
                &image.to_rgba8(), target_width, target_height, FilterType::Lanczos3,
            ));
        }

        if let Some(threshold) = options.preprocess.binarize_threshold {
            let mut luminance = image.to_luma8();
            for pixel in luminance.pixels_mut() {
                pixel.0[0] = if pixel.0[0] >= threshold { 255 } else { 0 };
            }
            image = DynamicImage::ImageLuma8(luminance);
        }

        Ok(Self {
            image,
            original_width,
            original_height,
            rotated_width,
            rotated_height,
            scale_x: target_width as f64 / rotated_width as f64,
            scale_y: target_height as f64 / rotated_height as f64,
            rotation: options.rotation,
        })
    }

    pub fn restore_regions(&self, regions: &mut [OcrTextRegion]) {
        for region in regions {
            region.bounds = self.restore_rect(region.bounds);
        }
    }

    fn restore_rect(&self, rect: ImageRect) -> ImageRect {
        let left = (rect.x as f64 / self.scale_x).floor().max(0.0) as u32;
        let top = (rect.y as f64 / self.scale_y).floor().max(0.0) as u32;
        let right = ((rect.x.saturating_add(rect.width)) as f64 / self.scale_x).ceil()
            .min(self.rotated_width as f64) as u32;
        let bottom = ((rect.y.saturating_add(rect.height)) as f64 / self.scale_y).ceil()
            .min(self.rotated_height as f64) as u32;
        let x = left.min(self.rotated_width.saturating_sub(1));
        let y = top.min(self.rotated_height.saturating_sub(1));
        let width = right.saturating_sub(x).max(1).min(self.rotated_width - x);
        let height = bottom.saturating_sub(y).max(1).min(self.rotated_height - y);

        let mapped = match self.rotation {
            OcrRotation::None => ImageRect { x, y, width, height },
            OcrRotation::Clockwise90 => ImageRect {
                x: y,
                y: self.original_height.saturating_sub(x.saturating_add(width)),
                width: height,
                height: width,
            },
            OcrRotation::HalfTurn => ImageRect {
                x: self.original_width.saturating_sub(x.saturating_add(width)),
                y: self.original_height.saturating_sub(y.saturating_add(height)),
                width,
                height,
            },
            OcrRotation::CounterClockwise90 => ImageRect {
                x: self.original_width.saturating_sub(y.saturating_add(height)),
                y: x,
                width: height,
                height: width,
            },
        };
        ImageRect {
            x: mapped.x.min(self.original_width.saturating_sub(1)),
            y: mapped.y.min(self.original_height.saturating_sub(1)),
            width: mapped.width.max(1).min(self.original_width.saturating_sub(mapped.x.min(self.original_width.saturating_sub(1)))),
            height: mapped.height.max(1).min(self.original_height.saturating_sub(mapped.y.min(self.original_height.saturating_sub(1)))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe_and_valid() {
        let options = OcrOptions::default();
        options.validate().unwrap();
        assert_eq!(options.rotation, OcrRotation::None);
        assert_eq!(options.preprocess.upscale, 1.0);
    }

    #[test]
    fn rejects_out_of_range_and_non_finite_preprocessing_values() {
        let mut options = OcrOptions::default();
        options.preprocess.contrast = f32::NAN;
        assert!(options.validate().is_err());
        options.preprocess.contrast = 0.0;
        options.preprocess.upscale = 3.0;
        assert!(options.validate().is_err());
        options.preprocess.upscale = 1.0;
        options.preprocess.max_dimension = 900;
        assert!(options.validate().is_err());
    }

    #[test]
    fn preprocessing_preserves_geometry_when_no_resize_or_rotation_is_requested() {
        let image = DynamicImage::new_rgb8(320, 200);
        let prepared = PreparedOcrImage::new(&image, &OcrOptions::default()).unwrap();
        assert_eq!(prepared.image.dimensions(), (320, 200));
        let rect = ImageRect { x: 10, y: 20, width: 50, height: 30 };
        assert_eq!(prepared.restore_rect(rect), rect);
    }

    #[test]
    fn binarization_is_explicit_and_outputs_black_or_white_pixels() {
        let mut image = image::GrayImage::new(2, 1);
        image.put_pixel(0, 0, image::Luma([80]));
        image.put_pixel(1, 0, image::Luma([200]));
        let source = DynamicImage::ImageLuma8(image);
        let options = OcrOptions {
            preprocess: OcrPreprocessOptions { contrast: 0.0, binarize_threshold: Some(128), ..Default::default() },
            ..Default::default()
        };
        let prepared = PreparedOcrImage::new(&source, &options).unwrap();
        let output = prepared.image.to_luma8();
        assert_eq!(output.get_pixel(0, 0).0[0], 0);
        assert_eq!(output.get_pixel(1, 0).0[0], 255);
    }

    #[test]
    fn large_images_are_downscaled_to_the_configured_maximum_edge() {
        let image = DynamicImage::new_rgb8(6000, 3000);
        let options = OcrOptions {
            preprocess: OcrPreprocessOptions { max_dimension: 4096, upscale: 2.0, ..Default::default() },
            ..Default::default()
        };
        let prepared = PreparedOcrImage::new(&image, &options).unwrap();
        assert_eq!(prepared.image.dimensions(), (4096, 2048));
        assert_eq!(prepared.restore_rect(ImageRect { x: 0, y: 0, width: 4096, height: 2048 }),
            ImageRect { x: 0, y: 0, width: 6000, height: 3000 });
    }

    #[test]
    fn clockwise_rotation_maps_boxes_back_to_original_coordinates() {
        let image = DynamicImage::new_rgb8(100, 60);
        let options = OcrOptions { rotation: OcrRotation::Clockwise90, ..Default::default() };
        let prepared = PreparedOcrImage::new(&image, &options).unwrap();
        assert_eq!(prepared.image.dimensions(), (60, 100));
        assert_eq!(
            prepared.restore_rect(ImageRect { x: 10, y: 20, width: 30, height: 15 }),
            ImageRect { x: 20, y: 20, width: 15, height: 30 },
        );
    }

    #[test]
    fn counter_clockwise_rotation_maps_boxes_back_to_original_coordinates() {
        let image = DynamicImage::new_rgb8(100, 60);
        let options = OcrOptions { rotation: OcrRotation::CounterClockwise90, ..Default::default() };
        let prepared = PreparedOcrImage::new(&image, &options).unwrap();
        assert_eq!(
            prepared.restore_rect(ImageRect { x: 10, y: 20, width: 30, height: 15 }),
            ImageRect { x: 65, y: 10, width: 15, height: 30 },
        );
    }

    #[test]
    fn upscale_restores_original_pixel_coordinates() {
        let image = DynamicImage::new_rgb8(200, 100);
        let options = OcrOptions {
            preprocess: OcrPreprocessOptions { upscale: 2.0, ..Default::default() },
            ..Default::default()
        };
        let prepared = PreparedOcrImage::new(&image, &options).unwrap();
        assert_eq!(prepared.image.dimensions(), (400, 200));
        assert_eq!(
            prepared.restore_rect(ImageRect { x: 20, y: 40, width: 100, height: 20 }),
            ImageRect { x: 10, y: 20, width: 50, height: 10 },
        );
    }
}
