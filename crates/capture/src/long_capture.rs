use anyhow::{Context, Result, bail};
use image::{RgbaImage, imageops};

use crate::{CaptureOutput, save_capture};

const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MATCH_ERROR: f64 = 30.0;

/// Stitch sequential screen captures into one tall image.
///
/// Captures must have identical widths and be ordered from top to bottom.
/// The matcher compares the bottom of the accumulated image with the top
/// of the next frame. A minimum overlap is required so accidental matches
/// in unrelated screenshots are rejected instead of silently corrupting output.
pub fn stitch_vertical_images(frames: &[RgbaImage]) -> Result<RgbaImage> {
    let Some(first) = frames.first() else {
        bail!("长截图至少需要一帧");
    };
    if frames.len() > 200 {
        bail!("长截图最多支持 200 帧");
    }
    if first.width() < 32 || first.height() < 32 {
        bail!("长截图帧尺寸至少需要 32×32 像素");
    }
    let width = first.width();
    let first_bytes = u64::from(width).checked_mul(u64::from(first.height()))
        .and_then(|pixels| pixels.checked_mul(4)).context("首帧尺寸溢出")?;
    if first_bytes > MAX_OUTPUT_BYTES {
        bail!("首帧超过 256 MiB 安全上限");
    }
    let mut output = first.clone();

    for (index, frame) in frames.iter().enumerate().skip(1) {
        if frame.width() != width || frame.height() < 32 || frame.width() < 32 {
            bail!("第 {} 帧尺寸与首帧不兼容，要求相同宽度且至少 32×32", index + 1);
        }
        let overlap = find_overlap(&output, frame)
            .with_context(|| format!("无法可靠识别第 {} 帧的重叠区域；请增加滚动重叠并重新采集", index + 1))?;
        let append_height = frame.height().saturating_sub(overlap);
        if append_height == 0 {
            bail!("第 {} 帧没有提供新的可拼接内容", index + 1);
        }
        let next_height = output.height().checked_add(append_height)
            .context("长截图高度溢出")?;
        let bytes = u64::from(width).checked_mul(u64::from(next_height))
            .and_then(|pixels| pixels.checked_mul(4))
            .context("长截图尺寸溢出")?;
        if bytes > MAX_OUTPUT_BYTES {
            bail!("长截图超过 256 MiB 安全上限，请减少帧数或分辨率");
        }

        let mut combined = RgbaImage::new(width, next_height);
        imageops::replace(&mut combined, &output, 0, 0);
        let new_part = imageops::crop_imm(frame, 0, overlap, width, append_height).to_image();
        imageops::replace(&mut combined, &new_part, 0, i64::from(output.height()));
        output = combined;
    }
    Ok(output)
}

/// Read captured PNG frames, stitch them, and persist a unique PNG output.
pub fn stitch_vertical_capture_files(paths: &[std::path::PathBuf]) -> Result<CaptureOutput> {
    if paths.len() < 2 || paths.len() > 200 {
        bail!("长截图文件数量必须在 2 到 200 帧之间");
    }
    let mut frames = Vec::with_capacity(paths.len());
    let mut input_bytes = 0_u64;
    for (index, path) in paths.iter().enumerate() {
        let dimensions = image::ImageReader::open(path)
            .with_context(|| format!("无法打开长截图第 {} 帧：{}", index + 1, path.display()))?
            .with_guessed_format()
            .with_context(|| format!("无法识别长截图第 {} 帧格式：{}", index + 1, path.display()))?
            .into_dimensions()
            .with_context(|| format!("无法读取长截图第 {} 帧尺寸：{}", index + 1, path.display()))?;
        let frame_bytes = u64::from(dimensions.0).checked_mul(u64::from(dimensions.1))
            .and_then(|pixels| pixels.checked_mul(4))
            .context("长截图帧尺寸溢出")?;
        input_bytes = input_bytes.checked_add(frame_bytes).context("长截图输入尺寸溢出")?;
        if input_bytes > MAX_INPUT_BYTES {
            bail!("长截图所有输入帧总量超过 256 MiB 安全上限");
        }
        let image = image::open(path)
            .with_context(|| format!("无法读取长截图第 {} 帧：{}", index + 1, path.display()))?
            .to_rgba8();
        frames.push(image);
    }
    let stitched = stitch_vertical_images(&frames)?;
    save_capture(stitched, "Long Capture".to_owned())
}

