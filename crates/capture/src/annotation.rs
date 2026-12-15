use anyhow::{Context, Result, bail};
use image::{Rgba, RgbaImage};
use std::sync::{Arc, Mutex, OnceLock};

/// Font emphasis options shared by text annotation editing operations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TextEmphasis {
    pub bold: bool,
    pub italic: bool,
    pub font_family: TextFontFamily,
    pub letter_spacing: i16,
    pub alignment: TextAlignment,
}

/// Font family used by text annotations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TextFontFamily {
    #[default]
    SansSerif,
    Serif,
    Monospace,
    Arial,
    SegoeUi,
    NotoSansCjk,
    YuGothic,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TextAlignment { #[default] Left, Center, Right }

/// A serializable-by-caller annotation operation in screenshot pixel coordinates.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Annotation {
    Line {
        start: (u32, u32),
        end: (u32, u32),
        color: [u8; 4],
        thickness: u32,
    },
    Rectangle {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        color: [u8; 4],
        thickness: u32,
    },
    Arrow {
        start: (u32, u32),
        end: (u32, u32),
        color: [u8; 4],
        thickness: u32,
    },
    Mosaic {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        block_size: u32,
    },
    Number {
        center: (u32, u32),
        value: u8,
        color: [u8; 4],
    },
    /// Multi-line text rendered with system-font discovery and script fallback.
    Text {
        x: u32,
        y: u32,
        text: String,
        font_size: u16,
        max_width: u32,
        color: [u8; 4],
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        italic: bool,
        #[serde(default)]
        font_family: TextFontFamily,
        #[serde(default)]
        letter_spacing: i16,
        #[serde(default)]
        alignment: TextAlignment,
    },
}

/// An editable, non-destructive annotation document with undo/redo history.
/// The original pixels are retained and every preview is rendered from that source.
#[derive(Debug, Clone)]
pub struct AnnotationDocument {
    original: Arc<RgbaImage>,
    /// Each history entry is a complete, small annotation-operation snapshot.
    /// Pixel data remains shared and immutable; snapshots make object edits undoable.
    history: Vec<Vec<Annotation>>,
    cursor: usize,
}

impl AnnotationDocument {
    /// Open an existing screenshot as the immutable source for an editing session.
    pub fn open(source: impl AsRef<std::path::Path>) -> Result<Self> {
        let source = source.as_ref();
        let image = image::open(source)
            .with_context(|| format!("无法打开待编辑截图：{}", source.display()))?
            .to_rgba8();
        Ok(Self::new(image))
    }

