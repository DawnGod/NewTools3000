use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use xcap::{Monitor, Window};

pub mod annotation;
pub mod long_capture;

pub use long_capture::{stitch_vertical_capture_files, stitch_vertical_images};
pub use long_capture::stitch_vertical_capture_files;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MonitorInfo {
    pub id: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app_name: String,
    pub width: u32,
    pub height: u32,
}

/// A normalized rectangle produced by a pointer drag, in monitor-local pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopPoint {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopSelection {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Shared desktop-space drag state for synchronized per-display overlays.
/// Every overlay derives its local segment from the same physical selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DesktopSelectionState {
    start: Option<DesktopPoint>,
    current: Option<DesktopPoint>,
}

impl DesktopSelectionState {
    pub fn begin(&mut self, point: DesktopPoint) -> Result<()> {
        if self.start.is_some() {
            bail!("已有正在进行的桌面选区");
        }
        self.start = Some(point);
        self.current = Some(point);
        Ok(())
    }

    pub fn update(&mut self, point: DesktopPoint) -> Result<()> {
        if self.start.is_none() {
            bail!("尚未开始桌面选区");
        }
        self.current = Some(point);
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.start.is_some()
    }

    pub fn selection(&self) -> Result<Option<DesktopSelection>> {
        let (Some(start), Some(current)) = (self.start, self.current) else {
            return Ok(None);
        };
        if start.x == current.x || start.y == current.y {
            return Ok(None);
        }
        desktop_selection_from_points(start, current).map(Some)
    }