fn find_overlap(previous: &RgbaImage, next: &RgbaImage) -> Result<u32> {
    let width = previous.width();
    let limit = previous.height().min(next.height());
    if width < 32 || limit < 32 {
        bail!("截图过小，无法可靠匹配重叠区域");
    }
    let min_overlap = (limit / 12).max(24);
    let max_overlap = (limit * 9 / 10).max(min_overlap);
    if min_overlap > max_overlap {
        bail!("截图没有足够的重叠范围");
    }

    let mut candidates = Vec::new();
    let mut overlap = min_overlap;
    while overlap <= max_overlap {
        candidates.push((score_overlap(previous, next, overlap), overlap));
        overlap = overlap.saturating_add(1);
        if overlap == u32::MAX { break; }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (_, coarse) = *candidates.first().context("没有可用的重叠候选")?;

    let refine_start = coarse.saturating_sub(3).max(min_overlap);
    let refine_end = coarse.saturating_add(3).min(max_overlap);
    let mut best = (f64::INFINITY, 0);
    for candidate in refine_start..=refine_end {
        let score = score_overlap(previous, next, candidate);
        if score < best.0 {
            best = (score, candidate);
        }
    }
    if best.0 > MAX_MATCH_ERROR {
        bail!("重叠匹配置信度不足（误差 {:.1}），请确保两帧来自同一页面且有清晰重叠", best.0);
    }

    // Flat/repeated regions can produce multiple equally plausible matches.
    // Reject widely separated near-ties rather than silently joining the wrong rows.
    if let Some((score, other)) = candidates.iter().skip(1)
        .find(|(score, other)| other.abs_diff(best.1) > 8 && *score <= best.0 + 0.8)
    {
        let _ = score;
        let _ = other;
        bail!("页面存在重复内容，无法唯一确定拼接位置；请调整滚动位置后重新采集");
    }
    Ok(best.1)
}

fn score_overlap(previous: &RgbaImage, next: &RgbaImage, overlap: u32) -> f64 {
    let width = previous.width();
    let previous_start = previous.height() - overlap;
    let x_step = (width / 128).max(1);
    let y_step = (overlap / 96).max(1);
    let mut error = 0_u64;
    let mut samples = 0_u64;
    let mut y = 0;
    while y < overlap {
        let mut x = width / 20;
        while x < width - width / 20 {
            let a = previous.get_pixel(x, previous_start + y);
            let b = next.get_pixel(x, y);
            for channel in 0..3 {
                error += u64::from(a[channel].abs_diff(b[channel]));
                samples += 1;
            }
            x = x.saturating_add(x_step);
        }
        y = y.saturating_add(y_step);
    }
    if samples == 0 { f64::INFINITY } else { error as f64 / samples as f64 }
}

#[cfg(test)]
mod tests {
    use super::stitch_vertical_images;
    use image::{Rgba, RgbaImage};

    fn page(width: u32, height: u32, y_offset: u32) -> RgbaImage {
        let mut image = RgbaImage::new(width, height);
        for y in 0..height {
            for x in 0..width {
                let absolute_y = y + y_offset;
                let value = ((absolute_y.wrapping_mul(37) ^ x.wrapping_mul(19) ^ (absolute_y / 7)) % 251) as u8;
                image.put_pixel(x, y, Rgba([value, value.wrapping_add(2), value.wrapping_add(4), 255]));
            }
        }
        image
    }

    #[test]
    fn stitches_two_frames_using_their_shared_rows() {
        let first = page(96, 120, 0);
        let second = page(96, 120, 80);
        let stitched = stitch_vertical_images(&[first, second]).unwrap();
        assert_eq!(stitched.dimensions(), (96, 200));
        assert_eq!(*stitched.get_pixel(20, 119), *page(96, 200, 0).get_pixel(20, 119));
        assert_eq!(*stitched.get_pixel(20, 150), *page(96, 200, 0).get_pixel(20, 150));
    }

    #[test]
    fn stitches_three_frames_in_order_without_duplicate_overlap_rows() {
        let frames = [page(96, 120, 0), page(96, 120, 80), page(96, 120, 160)];
        let stitched = stitch_vertical_images(&frames).unwrap();
        assert_eq!(stitched.dimensions(), (96, 280));
        assert_eq!(*stitched.get_pixel(37, 240), *page(96, 280, 0).get_pixel(37, 240));
    }

    #[test]
    fn rejects_repeated_flat_content_when_overlap_is_ambiguous() {
        let flat = RgbaImage::from_pixel(96, 120, Rgba([80, 80, 80, 255]));
        assert!(stitch_vertical_images(&[flat.clone(), flat]).is_err());
    }

    #[test]
    fn rejects_unrelated_frames_and_inconsistent_widths() {
        let first = page(96, 120, 0);
        let unrelated = RgbaImage::from_pixel(96, 120, Rgba([255, 0, 255, 255]));
        assert!(stitch_vertical_images(&[first.clone(), unrelated]).is_err());
        assert!(stitch_vertical_images(&[first, page(80, 120, 80)]).is_err());
    }

    #[test]
    fn rejects_empty_input() {
        assert!(stitch_vertical_images(&[]).is_err());
    }
}