    pub fn new(original: RgbaImage) -> Self {
        Self {
            original: Arc::new(original),
            history: vec![Vec::new()],
            cursor: 0,
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.original.dimensions()
    }

    pub fn operations(&self) -> &[Annotation] {
        &self.history[self.cursor]
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    /// Add an operation after validating it against the source image.
    /// Adding after undo discards the redo branch.
    pub fn push(&mut self, annotation: Annotation) -> Result<()> {
        validate_annotation(&self.original, &annotation)?;
        let mut next = self.operations().to_vec();
        next.push(annotation);
        self.history.truncate(self.cursor + 1);
        self.history.push(next);
        self.cursor += 1;
        Ok(())
    }

    /// Replace one operation as a new undoable document state.
    /// Invalid replacements leave the current state and redo branch untouched.
    pub fn replace(&mut self, index: usize, annotation: Annotation) -> Result<()> {
        if index >= self.operations().len() {
            bail!("待替换的标注不存在");
        }
        validate_annotation(&self.original, &annotation)?;
        let mut next = self.operations().to_vec();
        next[index] = annotation;
        self.history.truncate(self.cursor + 1);
        self.history.push(next);
        self.cursor += 1;
        Ok(())
    }

    /// Move one operation to another z-order index as a single undoable edit.
    /// Index zero is the bottom-most layer; the final index is top-most.
    pub fn move_operation(&mut self, index: usize, target_index: usize) -> Result<()> {
        let length = self.operations().len();
        if index >= length || target_index >= length {
            bail!("待调整图层不存在");
        }
        if index == target_index {
            return Ok(());
        }
        let mut next = self.operations().to_vec();
        let operation = next.remove(index);
        next.insert(target_index, operation);
        self.history.truncate(self.cursor + 1);
        self.history.push(next);
        self.cursor += 1;
        Ok(())
    }

    /// Remove one operation as a new undoable document state.
    pub fn remove(&mut self, index: usize) -> Result<Annotation> {
        if index >= self.operations().len() {
            bail!("待删除的标注不存在");
        }
        let mut next = self.operations().to_vec();
        let removed = next.remove(index);
        self.history.truncate(self.cursor + 1);
        self.history.push(next);
        self.cursor += 1;
        Ok(removed)
    }

    pub fn undo(&mut self) -> bool {
        if !self.can_undo() {
            return false;
        }
        self.cursor -= 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        if !self.can_redo() {
            return false;
        }
        self.cursor += 1;
        true
    }

    pub fn render(&self) -> Result<RgbaImage> {
        let mut image = self.original.as_ref().clone();
        apply_annotations(&mut image, self.operations())?;
        Ok(image)
    }

    /// Export the current history state to a new PNG; the source is never changed.
    pub fn save(&self) -> Result<super::CaptureOutput> {
        super::save_capture(self.render()?, "标注截图".to_owned())
    }
}

/// Apply annotations to an existing capture and save a new PNG without
/// modifying the original screenshot.
pub fn annotate_capture(
    source: impl AsRef<std::path::Path>,
    annotations: &[Annotation],
) -> Result<super::CaptureOutput> {
    let source = source.as_ref();
    let mut image = image::open(source)
        .with_context(|| format!("无法读取待标注截图：{}", source.display()))?
        .to_rgba8();
    apply_annotations(&mut image, annotations)?;
    super::save_capture(image, "标注截图".to_owned())
}

/// Validate the complete annotation batch before mutating the screenshot.
pub fn apply_annotations(image: &mut RgbaImage, annotations: &[Annotation]) -> Result<()> {
    // Validate the whole batch before allocating font resources or mutating pixels.
    for annotation in annotations {
        validate_annotation(image, annotation)?;
    }

    for annotation in annotations {
        match annotation {
            Annotation::Line { start, end, color, thickness } => {
                draw_line(image, *start, *end, Rgba(*color), *thickness);
            }
            Annotation::Rectangle { x, y, width, height, color, thickness } => {
                let right = *x + *width - 1;
                let bottom = *y + *height - 1;
                draw_line(image, (*x, *y), (right, *y), Rgba(*color), *thickness);
                draw_line(image, (right, *y), (right, bottom), Rgba(*color), *thickness);
                draw_line(image, (right, bottom), (*x, bottom), Rgba(*color), *thickness);
                draw_line(image, (*x, bottom), (*x, *y), Rgba(*color), *thickness);
            }
            Annotation::Arrow { start, end, color, thickness } => {
                draw_arrow(image, *start, *end, Rgba(*color), *thickness);
            }
            Annotation::Mosaic { x, y, width, height, block_size } => {
                apply_mosaic(image, *x, *y, *width, *height, *block_size);
            }
            Annotation::Number { center, value, color } => {
                draw_number(image, *center, *value, Rgba(*color));
            }
            Annotation::Text { x, y, text, font_size, max_width, color, bold, italic, font_family, letter_spacing, alignment } => {
                let renderer = TEXT_RENDERER.get_or_init(|| {
                    Mutex::new((cosmic_text::FontSystem::new(), cosmic_text::SwashCache::new()))
                });
                let mut renderer = renderer.lock().map_err(|_| anyhow::anyhow!("系统字体渲染器锁不可用"))?;
                let (font_system, cache) = &mut *renderer;
                draw_text(
                    image,
                    text,
                    TextLayout {
                        x: *x,
                        y: *y,
                        font_size: *font_size,
                        max_width: *max_width,
                        color: *color,
                        bold: *bold,
                        italic: *italic,
                        font_family: *font_family,
                        letter_spacing: *letter_spacing,
                        alignment: *alignment,
                    },
                    font_system,
                    cache,
                )?;
            }
        }
    }
    Ok(())
}

fn validate_annotation(image: &RgbaImage, annotation: &Annotation) -> Result<()> {
    let (image_width, image_height) = image.dimensions();
    let point_valid = |(x, y): (u32, u32)| x < image_width && y < image_height;
    let rect_valid = |x: u32, y: u32, width: u32, height: u32| {
        width > 0 && height > 0
            && x.checked_add(width).is_some_and(|right| right <= image_width)
            && y.checked_add(height).is_some_and(|bottom| bottom <= image_height)
    };
    let stroke_valid = |thickness: u32| (1..=64).contains(&thickness);

    match annotation {
        Annotation::Line { start, end, thickness, .. }
        | Annotation::Arrow { start, end, thickness, .. } => {
            if !point_valid(*start) || !point_valid(*end) || !stroke_valid(*thickness) {
                bail!("标注线条坐标或笔画宽度无效");
            }
        }
        Annotation::Rectangle { x, y, width, height, thickness, .. } => {
            if !rect_valid(*x, *y, *width, *height) || !stroke_valid(*thickness) {
                bail!("矩形标注范围或笔画宽度无效");
            }
        }
        Annotation::Mosaic { x, y, width, height, block_size } => {
            if !rect_valid(*x, *y, *width, *height) || !(2..=256).contains(block_size) {
                bail!("马赛克区域或像素块尺寸无效");
            }
        }
        Annotation::Number { center, value, .. } => {
            const RADIUS: u32 = 10;
            if *value == 0 || *value > 99
                || center.0 < RADIUS || center.1 < RADIUS
                || center.0.checked_add(RADIUS).is_none_or(|right| right >= image_width)
                || center.1.checked_add(RADIUS).is_none_or(|bottom| bottom >= image_height)
            {
                bail!("序号标注必须为 1–99，且标记完整位于截图范围内");
            }
        }
        Annotation::Text { x, y, text, font_size, max_width, color, letter_spacing, .. } => {
            let line_count = text.lines().count();
            if *x >= image_width || *y >= image_height
                || text.trim().is_empty()
                || text.len() > 16 * 1024
                || text.chars().count() > 4096
                || line_count > 128
                || text.chars().any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
                || !(8..=256).contains(font_size)
                || *max_width == 0
                || x.checked_add(*max_width).is_none_or(|right| right > image_width)
                || color[3] == 0
                || !(-100..=300).contains(letter_spacing)
            {
                bail!("文字标注内容、位置、字号或宽度无效");
            }
        }
    }
    Ok(())
}


/// Reuse system font discovery and glyph caches across previews and exports.
/// Rendering is serialized on a background worker rather than repeated in GPUI render.
static TEXT_RENDERER: OnceLock<Mutex<(cosmic_text::FontSystem, cosmic_text::SwashCache)>> =
    OnceLock::new();

#[derive(Clone, Copy)]
struct TextLayout {
    x: u32,
    y: u32,
    font_size: u16,
    max_width: u32,
    color: [u8; 4],
    bold: bool,
    italic: bool,
    font_family: TextFontFamily,
    letter_spacing: i16,
    alignment: TextAlignment,
}

/// Rasterize a text annotation through COSMIC Text. It performs shaping and
/// system-font fallback, including complex scripts, before compositing glyph
/// coverage into the screenshot.
fn draw_text(
    image: &mut RgbaImage,
    text: &str,
    layout: TextLayout,
    font_system: &mut cosmic_text::FontSystem,
    cache: &mut cosmic_text::SwashCache,
) -> Result<()> {
    let available_height = image.height().saturating_sub(layout.y);
    let size = f32::from(layout.font_size);
    let mut buffer = cosmic_text::Buffer::new(
        font_system,
        cosmic_text::Metrics::new(size, (size * 1.25).ceil()),
    );
    let mut buffer = buffer.borrow_with(font_system);
    buffer.set_size(Some(layout.max_width as f32), Some(available_height as f32));
    let attrs = cosmic_text::Attrs::new()
        .weight(if layout.bold { cosmic_text::Weight::BOLD } else { cosmic_text::Weight::NORMAL })
        .style(if layout.italic { cosmic_text::Style::Italic } else { cosmic_text::Style::Normal })
        .family(match layout.font_family {
            TextFontFamily::SansSerif => cosmic_text::Family::SansSerif,
            TextFontFamily::Serif => cosmic_text::Family::Serif,
            TextFontFamily::Monospace => cosmic_text::Family::Monospace,
            TextFontFamily::Arial => cosmic_text::Family::Name("Arial"),
            TextFontFamily::SegoeUi => cosmic_text::Family::Name("Segoe UI"),
            TextFontFamily::NotoSansCjk => cosmic_text::Family::Name("Noto Sans CJK SC"),
            TextFontFamily::YuGothic => cosmic_text::Family::Name("Yu Gothic"),
        }).letter_spacing(f32::from(layout.letter_spacing) / 100.0);
    let alignment = Some(match layout.alignment {
        TextAlignment::Left => cosmic_text::Align::Left,
        TextAlignment::Center => cosmic_text::Align::Center,
        TextAlignment::Right => cosmic_text::Align::Right,
    });
    buffer.set_rich_text([(text, attrs.clone())], &attrs, cosmic_text::Shaping::Advanced, alignment);

    let mut rendered_pixels = 0usize;
    let foreground = cosmic_text::Color::rgba(
        layout.color[0], layout.color[1], layout.color[2], layout.color[3],
    );
    buffer.draw(cache, foreground, |px, py, _, _, glyph_color| {
        let Some(target_x) = i64::from(layout.x).checked_add(i64::from(px)) else { return; };
        let Some(target_y) = i64::from(layout.y).checked_add(i64::from(py)) else { return; };
        if target_x < 0 || target_y < 0
            || target_x >= i64::from(image.width())
            || target_y >= i64::from(image.height())
        {
            return;
        }
        let [red, green, blue, alpha] = glyph_color.as_rgba();
        if alpha == 0 { return; }
        let destination = image.get_pixel_mut(target_x as u32, target_y as u32);
        composite_pixel(destination, [red, green, blue, alpha]);
        rendered_pixels = rendered_pixels.saturating_add(1);
    });

    if rendered_pixels == 0 && !text.chars().all(char::is_whitespace) {
        bail!("系统字体未能渲染文字标注；请确认系统已安装可用字体");
    }
    Ok(())
}

fn composite_pixel(destination: &mut Rgba<u8>, source: [u8; 4]) {
    let source_alpha = u32::from(source[3]);
    let destination_alpha = u32::from(destination[3]);
    let inverse_source_alpha = 255 - source_alpha;
    let output_alpha = source_alpha + (destination_alpha * inverse_source_alpha + 127) / 255;
    if output_alpha == 0 {
        *destination = Rgba([0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let source_premultiplied = u32::from(source[channel]) * source_alpha;
        let destination_premultiplied =
            u32::from(destination[channel]) * destination_alpha * inverse_source_alpha / 255;
        destination[channel] = ((source_premultiplied + destination_premultiplied + output_alpha / 2)
            / output_alpha).min(255) as u8;
    }
    destination[3] = output_alpha.min(255) as u8;
}

fn draw_line(image: &mut RgbaImage, start: (u32, u32), end: (u32, u32), color: Rgba<u8>, thickness: u32) {
    let (mut x0, mut y0) = (i64::from(start.0), i64::from(start.1));
    let (x1, y1) = (i64::from(end.0), i64::from(end.1));
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;
    let radius = i64::from(thickness / 2);
    let negative_radius = -radius;
    let positive_radius = i64::from(thickness.saturating_sub(1)) - radius;
    loop {
        for oy in negative_radius..=positive_radius {
            for ox in negative_radius..=positive_radius {
                let px = x0 + ox;
                let py = y0 + oy;
                if px >= 0 && py >= 0 && px < i64::from(image.width()) && py < i64::from(image.height()) {
                    image.put_pixel(px as u32, py as u32, color);
                }
            }
        }
        if x0 == x1 && y0 == y1 { break; }
        let twice_error = 2 * error;
        if twice_error >= dy { error += dy; x0 += sx; }
        if twice_error <= dx { error += dx; y0 += sy; }
    }
}

fn draw_arrow(image: &mut RgbaImage, start: (u32, u32), end: (u32, u32), color: Rgba<u8>, thickness: u32) {
    draw_line(image, start, end, color, thickness);
    let dx = f64::from(end.0) - f64::from(start.0);
    let dy = f64::from(end.1) - f64::from(start.1);
    let length = dx.hypot(dy);
    if length < 1.0 { return; }
    let head = (length * 0.25).clamp(3.0, 20.0).min(length * 0.8);
    let angle = dy.atan2(dx);
    let spread = std::f64::consts::PI / 6.0;
    for direction in [-1.0_f64, 1.0] {
        let angle = angle + std::f64::consts::PI + direction * spread;
        let point = (
            (f64::from(end.0) + head * angle.cos()).round().clamp(0.0, f64::from(image.width() - 1)) as u32,
            (f64::from(end.1) + head * angle.sin()).round().clamp(0.0, f64::from(image.height() - 1)) as u32,
        );
        draw_line(image, end, point, color, thickness);
    }
}

fn apply_mosaic(image: &mut RgbaImage, x: u32, y: u32, width: u32, height: u32, block_size: u32) {
    let right = x + width;
    let bottom = y + height;
    let mut block_y = y;
    while block_y < bottom {
        let block_bottom = block_y.saturating_add(block_size).min(bottom);
        let mut block_x = x;
        while block_x < right {
            let block_right = block_x.saturating_add(block_size).min(right);
            let mut sum = [0_u64; 4];
            let mut count = 0_u64;
            for py in block_y..block_bottom {
                for px in block_x..block_right {
                    let pixel = image.get_pixel(px, py);
                    for channel in 0..4 { sum[channel] += u64::from(pixel[channel]); }
                    count += 1;
                }
            }
            let average = Rgba(std::array::from_fn(|channel| (sum[channel] / count) as u8));
            for py in block_y..block_bottom {
                for px in block_x..block_right { image.put_pixel(px, py, average); }
            }
            block_x = block_right;
        }
        block_y = block_bottom;
    }
}

fn draw_number(image: &mut RgbaImage, center: (u32, u32), value: u8, color: Rgba<u8>) {
    const RADIUS: i64 = 10;
    let (cx, cy) = (i64::from(center.0), i64::from(center.1));
    for y in -RADIUS..=RADIUS {
        for x in -RADIUS..=RADIUS {
            if x * x + y * y <= RADIUS * RADIUS {
                image.put_pixel((cx + x) as u32, (cy + y) as u32, color);
            }
        }
    }
    let digits = if value >= 10 { [value / 10, value % 10] } else { [0, value] };
    let count = if value >= 10 { 2_i64 } else { 1_i64 };
    let start_x = cx - count * 2;
    for digit_index in 0..count {
        let digit = digits[digit_index as usize];
        let glyph = DIGITS[digit as usize];
        for (row, bits) in glyph.iter().enumerate() {
            for column in 0..3 {
                if bits & (1 << (2 - column)) != 0 {
                    image.put_pixel((start_x + digit_index * 4 + column) as u32, (cy - 2 + row as i64) as u32, Rgba([255, 255, 255, 255]));
                }
            }
        }
    }
}


/// Maps a screenshot into a fitted GPUI canvas without distorting its aspect ratio.
/// All coordinates are logical canvas coordinates; returned points are source pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnnotationCanvasTransform {
    canvas_x: f32,
    canvas_y: f32,
    canvas_width: f32,
    canvas_height: f32,
    image_x: f32,
    image_y: f32,
    image_width: f32,
    image_height: f32,
    source_width: u32,
    source_height: u32,
}

impl AnnotationCanvasTransform {
    /// Fit an image inside the supplied canvas bounds (x, y, width, height).
    /// Letterboxed areas are intentionally not interactive.
    pub fn fit(
        source_size: (u32, u32),
        canvas: (f32, f32, f32, f32),
    ) -> Result<Self> {
        let (source_width, source_height) = source_size;
        let (canvas_x, canvas_y, canvas_width, canvas_height) = canvas;
        if source_width == 0 || source_height == 0
            || ![canvas_x, canvas_y, canvas_width, canvas_height].iter().all(|v| v.is_finite())
            || canvas_width <= 0.0 || canvas_height <= 0.0
        {
            bail!("截图画布或源图像尺寸无效");
        }
        let scale = (canvas_width / source_width as f32)
            .min(canvas_height / source_height as f32);
        let image_width = source_width as f32 * scale;
        let image_height = source_height as f32 * scale;
        if !scale.is_finite() || scale <= 0.0
            || !image_width.is_finite() || !image_height.is_finite()
        {
            bail!("截图画布缩放比例无效");
        }
        Ok(Self {
            canvas_x, canvas_y, canvas_width, canvas_height,
            image_x: canvas_x + (canvas_width - image_width) / 2.0,
            image_y: canvas_y + (canvas_height - image_height) / 2.0,
            image_width, image_height, source_width, source_height,
        })
    }

    pub fn image_bounds(&self) -> (f32, f32, f32, f32) {
        (self.image_x, self.image_y, self.image_width, self.image_height)
    }

    /// Convert a logical point in the same coordinate space as the supplied canvas bounds to a source pixel.
    /// Returns None for letterbox space and for points on the exclusive right/bottom edge.
    pub fn map_point(&self, point: (f32, f32)) -> Option<(u32, u32)> {
        let (x, y) = point;
        if !x.is_finite() || !y.is_finite()
            || x < self.image_x || y < self.image_y
            || x >= self.image_x + self.image_width
            || y >= self.image_y + self.image_height
        {
            return None;
        }
        let source_x = ((x - self.image_x) / self.image_width * self.source_width as f32).floor();
        let source_y = ((y - self.image_y) / self.image_height * self.source_height as f32).floor();
        if !source_x.is_finite() || !source_y.is_finite() || source_x < 0.0 || source_y < 0.0 {
            return None;
        }
        let source_x = (source_x as u32).min(self.source_width - 1);
        let source_y = (source_y as u32).min(self.source_height - 1);
        Some((source_x, source_y))
    }

    pub fn source_size(&self) -> (u32, u32) {
        (self.source_width, self.source_height)
    }
}

const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];


/// Tool selected by the screenshot annotation editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTool { Line, Rectangle, Arrow, Mosaic, Number }

/// Stateful interaction controller. The UI maps pointer coordinates with
/// AnnotationCanvasTransform and feeds source-image pixels to this controller.
/// It deliberately performs no file IO.
#[derive(Debug, Clone)]
pub struct AnnotationEditor {
    document: AnnotationDocument,
    tool: AnnotationTool,
    color: [u8; 4],
    thickness: u32,
    mosaic_block_size: u32,
    next_number: u8,
    gesture_start: Option<(u32, u32)>,
    gesture_current: Option<(u32, u32)>,
}

impl AnnotationEditor {
    pub fn new(document: AnnotationDocument) -> Self {
        Self { document, tool: AnnotationTool::Rectangle, color: [239, 68, 68, 255],
            thickness: 3, mosaic_block_size: 12, next_number: 1,
            gesture_start: None, gesture_current: None }
    }
    pub fn document(&self) -> &AnnotationDocument { &self.document }
    pub fn tool(&self) -> AnnotationTool { self.tool }
    pub fn color(&self) -> [u8; 4] { self.color }
    pub fn thickness(&self) -> u32 { self.thickness }
    pub fn mosaic_block_size(&self) -> u32 { self.mosaic_block_size }
    pub fn next_number(&self) -> u8 { self.next_number }
    /// Whether another numbered marker can be created in this editing session.
    pub fn can_add_number(&self) -> bool { self.next_number != 0 }
    pub fn is_gesture_active(&self) -> bool { self.gesture_start.is_some() }
    pub fn set_tool(&mut self, tool: AnnotationTool) { self.cancel_gesture(); self.tool = tool; }
    pub fn set_color(&mut self, color: [u8; 4]) { self.color = color; }
    pub fn set_thickness(&mut self, thickness: u32) -> Result<()> {
        if !(1..=64).contains(&thickness) { bail!("标注笔画宽度必须在 1–64 之间"); }
        self.thickness = thickness; Ok(())
    }
    pub fn set_mosaic_block_size(&mut self, block_size: u32) -> Result<()> {
        if !(2..=256).contains(&block_size) { bail!("马赛克像素块尺寸必须在 2–256 之间"); }
        self.mosaic_block_size = block_size; Ok(())
    }
    pub fn pointer_down(&mut self, point: (u32, u32)) -> Result<()> {
        if self.gesture_start.is_some() { bail!("已有标注手势正在进行"); }
        if self.tool == AnnotationTool::Number && !self.can_add_number() {
            bail!("当前编辑会话已达到 99 个序号标注上限");
        }
        let (width, height) = self.document.dimensions();
        if point.0 >= width || point.1 >= height { bail!("标注起点超出截图范围"); }
        self.gesture_start = Some(point); self.gesture_current = Some(point); Ok(())
    }
    pub fn pointer_move(&mut self, point: (u32, u32)) -> Result<()> {
        if self.gesture_start.is_none() { bail!("当前没有进行中的标注操作"); }
        let (width, height) = self.document.dimensions();
        if point.0 >= width || point.1 >= height { bail!("标注终点超出截图范围"); }
        self.gesture_current = Some(point); Ok(())
    }
    pub fn preview_annotation(&self) -> Option<Annotation> {
        self.annotation_for_gesture(self.gesture_start?, self.gesture_current?).ok()
    }
    pub fn pointer_up(&mut self, point: (u32, u32)) -> Result<bool> {
        if self.gesture_start.is_none() { bail!("当前没有进行中的标注操作"); }
        self.pointer_move(point)?;
        let start = self.gesture_start.take().context("标注起点丢失")?;
        let end = self.gesture_current.take().context("标注终点丢失")?;
        self.document.push(self.annotation_for_gesture(start, end)?)?;
        if self.tool == AnnotationTool::Number {
            self.next_number = if self.next_number >= 99 { 0 } else { self.next_number + 1 };
        }
        Ok(true)
    }
    fn annotation_for_gesture(&self, start: (u32, u32), end: (u32, u32)) -> Result<Annotation> {
        let left = start.0.min(end.0);
        let top = start.1.min(end.1);
        let width = start.0.abs_diff(end.0).checked_add(1).context("标注宽度溢出")?;
        let height = start.1.abs_diff(end.1).checked_add(1).context("标注高度溢出")?;
        Ok(match self.tool {
            AnnotationTool::Line => Annotation::Line { start, end, color: self.color, thickness: self.thickness },
            AnnotationTool::Rectangle => Annotation::Rectangle { x: left, y: top, width, height, color: self.color, thickness: self.thickness },
            AnnotationTool::Arrow => Annotation::Arrow { start, end, color: self.color, thickness: self.thickness },
            AnnotationTool::Mosaic => Annotation::Mosaic { x: left, y: top, width, height, block_size: self.mosaic_block_size },
            AnnotationTool::Number => Annotation::Number { center: start, value: self.next_number, color: self.color },
        })
    }
    pub fn cancel_gesture(&mut self) { self.gesture_start = None; self.gesture_current = None; }
    pub fn undo(&mut self) -> bool { self.cancel_gesture(); self.document.undo() }
    pub fn redo(&mut self) -> bool { self.cancel_gesture(); self.document.redo() }
    pub fn render(&self) -> Result<RgbaImage> { self.document.render() }
    /// Render the committed document plus the current drag preview without changing history.
    /// Rendering can be expensive for large captures; interactive callers should schedule it off the UI thread.
    pub fn render_preview(&self) -> Result<RgbaImage> {
        let mut image = self.document.render()?;
        if let Some(annotation) = self.preview_annotation() {
            apply_annotations(&mut image, &[annotation])?;
        }
        Ok(image)
    }
    /// Render the current committed history and optional active gesture to a PNG preview.
    /// The caller should run this on a background worker.
    pub fn save_preview_to(&self, path: impl AsRef<std::path::Path>) -> Result<()> {
        self.render_preview()?.save(path.as_ref())
            .with_context(|| format!("无法写入标注预览：{}", path.as_ref().display()))
    }
    /// Add a text label at a source-image coordinate. Rendering and export remain
    /// non-destructive; callers should refresh the preview on a background worker.
    pub fn add_text(&mut self, position: (u32, u32), text: String, font_size: u16, max_width: u32) -> Result<()> {
        self.add_text_with_style(position, text, font_size, max_width, TextEmphasis::default())
    }

    /// Add a text label with explicit font properties.
    pub fn add_text_with_style(
        &mut self, position: (u32, u32), text: String, font_size: u16,
        max_width: u32, emphasis: TextEmphasis,
    ) -> Result<()> {
        self.document.push(Annotation::Text {
            x: position.0,
            y: position.1,
            text,
            font_size,
            max_width,
            color: self.color,
            bold: emphasis.bold,
            italic: emphasis.italic,
            font_family: emphasis.font_family,
            letter_spacing: emphasis.letter_spacing,
            alignment: emphasis.alignment,
        })
    }
    /// Update text content and basic properties while preserving font emphasis.
    pub fn update_text_annotation(
        &mut self, index: usize, text: String, font_size: u16, max_width: u32, color: [u8; 4],
    ) -> Result<()> {
        let (bold, italic) = match self.document.operations().get(index) {
            Some(Annotation::Text { bold, italic, .. }) => (*bold, *italic),
            _ => bail!("选中的标注不是文字，或已不存在"),
        };
        let (font_family, letter_spacing, alignment) = match self.document.operations().get(index) {
            Some(Annotation::Text { font_family, letter_spacing, alignment, .. }) => (*font_family, *letter_spacing, *alignment),
            _ => (TextFontFamily::SansSerif, 0, TextAlignment::Left),
        };
        self.update_text_annotation_with_style(index, text, font_size, max_width, color, TextEmphasis { bold, italic, font_family, letter_spacing, alignment })
    }

    /// Update content and font emphasis together as one undoable edit.
    pub fn update_text_annotation_with_style(
        &mut self, index: usize, text: String, font_size: u16, max_width: u32,
        color: [u8; 4], emphasis: TextEmphasis,
    ) -> Result<()> {
        let Some(Annotation::Text { x, y, .. }) = self.document.operations().get(index) else {
            bail!("选中的标注不是文字，或已不存在");
        };
        self.document.replace(index, Annotation::Text {
            x: *x, y: *y, text, font_size, max_width, color,
            bold: emphasis.bold, italic: emphasis.italic, font_family: emphasis.font_family,
            letter_spacing: emphasis.letter_spacing,
            alignment: emphasis.alignment,
        })
    }

    /// Change the z-order of a text annotation by one layer.
    /// Returns its new operation index.
    pub fn move_text_annotation_layer(&mut self, index: usize, raise: bool) -> Result<usize> {
        if !matches!(self.document.operations().get(index), Some(Annotation::Text { .. })) {
            bail!("选中的标注不是文字，或已不存在");
        }
        let length = self.document.operations().len();
        let target = if raise { index.saturating_add(1).min(length - 1) } else { index.saturating_sub(1) };
        self.document.move_operation(index, target)?;
        Ok(target)
    }

    /// Move an existing text annotation without changing its content or style.
    pub fn move_text_annotation(&mut self, index: usize, position: (u32, u32)) -> Result<()> {
        let (image_width, _) = self.document.dimensions();
        let Some(Annotation::Text { text, font_size, max_width, color, bold, italic, font_family, letter_spacing, alignment, .. }) =
            self.document.operations().get(index)
        else {
            bail!("选中的标注不是文字，或已不存在");
        };
        let max_width = (*max_width).min(image_width.saturating_sub(position.0)).max(1);
        self.document.replace(index, Annotation::Text {
            x: position.0, y: position.1, text: text.clone(), font_size: *font_size,
            max_width, color: *color, bold: *bold, italic: *italic, font_family: *font_family,
            letter_spacing: *letter_spacing,
            alignment: *alignment,
        })
    }

    /// Remove a text annotation as one undoable edit.
    pub fn delete_text_annotation(&mut self, index: usize) -> Result<()> {
        if !matches!(self.document.operations().get(index), Some(Annotation::Text { .. })) {
            bail!("选中的标注不是文字，或已不存在");
        }
        self.document.remove(index)?;
        Ok(())
    }

    /// Duplicate a text annotation with a small offset, keeping it inside the image.
    pub fn duplicate_text_annotation(&mut self, index: usize) -> Result<usize> {
        let (image_width, image_height) = self.document.dimensions();
        let Some(Annotation::Text { x, y, text, font_size, max_width, color, bold, italic, font_family, letter_spacing, alignment }) =
            self.document.operations().get(index)
        else {
            bail!("选中的标注不是文字，或已不存在");
        };
        let mut next_x = x.saturating_add(16);
        let mut next_y = y.saturating_add(16);
        if next_x >= image_width { next_x = x.saturating_sub(16); }
        if next_y >= image_height { next_y = y.saturating_sub(16); }
        let next_width = (*max_width).min(image_width.saturating_sub(next_x)).max(1);
        self.document.push(Annotation::Text {
            x: next_x, y: next_y, text: text.clone(), font_size: *font_size,
            max_width: next_width, color: *color, bold: *bold, italic: *italic, font_family: *font_family,
            letter_spacing: *letter_spacing,
            alignment: *alignment,
        })?;
        Ok(self.document.operations().len() - 1)
    }

    /// Export to a new PNG. Interactive apps should call this from a background worker.
    pub fn save(&self) -> Result<super::CaptureOutput> { self.document.save() }
}

#[cfg(test)]
mod tests {
    use super::{Annotation, TextAlignment, TextFontFamily, apply_annotations};
    use image::{Rgba, RgbaImage};
    use std::sync::Arc;



    #[test]
    fn annotation_editor_builds_tool_operations_and_tracks_undo_redo() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(100, 100)));
        editor.set_tool(super::AnnotationTool::Line);
        editor.pointer_down((10, 12)).unwrap();
        editor.pointer_move((40, 42)).unwrap();
        assert!(matches!(editor.preview_annotation(), Some(Annotation::Line { .. })));
        editor.pointer_up((40, 42)).unwrap();
        editor.set_tool(super::AnnotationTool::Rectangle);
        editor.pointer_down((70, 70)).unwrap();
        editor.pointer_up((60, 55)).unwrap();
        assert!(matches!(editor.document().operations()[1], Annotation::Rectangle { x: 60, y: 55, width: 11, height: 16, .. }));
        editor.set_tool(super::AnnotationTool::Arrow);
        editor.pointer_down((5, 5)).unwrap(); editor.pointer_up((30, 30)).unwrap();
        editor.set_tool(super::AnnotationTool::Mosaic);
        editor.set_mosaic_block_size(8).unwrap();
        editor.pointer_down((80, 80)).unwrap(); editor.pointer_up((90, 90)).unwrap();
        assert!(matches!(editor.document().operations()[3], Annotation::Mosaic { x: 80, y: 80, width: 11, height: 11, block_size: 8 }));
        assert_eq!(editor.document().operations().len(), 4);
        assert!(editor.undo()); assert!(editor.document().can_redo());
        assert!(editor.redo()); assert_eq!(editor.document().operations().len(), 4);
    }

    #[test]
    fn moving_text_layer_changes_compositing_order_and_is_undoable() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(80, 80)));
        editor.add_text((4, 4), "lower".to_owned(), 16, 40).unwrap();
        editor.set_tool(super::AnnotationTool::Rectangle);
        editor.set_color([255, 0, 0, 255]);
        editor.pointer_down((10, 10)).unwrap();
        editor.pointer_up((30, 30)).unwrap();
        editor.add_text((8, 8), "upper".to_owned(), 16, 40).unwrap();

        assert_eq!(editor.move_text_annotation_layer(0, true).unwrap(), 1);
        assert!(matches!(editor.document().operations()[1], Annotation::Text { ref text, .. } if text == "lower"));
        assert!(editor.undo());
        assert!(matches!(editor.document().operations()[0], Annotation::Text { ref text, .. } if text == "lower"));
        assert!(editor.redo());
        assert!(matches!(editor.document().operations()[1], Annotation::Text { ref text, .. } if text == "lower"));
        assert_eq!(editor.move_text_annotation_layer(1, true).unwrap(), 2);
        assert_eq!(editor.move_text_annotation_layer(2, true).unwrap(), 2);
        assert_eq!(editor.move_text_annotation_layer(1, false).unwrap(), 0);
        let history_before_boundary_move = editor.document().can_undo();
        assert_eq!(editor.move_text_annotation_layer(0, false).unwrap(), 0);
        assert_eq!(editor.document().can_undo(), history_before_boundary_move);
        assert!(editor.move_text_annotation_layer(1, true).is_err());
    }

    #[test]
    fn text_tracking_is_range_checked_and_alignment_is_preserved() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(160, 100)));
        editor.add_text((8, 8), "tracking".to_owned(), 20, 120).unwrap();
        let style = super::TextEmphasis {
            bold: false,
            italic: false,
            font_family: super::TextFontFamily::NotoSansCjk,
            letter_spacing: 125,
            alignment: super::TextAlignment::Right,
        };
        editor.update_text_annotation_with_style(0, "tracking".to_owned(), 20, 120, [255, 255, 255, 255], style).unwrap();
        assert!(matches!(editor.document().operations()[0], Annotation::Text {
            font_family: super::TextFontFamily::NotoSansCjk,
            letter_spacing: 125,
            alignment: super::TextAlignment::Right,
            ..
        }));
        let invalid = Annotation::Text {
            x: 8, y: 8, text: "invalid tracking".to_owned(), font_size: 20, max_width: 120,
            color: [255, 255, 255, 255], bold: false, italic: false,
            font_family: super::TextFontFamily::SansSerif, letter_spacing: 301,
            alignment: super::TextAlignment::Left,
        };
        assert!(super::AnnotationDocument::new(RgbaImage::new(160, 100)).push(invalid).is_err());
    }

    #[test]
    fn text_emphasis_survives_edit_move_duplicate_and_history() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(160, 100)));
        editor.add_text((8, 8), "styled".to_owned(), 20, 120).unwrap();
        editor.update_text_annotation_with_style(0, "styled text".to_owned(), 22, 110, [20, 80, 220, 255], super::TextEmphasis { bold: true, italic: true, font_family: super::TextFontFamily::Serif, letter_spacing: 35, alignment: super::TextAlignment::Center }).unwrap();
        assert!(matches!(editor.document().operations()[0], Annotation::Text { bold: true, italic: true, font_family: super::TextFontFamily::Serif, letter_spacing: 35, alignment: super::TextAlignment::Center, .. }));

        editor.move_text_annotation(0, (16, 18)).unwrap();
        let duplicate = editor.duplicate_text_annotation(0).unwrap();
        assert!(matches!(editor.document().operations()[0], Annotation::Text { x: 16, y: 18, bold: true, italic: true, font_family: super::TextFontFamily::Serif, letter_spacing: 35, alignment: super::TextAlignment::Center, .. }));
        assert!(matches!(editor.document().operations()[duplicate], Annotation::Text { bold: true, italic: true, font_family: super::TextFontFamily::Serif, letter_spacing: 35, alignment: super::TextAlignment::Center, .. }));

        assert!(editor.undo());
        assert_eq!(editor.document().operations().len(), 1);
        assert!(matches!(editor.document().operations()[0], Annotation::Text { bold: true, italic: true, font_family: super::TextFontFamily::Serif, .. }));
        editor.update_text_annotation(0, "updated".to_owned(), 22, 110, [20, 80, 220, 255]).unwrap();
        assert!(matches!(editor.document().operations()[0], Annotation::Text { bold: true, italic: true, .. }));
        assert!(editor.undo());
        assert!(matches!(editor.document().operations()[0], Annotation::Text { bold: true, italic: true, .. }));
    }

    #[test]
    fn annotation_editor_renders_drag_preview_without_committing_history() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(64, 64)));
        editor.set_tool(super::AnnotationTool::Line);
        editor.pointer_down((4, 4)).unwrap();
        editor.pointer_move((30, 30)).unwrap();
        assert!(editor.pointer_down((5, 5)).is_err());
        let preview = editor.render_preview().unwrap();
        assert_ne!(preview.get_pixel(15, 15), &image::Rgba([0, 0, 0, 0]));
        assert!(editor.document().operations().is_empty());
        assert!(editor.render().unwrap().get_pixel(15, 15).0 == [0, 0, 0, 0]);
    }

    #[test]
    fn annotation_editor_validates_gestures_and_cancels_preview() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(80, 80)));
        assert!(editor.set_thickness(0).is_err()); assert!(editor.set_thickness(65).is_err());
        assert!(editor.set_thickness(5).is_ok());
        assert!(editor.set_mosaic_block_size(1).is_err()); assert!(editor.set_mosaic_block_size(24).is_ok());
        assert!(editor.pointer_move((2, 2)).is_err()); assert!(editor.pointer_down((80, 10)).is_err());
        editor.pointer_down((10, 10)).unwrap();
        assert!(editor.is_gesture_active()); assert!(editor.pointer_move((80, 10)).is_err());
        assert!(matches!(editor.preview_annotation(), Some(Annotation::Rectangle { x: 10, y: 10, width: 1, height: 1, thickness: 5, .. })));
        editor.cancel_gesture(); assert!(!editor.is_gesture_active());
        assert!(editor.preview_annotation().is_none()); assert!(editor.document().operations().is_empty());
    }

    #[test]
    fn annotation_editor_numbers_increment_and_invalid_number_does_not_commit() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(64, 64)));
        editor.set_tool(super::AnnotationTool::Number);
        editor.pointer_down((2, 2)).unwrap(); assert!(editor.pointer_up((2, 2)).is_err());
        assert_eq!(editor.document().operations().len(), 0);
        editor.pointer_down((20, 20)).unwrap(); editor.pointer_up((20, 20)).unwrap();
        assert_eq!(editor.next_number(), 2);
        assert!(matches!(editor.document().operations()[0], Annotation::Number { value: 1, .. }));
        assert!(editor.undo()); assert_eq!(editor.next_number(), 2);
    }

    #[test]
    fn annotation_editor_stops_after_99_numbered_markers_instead_of_repeating_99() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(64, 64)));
        editor.set_tool(super::AnnotationTool::Number);
        for expected in 1..=99 {
            editor.pointer_down((20, 20)).unwrap();
            editor.pointer_up((20, 20)).unwrap();
            assert!(matches!(
                editor.document().operations().last(),
                Some(Annotation::Number { value, .. }) if *value == expected
            ));
        }
        assert!(!editor.can_add_number());
        assert_eq!(editor.next_number(), 0);
        assert!(editor.pointer_down((20, 20)).unwrap_err().to_string().contains("99 个序号"));
        assert_eq!(editor.document().operations().len(), 99);
    }

    #[test]
    fn failed_pointer_up_keeps_last_valid_point_and_can_be_retried() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(32, 32)));
        editor.set_tool(super::AnnotationTool::Line);
        editor.pointer_down((2, 2)).unwrap();
        editor.pointer_move((12, 12)).unwrap();
        assert!(editor.pointer_up((32, 12)).is_err());
        assert!(editor.is_gesture_active());
        assert!(matches!(editor.preview_annotation(), Some(Annotation::Line { end: (12, 12), .. })));
        editor.pointer_up((20, 20)).unwrap();
        assert!(!editor.is_gesture_active());
        assert_eq!(editor.document().operations().len(), 1);
    }

    #[test]
    fn canvas_transform_preserves_aspect_ratio_and_maps_letterboxed_points() {
        let transform = super::AnnotationCanvasTransform::fit((1600, 900), (10.0, 20.0, 500.0, 500.0)).unwrap();
        let (x, y, width, height) = transform.image_bounds();
        assert!((x - 10.0).abs() < 0.001);
        assert!((y - 129.375).abs() < 0.001);
        assert!((width - 500.0).abs() < 0.001);
        assert!((height - 281.25).abs() < 0.001);
        assert_eq!(transform.map_point((10.0, 129.375)), Some((0, 0)));
        assert_eq!(transform.map_point((509.9, 410.6)), Some((1599, 899)));
        assert_eq!(transform.map_point((250.0, 50.0)), None);
        assert_eq!(transform.map_point((510.0, 200.0)), None);
    }

    #[test]
    fn canvas_transform_handles_portrait_images_and_rejects_invalid_bounds() {
        let transform = super::AnnotationCanvasTransform::fit((600, 1200), (5.0, 7.0, 800.0, 400.0)).unwrap();
        let (x, y, width, height) = transform.image_bounds();
        assert!((x - 305.0).abs() < 0.001);
        assert!((y - 7.0).abs() < 0.001);
        assert!((width - 200.0).abs() < 0.001);
        assert!((height - 400.0).abs() < 0.001);
        assert!(super::AnnotationCanvasTransform::fit((0, 10), (0.0, 0.0, 100.0, 100.0)).is_err());
        assert!(super::AnnotationCanvasTransform::fit((10, 10), (0.0, 0.0, f32::INFINITY, 100.0)).is_err());
        assert_eq!(transform.map_point((f32::NAN, 10.0)), None);
        assert_eq!(transform.map_point((305.0 + 200.0, 100.0)), None);
    }

    #[test]
    fn text_annotation_renders_into_the_image_and_respects_its_origin() {
        let mut image = RgbaImage::from_pixel(320, 120, Rgba([0, 0, 0, 255]));
        apply_annotations(&mut image, &[Annotation::Text {
            x: 12,
            y: 10,
            text: "Screenshot text".to_owned(),
            font_size: 28,
            max_width: 280,
            color: [255, 40, 20, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }]).unwrap();
        let changed = image.pixels().filter(|pixel| **pixel != Rgba([0, 0, 0, 255])).count();
        assert!(changed > 10, "text rasterization should change visible pixels");
        assert_eq!(image.get_pixel(0, 0), &Rgba([0, 0, 0, 255]));
    }

    #[test]
    fn text_annotation_uses_the_selected_foreground_color() {
        let mut image = RgbaImage::from_pixel(320, 120, Rgba([0, 0, 0, 255]));
        apply_annotations(&mut image, &[Annotation::Text {
            x: 12,
            y: 10,
            text: "Color".to_owned(),
            font_size: 28,
            max_width: 280,
            color: [18, 210, 92, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }]).unwrap();
        assert!(image.pixels().any(|pixel| {
            pixel[1] > 120 && pixel[1] > pixel[0] * 2 && pixel[1] > pixel[2]
        }), "rendered glyphs should use the configured green color");
    }

    #[test]
    fn text_annotation_rejects_invalid_content_and_bounds_before_mutation() {
        let mut image = RgbaImage::from_pixel(80, 60, Rgba([10, 20, 30, 255]));
        let before = image.clone();
        assert!(apply_annotations(&mut image, &[Annotation::Text {
            x: 10, y: 10, text: "   ".to_owned(), font_size: 20, max_width: 40, color: [255, 255, 255, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }]).is_err());
        assert!(apply_annotations(&mut image, &[Annotation::Text {
            x: 70, y: 10, text: "outside".to_owned(), font_size: 20, max_width: 20, color: [255, 255, 255, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }]).is_err());
        assert!(apply_annotations(&mut image, &[Annotation::Text {
            x: 10, y: 10, text: "bad size".to_owned(), font_size: 7, max_width: 40, color: [255, 255, 255, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }]).is_err());
        assert!(apply_annotations(&mut image, &[Annotation::Text {
            x: 10, y: 10, text: "bad tracking".to_owned(), font_size: 20, max_width: 40, color: [255, 255, 255, 255],
            bold: false, italic: false, font_family: TextFontFamily::SansSerif,
            letter_spacing: 301, alignment: TextAlignment::Left,
        }]).is_err());
        assert_eq!(image, before);
    }

    #[test]
    fn editor_can_add_text_as_a_non_destructive_history_operation() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(240, 100)));
        editor.set_color([20, 120, 240, 255]);
        editor.add_text((8, 8), "A label".to_owned(), 18, 180).unwrap();
        assert!(matches!(editor.document().operations().first(), Some(Annotation::Text { color: [20, 120, 240, 255], .. })));
        assert!(editor.undo());
        assert!(editor.document().operations().is_empty());
        assert!(editor.redo());
        assert_eq!(editor.document().operations().len(), 1);
    }

    #[test]
    fn draws_line_rectangle_arrow_and_number_markers() {
        let mut image = RgbaImage::from_pixel(64, 48, Rgba([0, 0, 0, 255]));
        apply_annotations(&mut image, &[
            Annotation::Line { start: (1, 1), end: (12, 1), color: [255, 0, 0, 255], thickness: 1 },
            Annotation::Rectangle { x: 2, y: 4, width: 12, height: 10, color: [0, 255, 0, 255], thickness: 2 },
            Annotation::Arrow { start: (20, 20), end: (42, 20), color: [0, 0, 255, 255], thickness: 2 },
            Annotation::Number { center: (52, 30), value: 12, color: [255, 128, 0, 255] },
        ]).unwrap();

        assert_eq!(image.get_pixel(5, 1), &Rgba([255, 0, 0, 255]));
        assert_eq!(image.get_pixel(2, 8), &Rgba([0, 255, 0, 255]));
        assert_eq!(image.get_pixel(42, 20), &Rgba([0, 0, 255, 255]));
        assert_eq!(image.get_pixel(52, 22), &Rgba([255, 128, 0, 255]));
        assert_eq!(image.get_pixel(52, 30), &Rgba([255, 255, 255, 255]));
    }

    #[test]
    fn thick_strokes_and_edge_arrows_stay_inside_the_canvas() {
        let mut image = RgbaImage::from_pixel(24, 24, Rgba([0, 0, 0, 255]));
        apply_annotations(&mut image, &[
            Annotation::Line { start: (3, 5), end: (18, 5), color: [255, 0, 0, 255], thickness: 4 },
            Annotation::Arrow { start: (18, 18), end: (0, 18), color: [0, 255, 0, 255], thickness: 1 },
        ]).unwrap();

        assert_eq!(image.get_pixel(8, 3), &Rgba([255, 0, 0, 255]));
        assert_eq!(image.get_pixel(8, 6), &Rgba([255, 0, 0, 255]));
        assert_eq!(image.get_pixel(0, 18), &Rgba([0, 255, 0, 255]));
    }

    #[test]
    fn mosaic_pixelates_only_its_selected_rectangle() {
        let mut image = RgbaImage::from_fn(8, 8, |x, y| Rgba([x as u8 * 20, y as u8 * 20, 0, 255]));
        let outside = *image.get_pixel(7, 7);
        apply_annotations(&mut image, &[Annotation::Mosaic { x: 1, y: 1, width: 5, height: 5, block_size: 2 }]).unwrap();
        assert_eq!(image.get_pixel(1, 1), image.get_pixel(2, 2));
        assert_eq!(*image.get_pixel(7, 7), outside);
    }

    #[test]
    fn annotated_export_preserves_original_and_writes_a_new_png() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let source = std::env::temp_dir().join(format!(
            "newtools-annotation-source-{}-{timestamp}.png",
            std::process::id()
        ));
        let original = RgbaImage::from_pixel(48, 48, Rgba([30, 40, 50, 255]));
        original.save(&source).unwrap();

        let output = super::annotate_capture(&source, &[
            Annotation::Number { center: (24, 24), value: 3, color: [255, 0, 0, 255] },
        ]).unwrap();

        let original_after = image::open(&source).unwrap().to_rgba8();
        let annotated = image::open(&output.path).unwrap().to_rgba8();
        assert_eq!(original_after, original);
        assert_eq!(annotated.dimensions(), original.dimensions());
        assert_ne!(annotated, original);
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(output.path).unwrap();
    }

    #[test]
    fn cloned_annotation_editors_share_the_immutable_original_image() {
        let document = super::AnnotationDocument::new(RgbaImage::new(8, 8));
        let first = super::AnnotationEditor::new(document);
        let second = first.clone();
        assert!(Arc::ptr_eq(&first.document.original, &second.document.original));
    }

    #[test]
    fn annotation_document_supports_undo_redo_and_discards_redo_branch() {
        let original = RgbaImage::from_pixel(32, 32, Rgba([0, 0, 0, 255]));
        let mut document = super::AnnotationDocument::new(original.clone());
        let red = Annotation::Line { start: (2, 2), end: (12, 2), color: [255, 0, 0, 255], thickness: 1 };
        let green = Annotation::Line { start: (2, 4), end: (12, 4), color: [0, 255, 0, 255], thickness: 1 };
        document.push(red).unwrap();
        document.push(green).unwrap();
        assert!(document.can_undo());
        assert!(!document.can_redo());
        assert!(document.undo());
        assert!(document.can_redo());
        let undone = document.render().unwrap();
        assert_eq!(undone.get_pixel(5, 2), &Rgba([255, 0, 0, 255]));
        assert_eq!(undone.get_pixel(5, 4), &Rgba([0, 0, 0, 255]));
        assert!(document.redo());
        assert_eq!(document.render().unwrap().get_pixel(5, 4), &Rgba([0, 255, 0, 255]));
        assert!(document.undo());
        document.push(Annotation::Rectangle { x: 2, y: 8, width: 8, height: 8, color: [0, 0, 255, 255], thickness: 1 }).unwrap();
        assert!(!document.can_redo());
        assert_eq!(document.operations().len(), 2);
        assert!(document.undo());
        assert_eq!(document.render().unwrap().get_pixel(5, 2), &Rgba([255, 0, 0, 255]));
        assert!(document.undo());
        assert_eq!(document.render().unwrap(), original);
    }

    #[test]
    fn annotation_document_opens_existing_capture_and_exports_without_overwriting_it() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let source = std::env::temp_dir().join(format!(
            "newtools-annotation-document-{}-{timestamp}.png", std::process::id()
        ));
        let original = RgbaImage::from_pixel(40, 36, Rgba([18, 28, 38, 255]));
        original.save(&source).unwrap();

        let mut document = super::AnnotationDocument::open(&source).unwrap();
        assert_eq!(document.dimensions(), (40, 36));
        document.push(Annotation::Line {
            start: (2, 2), end: (20, 2), color: [255, 0, 0, 255], thickness: 2,
        }).unwrap();
        let output = document.save().unwrap();

        assert_eq!(image::open(&source).unwrap().to_rgba8(), original);
        let exported = image::open(&output.path).unwrap().to_rgba8();
        assert_eq!(exported.dimensions(), (40, 36));
        assert_eq!(exported.get_pixel(8, 2), &Rgba([255, 0, 0, 255]));
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(output.path).unwrap();
    }

    #[test]
    fn annotation_document_reports_unreadable_source_path() {
        let missing = std::env::temp_dir().join(format!(
            "newtools-missing-annotation-{}.png", std::process::id()
        ));
        let error = super::AnnotationDocument::open(&missing).unwrap_err();
        assert!(error.to_string().contains("无法打开待编辑截图"));
    }

    #[test]
    fn annotation_document_replaces_operations_with_undo_redo_and_branch_truncation() {
        let mut document = super::AnnotationDocument::new(RgbaImage::new(64, 48));
        document.push(Annotation::Text {
            x: 4, y: 4, text: "before".to_owned(), font_size: 18, max_width: 40,
            color: [255, 0, 0, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }).unwrap();
        document.replace(0, Annotation::Text {
            x: 8, y: 9, text: "after".to_owned(), font_size: 22, max_width: 48,
            color: [0, 255, 0, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }).unwrap();
        assert!(matches!(
            document.operations().first(),
            Some(Annotation::Text { x: 8, y: 9, text, font_size: 22, .. }) if text == "after"
        ));
        assert!(document.undo());
        assert!(matches!(
            document.operations().first(),
            Some(Annotation::Text { x: 4, y: 4, text, font_size: 18, .. }) if text == "before"
        ));
        assert!(document.redo());
        assert!(matches!(
            document.operations().first(),
            Some(Annotation::Text { text, .. }) if text == "after"
        ));
        assert!(document.undo());
        document.push(Annotation::Number {
            center: (30, 30), value: 1, color: [255, 0, 0, 255],
        }).unwrap();
        assert!(!document.can_redo());
        assert!(matches!(document.operations().first(), Some(Annotation::Text { text, .. }) if text == "before"));
        assert!(matches!(document.operations().get(1), Some(Annotation::Number { value: 1, .. })));
    }

    #[test]
    fn invalid_annotation_replacement_preserves_state_and_redo_history() {
        let mut document = super::AnnotationDocument::new(RgbaImage::new(64, 48));
        document.push(Annotation::Text {
            x: 4, y: 4, text: "first".to_owned(), font_size: 18, max_width: 40,
            color: [255, 0, 0, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }).unwrap();
        document.push(Annotation::Number {
            center: (30, 30), value: 1, color: [255, 0, 0, 255],
        }).unwrap();
        assert!(document.undo());
        let before = document.operations().to_vec();
        assert!(document.replace(0, Annotation::Text {
            x: 63, y: 4, text: "invalid".to_owned(), font_size: 18, max_width: 40,
            color: [255, 0, 0, 255],
        
            bold: false,
            italic: false,
            font_family: TextFontFamily::SansSerif,
            letter_spacing: 0,
            alignment: TextAlignment::Left,
        }).is_err());
        assert_eq!(document.operations(), before);
        assert!(document.can_redo());
        assert!(document.redo());
        assert_eq!(document.operations().len(), 2);
    }

    #[test]
    fn annotation_editor_moves_and_updates_only_text_annotations() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(100, 80)));
        editor.add_text((4, 5), "初始文字".to_owned(), 18, 60).unwrap();
        editor.move_text_annotation(0, (12, 14)).unwrap();
        assert!(matches!(
            editor.document().operations().first(),
            Some(Annotation::Text { x: 12, y: 14, text, font_size: 18, .. }) if text == "初始文字"
        ));
        editor.update_text_annotation(0, "修改后的文字".to_owned(), 24, 72, [0, 120, 255, 255]).unwrap();
        assert!(matches!(
            editor.document().operations().first(),
            Some(Annotation::Text {
                x: 12, y: 14, text, font_size: 24, max_width: 72,
                color: [0, 120, 255, 255], ..
            }) if text == "修改后的文字"
        ));
        assert!(editor.undo());
        assert!(matches!(
            editor.document().operations().first(),
            Some(Annotation::Text { text, font_size: 18, .. }) if text == "初始文字"
        ));
        assert!(editor.undo());
        assert!(matches!(
            editor.document().operations().first(),
            Some(Annotation::Text { x: 4, y: 5, .. })
        ));
        assert!(editor.move_text_annotation(99, (2, 2)).is_err());
    }

    #[test]
    fn text_annotation_delete_and_duplicate_are_undoable() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(100, 80)));
        editor.add_text((90, 70), "caption".to_owned(), 18, 10).unwrap();
        let duplicate_index = editor.duplicate_text_annotation(0).unwrap();
        assert_eq!(duplicate_index, 1);
        assert!(matches!(
            editor.document().operations().get(1),
            Some(Annotation::Text { x: 74, y: 54, max_width: 10, text, .. }) if text == "caption"
        ));
        assert!(editor.undo());
        assert_eq!(editor.document().operations().len(), 1);
        assert!(editor.redo());
        assert_eq!(editor.document().operations().len(), 2);
        editor.delete_text_annotation(0).unwrap();
        assert_eq!(editor.document().operations().len(), 1);
        assert!(editor.undo());
        assert_eq!(editor.document().operations().len(), 2);
        assert!(editor.delete_text_annotation(9).is_err());
        assert_eq!(editor.document().operations().len(), 2);
    }

    #[test]
    fn moving_text_annotation_clamps_width_to_the_remaining_image_area() {
        let mut editor = super::AnnotationEditor::new(super::AnnotationDocument::new(RgbaImage::new(100, 80)));
        editor.add_text((4, 5), "edge label".to_owned(), 18, 80).unwrap();
        editor.move_text_annotation(0, (90, 12)).unwrap();
        assert!(matches!(
            editor.document().operations().first(),
            Some(Annotation::Text { x: 90, y: 12, max_width: 10, text, .. }) if text == "edge label"
        ));
        assert!(editor.undo());
        assert!(matches!(
            editor.document().operations().first(),
            Some(Annotation::Text { x: 4, y: 5, max_width: 80, .. })
        ));
    }

    #[test]
    fn annotation_document_rejects_invalid_operations_without_changing_history() {
        let mut document = super::AnnotationDocument::new(RgbaImage::from_pixel(16, 16, Rgba([0, 0, 0, 255])));
        assert!(document.push(Annotation::Rectangle { x: 1, y: 1, width: 0, height: 3, color: [1, 2, 3, 255], thickness: 1 }).is_err());
        assert!(document.operations().is_empty());
        assert!(!document.can_undo());
    }

    #[test]
    fn rejects_invalid_batch_before_changing_any_pixels() {
        let mut image = RgbaImage::from_pixel(16, 16, Rgba([10, 20, 30, 255]));
        let before = image.clone();
        let result = apply_annotations(&mut image, &[
            Annotation::Line { start: (1, 1), end: (8, 8), color: [255, 0, 0, 255], thickness: 2 },
            Annotation::Mosaic { x: 15, y: 15, width: 2, height: 2, block_size: 4 },
        ]);
        assert!(result.is_err());
        assert_eq!(image, before);
    }

    #[test]
    fn rejects_zero_size_and_excessive_strokes_and_invalid_numbers() {
        let mut image = RgbaImage::from_pixel(32, 32, Rgba([0, 0, 0, 255]));
        assert!(apply_annotations(&mut image, &[Annotation::Rectangle { x: 1, y: 1, width: 0, height: 4, color: [1, 2, 3, 255], thickness: 1 }]).is_err());
        assert!(apply_annotations(&mut image, &[Annotation::Line { start: (1, 1), end: (2, 2), color: [1, 2, 3, 255], thickness: 65 }]).is_err());
        assert!(apply_annotations(&mut image, &[Annotation::Number { center: (16, 16), value: 0, color: [1, 2, 3, 255] }]).is_err());
    }
}