    /// Return each intersecting display's local logical overlay rectangle.
    pub fn display_segments(
        &self,
        maps: &[DisplayCoordinateMap],
    ) -> Result<Vec<(usize, LogicalSelectionRect)>> {
        let Some(selection) = self.selection()? else {
            return Ok(Vec::new());
        };
        maps.iter()
            .enumerate()
            .filter_map(|(index, map)| match logical_selection_for_display(selection, map) {
                Ok(Some(rect)) => Some(Ok((index, rect))),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    /// Reset the drag even if normalization fails for a zero-area selection.
    pub fn finish(&mut self) -> Result<DesktopSelection> {
        let start = self.start.take().context("尚未开始桌面选区")?;
        let current = self.current.take().unwrap_or(start);
        desktop_selection_from_points(start, current)
    }

    pub fn cancel(&mut self) {
        self.start = None;
        self.current = None;
    }
}

/// A desktop-wide selection session shared by all per-display overlay windows.
/// Input coordinates are local to the display that received the pointer event;
/// selection geometry and output segments are always kept in physical desktop space.
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopSelectionSession {
    maps: Vec<DisplayCoordinateMap>,
    state: DesktopSelectionState,
}

impl DesktopSelectionSession {
    pub fn new(maps: Vec<DisplayCoordinateMap>) -> Result<Self> {
        if maps.is_empty() {
            bail!("没有可用于桌面选区的显示器映射");
        }
        for map in &maps {
            if !map.logical_x.is_finite()
                || !map.logical_y.is_finite()
                || !map.logical_width.is_finite()
                || !map.logical_height.is_finite()
                || map.logical_width <= 0.0
                || map.logical_height <= 0.0
                || !(map.logical_x + map.logical_width).is_finite()
                || !(map.logical_y + map.logical_height).is_finite()
                || map.physical.width == 0
                || map.physical.height == 0
                || map.physical.width > i32::MAX as u32
                || map.physical.height > i32::MAX as u32
                || map.physical.x.checked_add(map.physical.width as i32).is_none()
                || map.physical.y.checked_add(map.physical.height as i32).is_none()
            {
                bail!("桌面选区包含无效的显示器映射");
            }
        }
        Ok(Self { maps, state: DesktopSelectionState::default() })
    }

    fn map_local_point(&self, display_index: usize, point: (f32, f32)) -> Result<DesktopPoint> {
        // Event coordinates are local to the window that actually received the
        // event. Native pointer capture may keep routing movement to the source
        // overlay even after the cursor crosses onto another monitor, so those
        // coordinates must continue using the source window's DPI. If the OS
        // routes an event to another overlay, that overlay passes its own index
        // and therefore uses its own DPI map.
        let source = self.maps.get(display_index).context("选区事件来自未知显示器")?;
        desktop_point_from_capture_window_local(point, source)
    }

    pub fn begin(&mut self, display_index: usize, point: (f32, f32)) -> Result<()> {
        let point = self.map_local_point(display_index, point)?;
        self.state.begin(point)
    }

    pub fn update(&mut self, display_index: usize, point: (f32, f32)) -> Result<()> {
        let point = self.map_local_point(display_index, point)?;
        self.state.update(point)
    }

    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    pub fn selection(&self) -> Result<Option<DesktopSelection>> {
        self.state.selection()
    }

    pub fn display_segments(&self) -> Result<Vec<(usize, LogicalSelectionRect)>> {
        self.state.display_segments(&self.maps)
    }

    pub fn finish(&mut self) -> Result<DesktopSelection> {
        self.state.finish()
    }

    pub fn cancel(&mut self) {
        self.state.cancel();
    }
}

/// A GPUI logical display rectangle paired with its XCap physical desktop bounds.
/// Logical rectangles must be taken from the same GPUI display snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayCoordinateMap {
    pub logical_x: f32,
    pub logical_y: f32,
    pub logical_width: f32,
    pub logical_height: f32,
    pub physical: MonitorBounds,
}

/// A GPUI display's logical desktop bounds, captured from one display snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalDisplayBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Pair GPUI displays with XCap monitors using their physical geometry and
/// per-monitor scale factor. Ambiguous or incomplete matches are rejected;
/// enumeration order and display names are never used as identity.
pub fn match_display_coordinate_maps(
    displays: &[LogicalDisplayBounds],
    monitors: &[MonitorInfo],
) -> Result<Vec<DisplayCoordinateMap>> {
    const GEOMETRY_TOLERANCE_PX: f32 = 1.5;

    if displays.is_empty() || displays.len() != monitors.len() {
        bail!("GPUI 与 XCap 的显示器数量不一致，无法建立可靠映射");
    }

    let mut maps = Vec::with_capacity(displays.len());
    let mut used_monitor_ids = std::collections::HashSet::new();

    for monitor in monitors {
        if !monitor.scale_factor.is_finite()
            || monitor.scale_factor <= 0.0
            || monitor.width == 0
            || monitor.height == 0
            || monitor.width > i32::MAX as u32
            || monitor.height > i32::MAX as u32
            || monitor.x.checked_add(monitor.width as i32).is_none()
            || monitor.y.checked_add(monitor.height as i32).is_none()
        {
            bail!("XCap 返回了无效的显示器缩放比例或物理边界");
        }
    }

    for display in displays {
        if !display.x.is_finite()
            || !display.y.is_finite()
            || !display.width.is_finite()
            || !display.height.is_finite()
            || display.width <= 0.0
            || display.height <= 0.0
            || !(display.x + display.width).is_finite()
            || !(display.y + display.height).is_finite()
        {
            bail!("GPUI 返回了无效的显示器逻辑边界");
        }

        let mut matches = monitors.iter().filter(|monitor| {
            let scale = monitor.scale_factor;
            let expected = [
                display.x * scale,
                display.y * scale,
                display.width * scale,
                display.height * scale,
            ];
            let actual = [
                monitor.x as f32,
                monitor.y as f32,
                monitor.width as f32,
                monitor.height as f32,
            ];
            expected.iter().zip(actual).all(|(expected, actual)| {
                expected.is_finite()
                    && (*expected - actual).abs() <= GEOMETRY_TOLERANCE_PX
            })
        });

        let monitor = matches.next().context(
            "无法根据显示器位置、尺寸和缩放比例匹配 GPUI 与 XCap 显示器",
        )?;
        if matches.next().is_some() {
            bail!("多个 XCap 显示器匹配同一个 GPUI 显示器，拒绝猜测映射关系");
        }
        if !used_monitor_ids.insert(monitor.id) {
            bail!("多个 GPUI 显示器匹配到同一个 XCap 显示器");
        }

        maps.push(DisplayCoordinateMap {
            logical_x: display.x,
            logical_y: display.y,
            logical_width: display.width,
            logical_height: display.height,
            physical: MonitorBounds {
                x: monitor.x,
                y: monitor.y,
                width: monitor.width,
                height: monitor.height,
            },
        });
    }

    if used_monitor_ids.len() != monitors.len() {
        bail!("存在未匹配的 XCap 显示器，拒绝建立不完整映射");
    }

    Ok(maps)
}

fn map_logical_point(point: (f32, f32), maps: &[DisplayCoordinateMap]) -> Result<DesktopPoint> {
    if !point.0.is_finite() || !point.1.is_finite() {
        bail!("拖拽坐标不是有效数字");
    }
    let valid_map = |map: &&DisplayCoordinateMap| {
        map.logical_x.is_finite()
            && map.logical_y.is_finite()
            && map.logical_width.is_finite()
            && map.logical_height.is_finite()
            && map.logical_width > 0.0
            && map.logical_height > 0.0
            && (map.logical_x + map.logical_width).is_finite()
            && (map.logical_y + map.logical_height).is_finite()
            && map.physical.width > 0
            && map.physical.height > 0
            && map.physical.width <= i32::MAX as u32
            && map.physical.height <= i32::MAX as u32
            && map.physical.x.checked_add(map.physical.width as i32).is_some()
            && map.physical.y.checked_add(map.physical.height as i32).is_some()
    };
    // Half-open bounds give a shared seam to the display that starts there.
    let mut interior = maps.iter().filter(|map| {
        valid_map(map)
            && point.0 >= map.logical_x
            && point.1 >= map.logical_y
            && point.0 < map.logical_x + map.logical_width
            && point.1 < map.logical_y + map.logical_height
    });
    let map = match interior.next() {
        Some(map) => {
            if interior.next().is_some() {
                bail!("鼠标位置同时匹配多个显示器，显示器坐标映射存在重叠");
            }
            map
        }
        None => {
            // Allow an outer edge for drag endpoints when no neighboring
            // display owns the point through its half-open interior.
            let mut edges = maps.iter().filter(|map| {
                valid_map(map)
                    && point.0 >= map.logical_x
                    && point.1 >= map.logical_y
                    && point.0 <= map.logical_x + map.logical_width
                    && point.1 <= map.logical_y + map.logical_height
            });
            let edge = edges.next().context("鼠标位置不在任何可捕获显示器内")?;
            if edges.next().is_some() {
                bail!("鼠标位置同时匹配多个显示器边缘，显示器坐标映射存在重叠");
            }
            edge
        }
    };
    let x_ratio = map.physical.width as f64 / map.logical_width as f64;
    let y_ratio = map.physical.height as f64 / map.logical_height as f64;
    let x = map.physical.x as f64 + (point.0 - map.logical_x) as f64 * x_ratio;
    let y = map.physical.y as f64 + (point.1 - map.logical_y) as f64 * y_ratio;
    if !x.is_finite() || !y.is_finite()
        || x < i32::MIN as f64 || x > i32::MAX as f64
        || y < i32::MIN as f64 || y > i32::MAX as f64
    {
        bail!("显示器坐标转换溢出");
    }
    Ok(DesktopPoint { x: x.round() as i32, y: y.round() as i32 })
}

/// A monitor-local logical rectangle used to paint one segment of a
/// desktop-wide selection overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogicalSelectionRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Intersects a physical desktop selection with one monitor and converts the
/// visible segment into that monitor's logical window coordinates.
pub fn logical_selection_for_display(
    selection: DesktopSelection,
    map: &DisplayCoordinateMap,
) -> Result<Option<LogicalSelectionRect>> {
    if !map.logical_x.is_finite()
        || !map.logical_y.is_finite()
        || !map.logical_width.is_finite()
        || !map.logical_height.is_finite()
        || map.logical_width <= 0.0
        || map.logical_height <= 0.0
        || !(map.logical_x + map.logical_width).is_finite()
        || !(map.logical_y + map.logical_height).is_finite()
        || map.physical.width == 0
        || map.physical.height == 0
        || map.physical.width > i32::MAX as u32
        || map.physical.height > i32::MAX as u32
        || map.physical.x.checked_add(map.physical.width as i32).is_none()
        || map.physical.y.checked_add(map.physical.height as i32).is_none()
        || selection.width == 0
        || selection.height == 0
        || i32::try_from(selection.width).is_err()
        || i32::try_from(selection.height).is_err()
        || selection.x.checked_add(selection.width as i32).is_none()
        || selection.y.checked_add(selection.height as i32).is_none()
    {
        bail!("显示器选区映射参数无效");
    }

    let monitor_right = i64::from(map.physical.x) + i64::from(map.physical.width);
    let monitor_bottom = i64::from(map.physical.y) + i64::from(map.physical.height);
    let selection_right = i64::from(selection.x) + i64::from(selection.width);
    let selection_bottom = i64::from(selection.y) + i64::from(selection.height);
    let left = i64::from(selection.x).max(i64::from(map.physical.x));
    let top = i64::from(selection.y).max(i64::from(map.physical.y));
    let right = selection_right.min(monitor_right);
    let bottom = selection_bottom.min(monitor_bottom);
    if right <= left || bottom <= top {
        return Ok(None);
    }

    let scale_x = map.logical_width as f64 / map.physical.width as f64;
    let scale_y = map.logical_height as f64 / map.physical.height as f64;
    let rect = LogicalSelectionRect {
        x: ((left - i64::from(map.physical.x)) as f64 * scale_x) as f32,
        y: ((top - i64::from(map.physical.y)) as f64 * scale_y) as f32,
        width: ((right - left) as f64 * scale_x) as f32,
        height: ((bottom - top) as f64 * scale_y) as f32,
    };
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
    {
        bail!("显示器选区逻辑坐标转换溢出");
    }
    Ok(Some(rect))
}

/// Converts points relative to one capture window into physical desktop
/// coordinates. Endpoints intentionally may lie outside the source display:
/// native pointer capture keeps reporting drag coordinates relative to the
/// originating window while the pointer crosses monitor boundaries.
pub fn desktop_point_from_capture_window_local(
    point: (f32, f32),
    map: &DisplayCoordinateMap,
) -> Result<DesktopPoint> {
    if !point.0.is_finite()
        || !point.1.is_finite()
        || !map.logical_x.is_finite()
        || !map.logical_y.is_finite()
        || !map.logical_width.is_finite()
        || !map.logical_height.is_finite()
        || map.logical_width <= 0.0
        || map.logical_height <= 0.0
        || !(map.logical_x + map.logical_width).is_finite()
        || !(map.logical_y + map.logical_height).is_finite()
        || map.physical.width == 0
        || map.physical.height == 0
        || map.physical.width > i32::MAX as u32
        || map.physical.height > i32::MAX as u32
        || map.physical.x.checked_add(map.physical.width as i32).is_none()
        || map.physical.y.checked_add(map.physical.height as i32).is_none()
    {
        bail!("拖拽窗口坐标映射无效");
    }

    let x = map.physical.x as f64
        + point.0 as f64 * map.physical.width as f64 / map.logical_width as f64;
    let y = map.physical.y as f64
        + point.1 as f64 * map.physical.height as f64 / map.logical_height as f64;
    if !x.is_finite() || !y.is_finite()
        || x < i32::MIN as f64 || x > i32::MAX as f64
        || y < i32::MIN as f64 || y > i32::MAX as f64
    {
        bail!("拖拽窗口坐标转换溢出");
    }
    Ok(DesktopPoint { x: x.round() as i32, y: y.round() as i32 })
}

/// Converts a drag in the originating capture window into a desktop-wide
/// physical selection. The end point may be beyond that window's display.
pub fn desktop_selection_from_capture_window_points(
    start: (f32, f32),
    end: (f32, f32),
    map: &DisplayCoordinateMap,
) -> Result<DesktopSelection> {
    desktop_selection_from_points(
        desktop_point_from_capture_window_local(start, map)?,
        desktop_point_from_capture_window_local(end, map)?,
    )
}

/// Converts GPUI desktop-space endpoints to XCap physical desktop coordinates.
/// Each endpoint is mapped using the scale ratio of the display it belongs to.
pub fn desktop_selection_from_logical_points(
    start: (f32, f32),
    end: (f32, f32),
    maps: &[DisplayCoordinateMap],
) -> Result<DesktopSelection> {
    if maps.is_empty() {
        bail!("没有可用于坐标转换的显示器");
    }
    desktop_selection_from_points(map_logical_point(start, maps)?, map_logical_point(end, maps)?)
}

/// Converts two drag endpoints into a top-left-origin rectangle.
/// The user may drag in any direction; zero-area selections are rejected.
pub fn selection_rect_from_points(
    start_x: i32,
    start_y: i32,
    end_x: i32,
    end_y: i32,
) -> Result<SelectionRect> {
    let left = start_x.min(end_x);
    let top = start_y.min(end_y);
    let width = start_x.abs_diff(end_x);
    let height = start_y.abs_diff(end_y);
    if width == 0 || height == 0 {
        bail!("截图选区宽度和高度必须大于 0");
    }
    if left < 0 || top < 0 {
        bail!("截图选区不能超出显示器左侧或顶部边界");
    }
    Ok(SelectionRect {
        x: left as u32,
        y: top as u32,
        width,
        height,
    })
}

pub struct CaptureOutput {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub monitor_name: String,
}

pub fn list_capturable_monitors() -> Result<Vec<MonitorInfo>> {
    let mut monitors = Monitor::all().context("无法枚举显示器")?;
    monitors.sort_by_key(|monitor| {
        let primary = monitor.is_primary().unwrap_or(false);
        (!primary, monitor.y().unwrap_or(0), monitor.x().unwrap_or(0))
    });
    monitors
        .into_iter()
        .map(|monitor| {
            Ok(MonitorInfo {
                id: monitor.id().context("无法读取显示器标识")?,
                name: monitor.name().unwrap_or_else(|_| "Display".to_owned()),
                x: monitor.x().context("无法读取显示器横坐标")?,
                y: monitor.y().context("无法读取显示器纵坐标")?,
                width: monitor.width().context("无法读取显示器宽度")?,
                height: monitor.height().context("无法读取显示器高度")?,
                scale_factor: monitor.scale_factor().context("无法读取显示器缩放比例")?,
                is_primary: monitor.is_primary().unwrap_or(false),
            })
        })
        .collect()
}

pub fn capture_monitor_by_id(monitor_id: u32) -> Result<CaptureOutput> {
    let monitor = Monitor::all()
        .context("无法枚举显示器")?
        .into_iter()
        .find(|monitor| monitor.id().ok() == Some(monitor_id))
        .context("目标显示器已断开或不可用，请刷新显示器列表")?;
    let name = monitor.name().unwrap_or_else(|_| "Display".to_owned());
    let image = monitor.capture_image().context("显示器截图失败，请检查系统屏幕录制权限")?;
    save_capture(image, name)
}

pub fn capture_monitor_region(
    monitor_id: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<CaptureOutput> {
    if width == 0 || height == 0 {
        bail!("截图区域宽度和高度必须大于 0");
    }
    let monitor = Monitor::all()
        .context("无法枚举显示器")?
        .into_iter()
        .find(|monitor| monitor.id().ok() == Some(monitor_id))
        .context("目标显示器已断开或不可用，请刷新显示器列表")?;
    let monitor_width = monitor.width().context("无法读取显示器宽度")?;
    let monitor_height = monitor.height().context("无法读取显示器高度")?;
    validate_region(x, y, width, height, monitor_width, monitor_height)?;
    let image = monitor.capture_region(x, y, width, height)
        .context("显示器区域截图失败，请检查系统屏幕录制权限")?;
    let name = monitor.name().unwrap_or_else(|_| "Display".to_owned());
    save_capture(image, name)
}

/// Converts global desktop drag endpoints into a rectangle local to one monitor.
pub fn selection_rect_for_monitor(
    start: DesktopPoint,
    end: DesktopPoint,
    monitor: MonitorBounds,
) -> Result<SelectionRect> {
    let left = start.x.min(end.x);
    let top = start.y.min(end.y);
    let right = start.x.max(end.x);
    let bottom = start.y.max(end.y);
    let monitor_right = monitor.x.checked_add(monitor.width as i32)
        .context("显示器横向坐标溢出")?;
    let monitor_bottom = monitor.y.checked_add(monitor.height as i32)
        .context("显示器纵向坐标溢出")?;
    if left < monitor.x || top < monitor.y || right > monitor_right || bottom > monitor_bottom {
        bail!("拖拽选区未完全位于同一显示器内");
    }
    if left == right || top == bottom {
        bail!("截图选区宽度和高度必须大于 0");
    }
    Ok(SelectionRect {
        x: (left - monitor.x) as u32,
        y: (top - monitor.y) as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

/// Normalize a desktop-wide drag selection. Coordinates use the desktop's
/// physical pixel space, so negative monitor origins are supported.
pub fn desktop_selection_from_points(
    start: DesktopPoint,
    end: DesktopPoint,
) -> Result<DesktopSelection> {
    let left = start.x.min(end.x);
    let top = start.y.min(end.y);
    let width = start.x.abs_diff(end.x);
    let height = start.y.abs_diff(end.y);
    if width == 0 || height == 0 {
        bail!("截图选区宽度和高度必须大于 0");
    }
    let width_i32 = i32::try_from(width).context("截图选区宽度超出坐标范围")?;
    let height_i32 = i32::try_from(height).context("截图选区高度超出坐标范围")?;
    left.checked_add(width_i32).context("截图选区横向坐标溢出")?;
    top.checked_add(height_i32).context("截图选区纵向坐标溢出")?;
    Ok(DesktopSelection { x: left, y: top, width, height })
}

/// Captures a selection spanning one or more monitors and composites the
/// monitor intersections into a single PNG. Any gaps in the virtual desktop
/// remain transparent.
pub fn capture_desktop_region(
    start: DesktopPoint,
    end: DesktopPoint,
) -> Result<CaptureOutput> {
    let selection = desktop_selection_from_points(start, end)?;
    let selection_width = usize::try_from(selection.width)
        .context("截图选区宽度超出内存寻址范围")?;
    let selection_height = usize::try_from(selection.height)
        .context("截图选区高度超出内存寻址范围")?;
    let byte_len = selection_width
        .checked_mul(selection_height)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("截图选区图像缓冲区大小溢出")?;
    // Bound the temporary RGBA canvas so a very large drag cannot exhaust
    // the process address space before the allocator can report an error.
    const MAX_DESKTOP_CAPTURE_BYTES: usize = 512 * 1024 * 1024;
    if byte_len > MAX_DESKTOP_CAPTURE_BYTES {
        bail!("跨显示器截图区域过大（超过 512 MiB 缓冲区限制）");
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(byte_len)
        .context("无法为跨屏截图分配图像缓冲区")?;
    pixels.resize(byte_len, 0);
    let mut canvas = image::RgbaImage::from_raw(selection.width, selection.height, pixels)
        .context("无法创建跨屏截图画布")?;
    let selection_right = selection.x.checked_add(
        i32::try_from(selection.width).context("截图选区宽度超出坐标范围")?
    ).context("截图选区横向坐标溢出")?;
    let selection_bottom = selection.y.checked_add(
        i32::try_from(selection.height).context("截图选区高度超出坐标范围")?
    ).context("截图选区纵向坐标溢出")?;
    let monitors = Monitor::all().context("无法枚举显示器")?;
    let mut captured_any = false;

    for monitor in monitors {
        let monitor_x = monitor.x().context("无法读取显示器横坐标")?;
        let monitor_y = monitor.y().context("无法读取显示器纵坐标")?;
        let monitor_width = monitor.width().context("无法读取显示器宽度")?;
        let monitor_height = monitor.height().context("无法读取显示器高度")?;
        let monitor_width_i32 = i32::try_from(monitor_width)
            .context("显示器宽度超出桌面坐标范围")?;
        let monitor_height_i32 = i32::try_from(monitor_height)
            .context("显示器高度超出桌面坐标范围")?;
        if monitor_width_i32 <= 0 || monitor_height_i32 <= 0 {
            bail!("显示器返回了无效尺寸");
        }
        let monitor_right = monitor_x.checked_add(monitor_width_i32)
            .context("显示器横向坐标溢出")?;
        let monitor_bottom = monitor_y.checked_add(monitor_height_i32)
            .context("显示器纵向坐标溢出")?;

        let left = selection.x.max(monitor_x);
        let top = selection.y.max(monitor_y);
        let right = selection_right.min(monitor_right);
        let bottom = selection_bottom.min(monitor_bottom);
        if left >= right || top >= bottom {
            continue;
        }

        let local_x = u32::try_from(left - monitor_x)
            .context("显示器局部横坐标超出范围")?;
        let local_y = u32::try_from(top - monitor_y)
            .context("显示器局部纵坐标超出范围")?;
        let width = u32::try_from(right - left)
            .context("显示器捕获区域宽度超出范围")?;
        let height = u32::try_from(bottom - top)
            .context("显示器捕获区域高度超出范围")?;
        let part = monitor.capture_region(local_x, local_y, width, height)
            .context("捕获跨屏选区时读取显示器区域失败")?;
        overlay_captured_segment(
            &mut canvas,
            selection,
            left,
            top,
            right,
            bottom,
            &part,
        )?;
        captured_any = true;
    }

    if !captured_any {
        bail!("选区没有覆盖任何可用显示器");
    }
    save_capture(canvas, "Desktop".to_owned())
}

pub fn list_capturable_windows() -> Result<Vec<WindowInfo>> {
    let mut result = Vec::new();
    for window in Window::all().context("无法枚举应用窗口")? {
        if window.is_minimized().unwrap_or(true) {
            continue;
        }
        let width = window.width().unwrap_or(0);
        let height = window.height().unwrap_or(0);
        if width == 0 || height == 0 {
            continue;
        }
        let title = window.title().unwrap_or_default().trim().to_owned();
        if title.is_empty() {
            continue;
        }
        result.push(WindowInfo {
            id: window.id().context("无法读取窗口标识")?,
            title,
            app_name: window.app_name().unwrap_or_default(),
            width,
            height,
        });
    }
    Ok(result)
}

pub fn capture_window_by_id(window_id: u32) -> Result<CaptureOutput> {
    let window = Window::all()
        .context("无法枚举应用窗口")?
        .into_iter()
        .find(|window| window.id().ok() == Some(window_id))
        .context("目标窗口已关闭或不再可用，请刷新窗口列表")?;
    if window.is_minimized().unwrap_or(true) {
        bail!("目标窗口已最小化，无法截图");
    }
    let title = window.title().unwrap_or_else(|_| "Application Window".to_owned());
    let image = window.capture_image().context("窗口截图失败。窗口可能已关闭或系统拒绝捕获")?;
    save_capture(image, title)
}

pub fn capture_primary_screen() -> Result<CaptureOutput> {
    let monitor = primary_monitor()?;
    let image = monitor.capture_image().context(
        "截图失败。请检查系统屏幕录制权限，以及当前桌面会话是否支持屏幕捕获",
    )?;
    let monitor_name = monitor.name().unwrap_or_else(|_| "Primary Display".to_owned());
    save_capture(image, monitor_name)
}

pub fn capture_primary_region(x: u32, y: u32, width: u32, height: u32) -> Result<CaptureOutput> {
    if width == 0 || height == 0 {
        bail!("截图区域宽度和高度必须大于 0");
    }
    let monitor = primary_monitor()?;
    let monitor_width = monitor.width().context("无法读取主显示器宽度")?;
    let monitor_height = monitor.height().context("无法读取主显示器高度")?;
    validate_region(x, y, width, height, monitor_width, monitor_height)?;

    let image = monitor.capture_region(x, y, width, height)
        .context("区域截图失败。请检查系统屏幕录制权限和桌面会话")?;
    let monitor_name = monitor.name().unwrap_or_else(|_| "Primary Display".to_owned());
    save_capture(image, monitor_name)
}

fn primary_monitor() -> Result<Monitor> {
    let monitors = Monitor::all().context("无法枚举显示器")?;
    if monitors.is_empty() { bail!("系统没有可用的显示器"); }
    monitors.iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .cloned()
        .context("没有可用的显示器")
}

fn save_capture(image: image::RgbaImage, monitor_name: String) -> Result<CaptureOutput> {
    let width = image.width();
    let height = image.height();
    let base_dir = dirs::picture_dir().or_else(dirs::data_local_dir)
        .context("无法确定截图保存目录")?;
    let output_dir = base_dir.join("NewTools3000").join("Captures");
    std::fs::create_dir_all(&output_dir)
        .with_context(|| format!("无法创建截图目录：{}", output_dir.display()))?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)
        .context("系统时间早于 Unix Epoch")?.as_nanos();

    let (path, mut file) = create_unique_capture_file(&output_dir, timestamp)?;

    let write_result = image::DynamicImage::ImageRgba8(image)
        .write_to(&mut file, image::ImageFormat::Png)
        .with_context(|| format!("无法编码截图：{}", path.display()));
    if let Err(error) = write_result {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(CaptureOutput { path, width, height, monitor_name })
}

fn create_unique_capture_file(
    output_dir: &std::path::Path,
    timestamp: u128,
) -> Result<(PathBuf, std::fs::File)> {
    // Exclusive creation prevents concurrent captures from truncating or
    // overwriting one another if their timestamps happen to collide.
    for suffix in 0_u32.. {
        let file_name = if suffix == 0 {
            format!("screenshot-{timestamp}.png")
        } else {
            format!("screenshot-{timestamp}-{suffix}.png")
        };
        let path = output_dir.join(file_name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| {
                format!("无法创建截图文件：{}", path.display())
            }),
        }
    }
    unreachable!("u32 suffix space is finite but practically inexhaustible")
}

fn overlay_captured_segment(
    canvas: &mut image::RgbaImage,
    selection: DesktopSelection,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    part: &image::RgbaImage,
) -> Result<()> {
    let selection_right = i64::from(selection.x) + i64::from(selection.width);
    let selection_bottom = i64::from(selection.y) + i64::from(selection.height);
    if selection.width != canvas.width()
        || selection.height != canvas.height()
        || left < selection.x
        || top < selection.y
        || i64::from(right) > selection_right
        || i64::from(bottom) > selection_bottom
        || right <= left
        || bottom <= top
    {
        bail!("显示器截图片段超出桌面选区画布范围");
    }

    let width = u32::try_from(i64::from(right) - i64::from(left))
        .context("显示器截图片段宽度超出范围")?;
    let height = u32::try_from(i64::from(bottom) - i64::from(top))
        .context("显示器截图片段高度超出范围")?;
    validate_captured_region_dimensions(width, height, part.width(), part.height())?;

    image::imageops::overlay(
        canvas,
        part,
        i64::from(left) - i64::from(selection.x),
        i64::from(top) - i64::from(selection.y),
    );
    Ok(())
}

fn validate_captured_region_dimensions(
    requested_width: u32,
    requested_height: u32,
    actual_width: u32,
    actual_height: u32,
) -> Result<()> {
    if requested_width == 0 || requested_height == 0
        || actual_width != requested_width
        || actual_height != requested_height
    {
        bail!(
            "显示器区域截图尺寸与请求不一致：请求 {}×{}，实际 {}×{}",
            requested_width,
            requested_height,
            actual_width,
            actual_height
        );
    }
    Ok(())
}

fn validate_region(x: u32, y: u32, width: u32, height: u32, screen_width: u32, screen_height: u32) -> Result<()> {
    if width == 0 || height == 0 { bail!("截图区域宽度和高度必须大于 0"); }
    let right = x.checked_add(width).context("截图区域横向坐标溢出")?;
    let bottom = y.checked_add(height).context("截图区域纵向坐标溢出")?;
    if right > screen_width || bottom > screen_height {
        bail!(
            "截图区域超出主显示器范围：显示器 {}×{}，请求区域 ({}, {}) {}×{}",
            screen_width, screen_height, x, y, width, height
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{selection_rect_from_points, validate_region};

    #[test]
    fn unique_capture_file_creation_never_overwrites_existing_capture() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("newtools-capture-test-{}-{timestamp}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();

        let first = super::create_unique_capture_file(&directory, timestamp).unwrap();
        let second = super::create_unique_capture_file(&directory, timestamp).unwrap();

        assert_ne!(first.0, second.0);
        assert!(first.0.file_name().unwrap().to_string_lossy().ends_with(".png"));
        assert!(second.0.file_name().unwrap().to_string_lossy().contains(&format!("-{timestamp}-1.png")));
        drop(first.1);
        drop(second.1);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn composites_monitor_segments_at_selection_relative_offsets_and_preserves_gaps() {
        let selection = super::DesktopSelection { x: -10, y: 0, width: 30, height: 10 };
        let mut canvas = image::RgbaImage::from_pixel(30, 10, image::Rgba([0, 0, 0, 0]));
        let left = image::RgbaImage::from_pixel(10, 10, image::Rgba([255, 0, 0, 255]));
        let right = image::RgbaImage::from_pixel(10, 10, image::Rgba([0, 0, 255, 255]));

        super::overlay_captured_segment(&mut canvas, selection, -10, 0, 0, 10, &left).unwrap();
        super::overlay_captured_segment(&mut canvas, selection, 10, 0, 20, 10, &right).unwrap();

        assert_eq!(canvas.get_pixel(0, 5), &image::Rgba([255, 0, 0, 255]));
        assert_eq!(canvas.get_pixel(15, 5), &image::Rgba([0, 0, 0, 0]));
        assert_eq!(canvas.get_pixel(25, 5), &image::Rgba([0, 0, 255, 255]));
    }

    #[test]
    fn rejects_monitor_segment_outside_canvas_or_with_wrong_dimensions() {
        let selection = super::DesktopSelection { x: 0, y: 0, width: 10, height: 10 };
        let mut canvas = image::RgbaImage::from_pixel(10, 10, image::Rgba([0, 0, 0, 0]));
        let part = image::RgbaImage::from_pixel(5, 5, image::Rgba([1, 2, 3, 255]));

        assert!(super::overlay_captured_segment(&mut canvas, selection, 8, 0, 12, 5, &part).is_err());
        assert!(super::overlay_captured_segment(&mut canvas, selection, 0, 0, 5, 5, &image::RgbaImage::new(4, 5)).is_err());
    }

    #[test]
    fn normalizes_drag_from_top_left_to_bottom_right() {
        assert_eq!(
            selection_rect_from_points(10, 20, 110, 220).unwrap(),
            super::SelectionRect { x: 10, y: 20, width: 100, height: 200 }
        );
    }

    #[test]
    fn normalizes_drag_in_reverse_direction() {
        assert_eq!(
            selection_rect_from_points(110, 220, 10, 20).unwrap(),
            super::SelectionRect { x: 10, y: 20, width: 100, height: 200 }
        );
    }

    #[test]
    fn rejects_zero_area_and_negative_origin() {
        assert!(selection_rect_from_points(10, 20, 10, 100).is_err());
        assert!(selection_rect_from_points(10, 20, 100, 20).is_err());
        assert!(selection_rect_from_points(-1, 20, 100, 100).is_err());
        assert!(selection_rect_from_points(10, -1, 100, 100).is_err());
    }

    #[test]
    fn converts_negative_global_monitor_origin_to_local_selection() {
        let rect = super::selection_rect_for_monitor(
            super::DesktopPoint { x: -1800, y: 100 },
            super::DesktopPoint { x: -1200, y: 600 },
            super::MonitorBounds { x: -1920, y: 0, width: 1920, height: 1080 },
        ).unwrap();
        assert_eq!(rect, super::SelectionRect { x: 120, y: 100, width: 600, height: 500 });
    }

    #[test]
    fn rejects_selection_crossing_monitor_boundary() {
        assert!(super::selection_rect_for_monitor(
            super::DesktopPoint { x: 1800, y: 100 },
            super::DesktopPoint { x: 2000, y: 400 },
            super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
        ).is_err());
    }

    #[test]
    fn shared_selection_state_tracks_and_finishes_reverse_drag() {
        let mut state = super::DesktopSelectionState::default();
        assert!(!state.is_active());
        state.begin(super::DesktopPoint { x: 300, y: 500 }).unwrap();
        assert!(state.is_active());
        assert_eq!(state.selection().unwrap(), None);
        state.update(super::DesktopPoint { x: -900, y: -100 }).unwrap();
        assert_eq!(state.selection().unwrap(), Some(super::DesktopSelection {
            x: -900, y: -100, width: 1200, height: 600,
        }));
        assert_eq!(state.finish().unwrap(), super::DesktopSelection {
            x: -900, y: -100, width: 1200, height: 600,
        });
        assert!(!state.is_active());
    }

    #[test]
    fn shared_selection_state_rejects_invalid_transitions_and_can_cancel() {
        let mut state = super::DesktopSelectionState::default();
        assert!(state.update(super::DesktopPoint { x: 1, y: 1 }).is_err());
        state.begin(super::DesktopPoint { x: -10, y: -10 }).unwrap();
        assert!(state.begin(super::DesktopPoint { x: 0, y: 0 }).is_err());
        assert!(state.finish().is_err());
        assert!(!state.is_active());
        state.begin(super::DesktopPoint { x: 1, y: 1 }).unwrap();
        state.cancel();
        assert!(!state.is_active());
        assert!(state.finish().is_err());
    }

    #[test]
    fn shared_selection_state_derives_per_display_segments() {
        let maps = [
            super::DisplayCoordinateMap {
                logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
                physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
            },
            super::DisplayCoordinateMap {
                logical_x: 1920.0, logical_y: 0.0, logical_width: 1280.0, logical_height: 720.0,
                physical: super::MonitorBounds { x: 1920, y: 0, width: 2560, height: 1440 },
            },
        ];
        let mut state = super::DesktopSelectionState::default();
        state.begin(super::DesktopPoint { x: 1600, y: 200 }).unwrap();
        state.update(super::DesktopPoint { x: 2800, y: 800 }).unwrap();
        assert_eq!(state.display_segments(&maps).unwrap(), vec![
            (0, super::LogicalSelectionRect { x: 1600.0, y: 200.0, width: 320.0, height: 600.0 }),
            (1, super::LogicalSelectionRect { x: 0.0, y: 100.0, width: 440.0, height: 300.0 }),
        ]);
    }

    #[test]
    fn desktop_session_accepts_pointer_events_from_secondary_display() {
        let maps = vec![
            super::DisplayCoordinateMap {
                logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
                physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
            },
            super::DisplayCoordinateMap {
                logical_x: -1280.0, logical_y: -200.0, logical_width: 1280.0, logical_height: 720.0,
                physical: super::MonitorBounds { x: -2560, y: -400, width: 2560, height: 1440 },
            },
        ];
        let mut session = super::DesktopSelectionSession::new(maps).unwrap();
        session.begin(1, (320.0, 150.0)).unwrap();
        session.update(1, (1320.0, 650.0)).unwrap();
        // Native pointer capture keeps the event in the secondary window's
        // coordinate frame, so the source display's 200% scale is retained.
        assert_eq!(session.selection().unwrap(), Some(super::DesktopSelection {
            x: -1920, y: -100, width: 2000, height: 1000,
        }));
        assert_eq!(session.display_segments().unwrap().len(), 2);
        assert_eq!(session.finish().unwrap(), super::DesktopSelection {
            x: -1920, y: -100, width: 2000, height: 1000,
        });
        assert!(!session.is_active());
    }

    #[test]
    fn desktop_session_routes_drag_updates_from_the_display_under_pointer() {
        let maps = vec![
            super::DisplayCoordinateMap {
                logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
                physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
            },
            super::DisplayCoordinateMap {
                logical_x: 1920.0, logical_y: 0.0, logical_width: 1280.0, logical_height: 720.0,
                physical: super::MonitorBounds { x: 1920, y: 0, width: 2560, height: 1440 },
            },
        ];
        let mut session = super::DesktopSelectionSession::new(maps).unwrap();
        // Mouse-down is delivered by the primary overlay, but subsequent
        // movement and mouse-up are delivered by the secondary overlay.
        session.begin(0, (1600.0, 200.0)).unwrap();
        session.update(1, (440.0, 300.0)).unwrap();
        assert_eq!(session.selection().unwrap(), Some(super::DesktopSelection {
            x: 1600, y: 200, width: 1200, height: 400,
        }));
        assert_eq!(session.display_segments().unwrap(), vec![
            (0, super::LogicalSelectionRect { x: 1600.0, y: 200.0, width: 320.0, height: 400.0 }),
            (1, super::LogicalSelectionRect { x: 0.0, y: 100.0, width: 440.0, height: 200.0 }),
        ]);
        // Mouse-up may be handled by any overlay; completion is shared.
        assert_eq!(session.finish().unwrap(), super::DesktopSelection {
            x: 1600, y: 200, width: 1200, height: 400,
        });
        assert!(!session.is_active());
    }

    #[test]
    fn desktop_session_keeps_drag_continuous_across_virtual_desktop_gaps() {
        let maps = vec![
            super::DisplayCoordinateMap {
                logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
                physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
            },
            super::DisplayCoordinateMap {
                logical_x: 2200.0, logical_y: 0.0, logical_width: 1280.0, logical_height: 720.0,
                physical: super::MonitorBounds { x: 2200, y: 0, width: 1280, height: 720 },
            },
        ];
        let mut session = super::DesktopSelectionSession::new(maps).unwrap();
        session.begin(0, (1600.0, 200.0)).unwrap();
        // The source window continues receiving events while the pointer is
        // over an uncovered virtual-desktop gap.
        session.update(0, (2050.0, 300.0)).unwrap();
        assert_eq!(session.selection().unwrap(), Some(super::DesktopSelection {
            x: 1600, y: 200, width: 450, height: 100,
        }));
        // Once the pointer reaches the next monitor, its own scale map is used.
        session.update(1, (100.0, 300.0)).unwrap();
        assert_eq!(session.finish().unwrap(), super::DesktopSelection {
            x: 1600, y: 200, width: 700, height: 100,
        });
    }

    #[test]
    fn desktop_session_keeps_last_valid_point_after_invalid_pointer_events() {
        let mut session = super::DesktopSelectionSession::new(vec![super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 100, height: 100 },
        }]).unwrap();
        assert!(session.begin(0, (f32::NAN, 10.0)).is_err());
        assert!(!session.is_active());
        session.begin(0, (10.0, 10.0)).unwrap();
        assert!(session.update(0, (f32::INFINITY, 20.0)).is_err());
        session.update(0, (30.0, 40.0)).unwrap();
        assert!(session.update(0, (f32::NEG_INFINITY, 50.0)).is_err());
        assert_eq!(session.finish().unwrap(), super::DesktopSelection {
            x: 10, y: 10, width: 20, height: 30,
        });
        assert!(!session.is_active());
        // A failed down event or a finished drag must not poison the next drag.
        session.begin(0, (50.0, 50.0)).unwrap();
        session.update(0, (70.0, 80.0)).unwrap();
        assert_eq!(session.finish().unwrap(), super::DesktopSelection {
            x: 50, y: 50, width: 20, height: 30,
        });
    }

    #[test]
    fn desktop_session_rejects_unknown_display_and_invalid_maps() {
        let mut session = super::DesktopSelectionSession::new(vec![super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 100, height: 100 },
        }]).unwrap();
        assert!(session.begin(1, (1.0, 1.0)).is_err());
        assert!(session.update(0, (2.0, 2.0)).is_err());
        assert!(super::DesktopSelectionSession::new(vec![super::DisplayCoordinateMap {
            logical_x: f32::NAN, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 100, height: 100 },
        }]).is_err());
    }

    #[test]
    fn desktop_selection_supports_negative_origins_and_reverse_drag() {
        assert_eq!(
            super::desktop_selection_from_points(
                super::DesktopPoint { x: 300, y: 500 },
                super::DesktopPoint { x: -900, y: -100 },
            ).unwrap(),
            super::DesktopSelection { x: -900, y: -100, width: 1200, height: 600 }
        );
    }

    #[test]
    fn maps_mixed_dpi_logical_endpoints_to_physical_desktop() {
        let maps = [
            super::DisplayCoordinateMap {
                logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
                physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
            },
            super::DisplayCoordinateMap {
                logical_x: -960.0, logical_y: 0.0, logical_width: 960.0, logical_height: 1080.0,
                physical: super::MonitorBounds { x: -1920, y: 0, width: 1920, height: 2160 },
            },
        ];
        assert_eq!(
            super::desktop_selection_from_logical_points((-480.0, 100.0), (800.0, 700.0), &maps).unwrap(),
            super::DesktopSelection { x: -960, y: 200, width: 1760, height: 500 }
        );
    }


    #[test]
    fn desktop_selection_is_clipped_and_scaled_for_each_display() {
        let left = super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
        };
        let right = super::DisplayCoordinateMap {
            logical_x: 1920.0, logical_y: 0.0, logical_width: 1280.0, logical_height: 720.0,
            physical: super::MonitorBounds { x: 1920, y: 0, width: 2560, height: 1440 },
        };
        let selection = super::DesktopSelection { x: 1600, y: 200, width: 1200, height: 600 };
        assert_eq!(
            super::logical_selection_for_display(selection, &left).unwrap(),
            Some(super::LogicalSelectionRect { x: 1600.0, y: 200.0, width: 320.0, height: 600.0 })
        );
        assert_eq!(
            super::logical_selection_for_display(selection, &right).unwrap(),
            Some(super::LogicalSelectionRect { x: 0.0, y: 100.0, width: 440.0, height: 300.0 })
        );
    }

    #[test]
    fn desktop_selection_rejects_overflowing_display_or_selection_bounds() {
        let valid = super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
        };
        let invalid_display = super::DisplayCoordinateMap {
            physical: super::MonitorBounds { x: i32::MAX - 10, y: 0, width: 1920, height: 1080 },
            ..valid
        };
        let selection = super::DesktopSelection { x: 0, y: 0, width: 100, height: 100 };
        assert!(super::logical_selection_for_display(selection, &invalid_display).is_err());

        let overflowing_selection = super::DesktopSelection {
            x: i32::MAX - 10, y: 0, width: 100, height: 100,
        };
        assert!(super::logical_selection_for_display(overflowing_selection, &valid).is_err());
    }

    #[test]
    fn desktop_selection_has_no_overlay_segment_on_uncovered_display() {
        let map = super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 1920.0, logical_height: 1080.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
        };
        let selection = super::DesktopSelection { x: 2200, y: 100, width: 300, height: 400 };
        assert_eq!(super::logical_selection_for_display(selection, &map).unwrap(), None);
    }

    #[test]
    fn drag_from_secondary_display_maps_mixed_dpi_and_negative_origin() {
        let secondary = super::DisplayCoordinateMap {
            logical_x: -1280.0,
            logical_y: -200.0,
            logical_width: 1280.0,
            logical_height: 800.0,
            physical: super::MonitorBounds {
                x: -2560, y: -400, width: 2560, height: 1600,
            },
        };
        assert_eq!(
            super::desktop_point_from_capture_window_local((320.0, 150.0), &secondary).unwrap(),
            super::DesktopPoint { x: -1920, y: -100 }
        );
        assert_eq!(
            super::desktop_selection_from_capture_window_points(
                (320.0, 150.0),
                (1320.0, 650.0),
                &secondary,
            ).unwrap(),
            super::DesktopSelection {
                x: -1920, y: -100, width: 2000, height: 1000,
            }
        );
    }

    #[test]
    fn capture_window_drag_can_extend_beyond_originating_display() {
        let map = super::DisplayCoordinateMap {
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 1920.0,
            logical_height: 1080.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080 },
        };
        let selection = super::desktop_selection_from_capture_window_points(
            (1600.0, 300.0),
            (2400.0, 900.0),
            &map,
        ).unwrap();
        assert_eq!(
            selection,
            super::DesktopSelection { x: 1600, y: 300, width: 800, height: 600 }
        );
    }

    #[test]
    fn capture_window_drag_supports_negative_coordinates_on_left_and_top() {
        let map = super::DisplayCoordinateMap {
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 1920.0,
            logical_height: 1080.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 3840, height: 2160 },
        };
        let selection = super::desktop_selection_from_capture_window_points(
            (100.0, 100.0),
            (-200.0, -50.0),
            &map,
        ).unwrap();
        assert_eq!(
            selection,
            super::DesktopSelection { x: -400, y: -100, width: 600, height: 300 }
        );
    }

    #[test]
    fn matches_displays_by_geometry_and_per_monitor_scale_not_order() {
        let displays = [
            super::LogicalDisplayBounds { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 },
            super::LogicalDisplayBounds { x: -1280.0, y: 0.0, width: 1280.0, height: 720.0 },
        ];
        let monitors = [
            super::MonitorInfo {
                id: 20, name: "Secondary".into(), x: -2560, y: 0,
                width: 2560, height: 1440, scale_factor: 2.0, is_primary: false,
            },
            super::MonitorInfo {
                id: 10, name: "Primary".into(), x: 0, y: 0,
                width: 1920, height: 1080, scale_factor: 1.0, is_primary: true,
            },
        ];

        let maps = super::match_display_coordinate_maps(&displays, &monitors).unwrap();
        assert_eq!(maps[0].physical.x, 0);
        assert_eq!(maps[1].physical.x, -2560);
    }

    #[test]
    fn rejects_ambiguous_display_geometry_instead_of_using_list_order() {
        let display = super::LogicalDisplayBounds {
            x: 0.0, y: 0.0, width: 1920.0, height: 1080.0,
        };
        let monitors = [
            super::MonitorInfo {
                id: 1, name: "A".into(), x: 0, y: 0,
                width: 1920, height: 1080, scale_factor: 1.0, is_primary: true,
            },
            super::MonitorInfo {
                id: 2, name: "B".into(), x: 0, y: 0,
                width: 1920, height: 1080, scale_factor: 1.0, is_primary: false,
            },
        ];
        assert!(super::match_display_coordinate_maps(&[display, display], &monitors).is_err());
    }

    #[test]
    fn rejects_incomplete_display_mapping() {
        let display = super::LogicalDisplayBounds {
            x: 0.0, y: 0.0, width: 1920.0, height: 1080.0,
        };
        let monitor = super::MonitorInfo {
            id: 1, name: "Primary".into(), x: 10, y: 0,
            width: 1920, height: 1080, scale_factor: 1.0, is_primary: true,
        };
        assert!(super::match_display_coordinate_maps(&[display], &[monitor]).is_err());
    }

    #[test]
    fn shared_display_seam_is_owned_by_display_starting_at_seam() {
        let maps = [
            super::DisplayCoordinateMap {
                logical_x: 0.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
                physical: super::MonitorBounds { x: 0, y: 0, width: 200, height: 200 },
            },
            super::DisplayCoordinateMap {
                logical_x: 100.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
                physical: super::MonitorBounds { x: 200, y: 0, width: 100, height: 100 },
            },
        ];
        assert_eq!(
            super::map_logical_point((100.0, 50.0), &maps).unwrap(),
            super::DesktopPoint { x: 200, y: 50 }
        );
    }

    #[test]
    fn rejects_non_finite_logical_display_bounds() {
        let invalid = super::DisplayCoordinateMap {
            logical_x: f32::NAN, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 100, height: 100 },
        };
        assert!(super::desktop_selection_from_logical_points((10.0, 10.0), (90.0, 90.0), &[invalid]).is_err());
    }

    #[test]
    fn rejects_physical_display_bounds_that_overflow() {
        let invalid = super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: i32::MAX - 10, y: 0, width: 100, height: 100 },
        };
        assert!(super::desktop_selection_from_logical_points((10.0, 10.0), (90.0, 90.0), &[invalid]).is_err());
    }

    #[test]
    fn rejects_overlapping_logical_display_maps() {
        let map = super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 100, height: 100 },
        };
        assert!(super::desktop_selection_from_logical_points((10.0, 10.0), (90.0, 90.0), &[map, map]).is_err());
    }

    #[test]
    fn rejects_logical_drag_endpoint_in_desktop_gap() {
        let maps = [super::DisplayCoordinateMap {
            logical_x: 0.0, logical_y: 0.0, logical_width: 100.0, logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 200, height: 200 },
        }];
        assert!(super::desktop_selection_from_logical_points((50.0, 50.0), (150.0, 50.0), &maps).is_err());
    }

    #[test]
    fn desktop_selection_rejects_coordinate_span_overflow() {
        assert!(super::desktop_selection_from_points(
            super::DesktopPoint { x: i32::MIN, y: 0 },
            super::DesktopPoint { x: i32::MAX, y: 100 },
        ).is_err());
        assert!(super::desktop_selection_from_points(
            super::DesktopPoint { x: 0, y: i32::MIN },
            super::DesktopPoint { x: 100, y: i32::MAX },
        ).is_err());
    }

    #[test]
    fn desktop_selection_rejects_zero_area() {
        assert!(super::desktop_selection_from_points(
            super::DesktopPoint { x: -10, y: 20 },
            super::DesktopPoint { x: -10, y: 200 },
        ).is_err());
    }

    #[test]
    fn rejects_desktop_capture_that_exceeds_temporary_buffer_limit() {
        let error = super::capture_desktop_region(
            super::DesktopPoint { x: 0, y: 0 },
            super::DesktopPoint { x: 50_000, y: 50_000 },
        ).err()
        .expect("oversized desktop capture should be rejected");
        assert!(error.to_string().contains("512 MiB"));
    }

    #[test]
    fn desktop_session_cancel_resets_state_and_allows_a_new_drag() {
        let maps = vec![super::DisplayCoordinateMap {
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 100.0,
            logical_height: 100.0,
            physical: super::MonitorBounds { x: -100, y: 20, width: 200, height: 200 },
        }];
        let mut session = super::DesktopSelectionSession::new(maps).unwrap();

        session.begin(0, (10.0, 10.0)).unwrap();
        session.update(0, (60.0, 70.0)).unwrap();
        assert!(session.selection().unwrap().is_some());

        session.cancel();
        assert!(!session.is_active());
        assert_eq!(session.selection().unwrap(), None);
        assert!(session.update(0, (80.0, 80.0)).is_err());
        assert!(session.finish().is_err());

        // Escape must leave the shared session reusable for the next attempt.
        session.begin(0, (20.0, 30.0)).unwrap();
        session.update(0, (40.0, 60.0)).unwrap();
        assert_eq!(
            session.finish().unwrap(),
            super::DesktopSelection { x: -60, y: 80, width: 40, height: 60 },
        );
        assert!(!session.is_active());
    }

    #[test]
    fn validates_captured_monitor_segment_dimensions() {
        assert!(super::validate_captured_region_dimensions(320, 240, 320, 240).is_ok());
        assert!(super::validate_captured_region_dimensions(320, 240, 319, 240).is_err());
        assert!(super::validate_captured_region_dimensions(320, 240, 320, 241).is_err());
        assert!(super::validate_captured_region_dimensions(0, 240, 0, 240).is_err());
    }

    #[test]
    fn accepts_region_inside_screen_bounds() {
        assert!(validate_region(100, 80, 640, 360, 1920, 1080).is_ok());
    }

    #[test]
    fn rejects_zero_sized_region() {
        assert!(validate_region(0, 0, 0, 360, 1920, 1080).is_err());
        assert!(validate_region(0, 0, 640, 0, 1920, 1080).is_err());
    }

    #[test]
    fn rejects_region_outside_screen_bounds() {
        assert!(validate_region(1800, 0, 200, 100, 1920, 1080).is_err());
        assert!(validate_region(0, 1000, 100, 100, 1920, 1080).is_err());
    }
    #[test]
    fn rejects_logical_display_bounds_that_overflow_f32() {
        let displays = [super::LogicalDisplayBounds {
            x: f32::MAX,
            y: 0.0,
            width: f32::MAX,
            height: 100.0,
        }];
        let monitors = [super::MonitorInfo {
            id: 1,
            name: "Display".to_owned(),
            x: 0,
            y: 0,
            width: 100,
            height: 100,
            scale_factor: 1.0,
            is_primary: true,
        }];
        assert!(super::match_display_coordinate_maps(&displays, &monitors).is_err());
    }

    #[test]
    fn rejects_overflowing_logical_bounds_when_mapping_pointer() {
        let map = super::DisplayCoordinateMap {
            logical_x: f32::MAX,
            logical_y: 0.0,
            logical_width: f32::MAX,
            logical_height: 100.0,
            physical: super::MonitorBounds { x: 0, y: 0, width: 100, height: 100 },
        };
        assert!(super::desktop_selection_from_logical_points(
            (f32::MAX, 10.0),
            (f32::MAX, 20.0),
            &[map],
        ).is_err());
    }

    #[test]
    fn rejects_overflowing_physical_bounds_for_capture_window_mapping() {
        let map = super::DisplayCoordinateMap {
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 100.0,
            logical_height: 100.0,
            physical: super::MonitorBounds {
                x: i32::MAX,
                y: 0,
                width: 2,
                height: 100,
            },
        };
        assert!(super::desktop_point_from_capture_window_local((10.0, 10.0), &map).is_err());
    }

}
