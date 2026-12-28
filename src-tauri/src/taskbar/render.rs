use super::ffi::*;
use super::ALLOW_HIDE;
use crate::winutil::wide;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

pub(super) struct FontCache {
    pub(super) temp_px: i32,
    pub(super) label_px: i32,
    pub(super) dpi: i32,
    pub(super) temp_font: isize,
    pub(super) label_font: isize,
}

impl Drop for FontCache {
    fn drop(&mut self) {
        delete_font(0, self.temp_font);
        delete_font(0, self.label_font);
    }
}

pub(super) struct ThemeHandle {
    pub(super) hwnd: isize,
    pub(super) handle: isize,
}

impl Drop for ThemeHandle {
    fn drop(&mut self) {
        if self.handle != 0 {
            if let Some(api) = theme_api() {
                unsafe {
                    (api.close)(self.handle);
                }
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Col {
    pub(super) text: String,
    pub(super) label: String,
    pub(super) color: u32,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Frame {
    pub(super) cols: Vec<Col>,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) dpi: i32,
}

pub(super) struct Measured {
    pub(super) cols: Vec<(String, String)>,
    pub(super) dpi: i32,
    pub(super) tray_h: i32,
    pub(super) layout: Layout,
}

#[derive(Clone)]
pub(super) struct Layout {
    pub(super) widths: Vec<i32>,
    pub(super) col_gap: i32,
    pub(super) w: i32,
    pub(super) temp_px: i32,
    pub(super) label_px: i32,
    pub(super) temp_h: i32,
    pub(super) label_h: i32,
    pub(super) gap_y: i32,
}

pub(super) fn same_pixels(prev: &Frame, next: &Frame) -> bool {
    prev.cols == next.cols && prev.w == next.w && prev.h == next.h && prev.dpi == next.dpi
}

pub(super) fn rounded_celsius(celsius: Option<f64>) -> Option<i64> {
    let value = celsius.filter(|value| value.is_finite())?;
    Some(value.round() as i64)
}

pub(super) fn temp_text(shown: Option<i64>) -> String {
    match shown {
        Some(value) => format!("{value}℃"),
        None => "--℃".to_string(),
    }
}

pub(super) fn text_color(shown: Option<i64>, light: bool) -> u32 {
    if shown.is_some_and(|value| value >= HOT_CELSIUS) {
        COLOR_HOT
    } else if light {
        COLOR_DARK
    } else {
        COLOR_LIGHT
    }
}

pub(super) fn move_window(hwnd: isize, x: i32, y: i32) {
    unsafe {
        SetWindowPos(
            hwnd,
            0,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
        );
    }
}

struct Drawn {
    temp: Vec<u16>,
    label: Vec<u16>,
    temp_rc: Rect,
    label_rc: Rect,
    color: u32,
    x0: i32,
    x1: i32,
}

pub(super) fn paint(
    hwnd: isize,
    dib: &Dib,
    theme: isize,
    frame: &Frame,
    layout: &Layout,
    temp_font: isize,
    label_font: isize,
) -> bool {
    dib.clear();
    let drawn = drawn_columns(frame, layout);
    let themed = draw_theme_columns(theme, dib.dc, temp_font, label_font, &drawn)
        && has_alpha(dib.bits, dib.count);
    if !themed {
        dib.clear();
        unsafe {
            SetBkMode(dib.dc, TRANSPARENT);
            SetTextColor(dib.dc, COLOR_LIGHT);
        }
        for col in &drawn {
            draw_gdi_line(dib.dc, temp_font, &col.temp, col.temp_rc);
            draw_gdi_line(dib.dc, label_font, &col.label, col.label_rc);
        }
    }
    for col in &drawn {
        tint_span(
            dib.bits,
            frame.w,
            frame.h,
            col.x0,
            col.x1,
            col.color,
            themed,
        );
    }
    present_window(hwnd, dib.dc, frame.x, frame.y, frame.w, frame.h)
}

fn drawn_columns(frame: &Frame, layout: &Layout) -> Vec<Drawn> {
    let mut x = 0;
    let mut out = Vec::with_capacity(frame.cols.len());
    for (i, col) in frame.cols.iter().enumerate() {
        let width = layout.widths.get(i).copied().unwrap_or(0);
        let (temp_rc, label_rc) = line_rects(layout, x, width, frame.h);
        out.push(Drawn {
            temp: wide(&col.text),
            label: wide(&col.label),
            temp_rc,
            label_rc,
            color: col.color,
            x0: x,
            x1: x + width,
        });
        x += width;
        if i + 1 != frame.cols.len() {
            x += layout.col_gap;
        }
    }
    out
}

fn line_rects(layout: &Layout, left: i32, width: i32, height: i32) -> (Rect, Rect) {
    let stack = layout
        .temp_h
        .saturating_add(layout.gap_y)
        .saturating_add(layout.label_h);
    let top = ((height - stack) / 2).max(0);
    let temp = Rect {
        left,
        top,
        right: left + width,
        bottom: top + layout.temp_h,
    };
    let label = Rect {
        left,
        top: temp.bottom + layout.gap_y,
        right: left + width,
        bottom: temp.bottom + layout.gap_y + layout.label_h,
    };
    (temp, label)
}

fn draw_theme_columns(
    theme: isize,
    dc: isize,
    temp_font: isize,
    label_font: isize,
    drawn: &[Drawn],
) -> bool {
    let Some(api) = theme_api() else {
        return false;
    };
    if theme == 0 || temp_font == 0 || label_font == 0 || drawn.is_empty() {
        return false;
    }
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        let mut ok = true;
        for col in drawn {
            let opts = dtt_opts(col.color);
            ok &= draw_theme_line(api, theme, dc, temp_font, &col.temp, col.temp_rc, &opts);
            ok &= draw_theme_line(api, theme, dc, label_font, &col.label, col.label_rc, &opts);
        }
        ok
    }
}

fn draw_theme_line(
    api: &ThemeApi,
    theme: isize,
    dc: isize,
    font: isize,
    text: &[u16],
    rect: Rect,
    opts: &DttOpts,
) -> bool {
    unsafe {
        let old = SelectObject(dc, font);
        let mut rect = rect;
        let status = (api.draw)(theme, dc, 0, 0, text.as_ptr(), -1, DT_DRAW, &mut rect, opts);
        if old != 0 {
            SelectObject(dc, old);
        }
        status == 0
    }
}

fn draw_gdi_line(dc: isize, font: isize, text: &[u16], rect: Rect) {
    if font == 0 {
        return;
    }
    unsafe {
        let old = SelectObject(dc, font);
        let mut rect = rect;
        DrawTextW(dc, text.as_ptr(), -1, &mut rect, DT_DRAW);
        if old != 0 {
            SelectObject(dc, old);
        }
    }
}

fn has_alpha(bits: *mut u8, count: usize) -> bool {
    pixels(bits, count).iter().any(|px| px >> 24 != 0)
}

fn tint_span(
    bits: *mut u8,
    width: i32,
    height: i32,
    x0: i32,
    x1: i32,
    color: u32,
    from_alpha: bool,
) {
    if width <= 0 || height <= 0 {
        return;
    }
    let stride = width as usize;
    let count = stride.saturating_mul(height as usize);
    let px = pixels(bits, count);
    tint_span_slice(px, width as usize, height as usize, x0, x1, color, from_alpha);
}

fn tint_span_slice(
    px: &mut [u32],
    stride: usize,
    height: usize,
    x0: i32,
    x1: i32,
    color: u32,
    from_alpha: bool,
) {
    let tr = color & 0xff;
    let tg = (color >> 8) & 0xff;
    let tb = (color >> 16) & 0xff;
    let x0 = x0.max(0) as usize;
    let x1 = (x1.max(0) as usize).min(stride);
    if x0 >= x1 {
        return;
    }
    for y in 0..height {
        for x in x0..x1 {
            let pixel = &mut px[y * stride + x];
            let value = *pixel;
            let coverage = if from_alpha {
                value >> 24
            } else {
                let b = value & 0xff;
                let g = (value >> 8) & 0xff;
                let r = (value >> 16) & 0xff;
                r.max(g).max(b)
            };
            if coverage == 0 {
                *pixel = 0;
                continue;
            }
            let r = tr * coverage / 255;
            let g = tg * coverage / 255;
            let b = tb * coverage / 255;
            *pixel = (coverage << 24) | (r << 16) | (g << 8) | b;
        }
    }
}

fn pixels(bits: *mut u8, count: usize) -> &'static mut [u32] {
    unsafe { std::slice::from_raw_parts_mut(bits as *mut u32, count) }
}

fn dtt_opts(color: u32) -> DttOpts {
    DttOpts {
        size: std::mem::size_of::<DttOpts>() as u32,
        flags: DTT_TEXTCOLOR | DTT_COMPOSITED,
        text_color: color,
        border: 0,
        shadow: 0,
        shadow_type: 0,
        shadow_x: 0,
        shadow_y: 0,
        border_size: 0,
        font_prop: 0,
        color_prop: 0,
        state_id: 0,
        apply_overlay: 0,
        glow: 0,
        callback: std::ptr::null(),
        param: 0,
    }
}

fn present_window(hwnd: isize, dc: isize, x: i32, y: i32, w: i32, h: i32) -> bool {
    if present(hwnd, dc, x, y, w, h) {
        return true;
    }
    unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    if present(hwnd, dc, x, y, w, h) {
        return true;
    }
    ALLOW_HIDE.store(true, Ordering::SeqCst);
    unsafe { ShowWindow(hwnd, SW_HIDE) };
    ALLOW_HIDE.store(false, Ordering::SeqCst);
    false
}

fn present(hwnd: isize, dc: isize, x: i32, y: i32, w: i32, h: i32) -> bool {
    unsafe {
        let dst = Point { x, y };
        let size = WinSize { cx: w, cy: h };
        let src = Point { x: 0, y: 0 };
        let blend = Blend {
            op: AC_SRC_OVER,
            flags: 0,
            alpha: 255,
            format: AC_SRC_ALPHA,
        };
        UpdateLayeredWindow(hwnd, 0, &dst, &size, dc, &src, 0, &blend, ULW_ALPHA) != 0
    }
}

pub(super) struct Dib {
    pub(super) dc: isize,
    bitmap: isize,
    old: isize,
    pub(super) bits: *mut u8,
    pub(super) count: usize,
}

impl Dib {
    pub(super) fn new(w: i32, h: i32) -> Option<Self> {
        if !(1..=2000).contains(&w) || !(1..=400).contains(&h) {
            return None;
        }
        unsafe {
            let dc = CreateCompatibleDC(0);
            if dc == 0 {
                return None;
            }
            let header = BitmapInfoHeader {
                size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                width: w,
                height: -h,
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels: 0,
                y_pels: 0,
                clr_used: 0,
                clr_important: 0,
            };
            let mut bits: *mut u8 = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &header, 0, &mut bits, 0, 0);
            if bitmap == 0 || bits.is_null() {
                if bitmap != 0 {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            let count = (w as usize).saturating_mul(h as usize);
            std::ptr::write_bytes(bits, 0, count.saturating_mul(4));
            Some(Self {
                dc,
                bitmap,
                old,
                bits,
                count,
            })
        }
    }

    pub(super) fn clear(&self) {
        unsafe { std::ptr::write_bytes(self.bits, 0, self.count.saturating_mul(4)) };
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            if self.dc != 0 && self.old != 0 {
                SelectObject(self.dc, self.old);
            }
            if self.bitmap != 0 {
                DeleteObject(self.bitmap);
            }
            if self.dc != 0 {
                DeleteDC(self.dc);
            }
        }
    }
}

pub(super) struct FontSpec {
    pub(super) temp_px: i32,
    pub(super) label_px: i32,
    pub(super) temp_h: i32,
    pub(super) label_h: i32,
    pub(super) gap_y: i32,
}

pub(super) fn layout_columns(
    cols: &[Col],
    dpi: i32,
    spec: FontSpec,
    temp_font: isize,
    label_font: isize,
) -> Layout {
    let col_gap = css_device(8, dpi);
    let dc = unsafe { CreateCompatibleDC(0) };
    let mut widths = Vec::with_capacity(cols.len());
    for col in cols {
        let (temp_w, _) = text_extent(dc, temp_font, &col.text);
        let (label_w, _) = text_extent(dc, label_font, &col.label);
        widths.push(temp_w.max(label_w).saturating_add(4).clamp(8, 800));
    }
    if dc != 0 {
        unsafe { DeleteDC(dc) };
    }
    let gaps = col_gap.saturating_mul(cols.len().saturating_sub(1) as i32);
    let w = widths
        .iter()
        .copied()
        .sum::<i32>()
        .saturating_add(gaps)
        .clamp(8, 1600);
    Layout {
        widths,
        col_gap,
        w,
        temp_px: spec.temp_px,
        label_px: spec.label_px,
        temp_h: spec.temp_h,
        label_h: spec.label_h,
        gap_y: spec.gap_y,
    }
}

pub(super) fn fit_fonts(dpi: i32, tray_h: i32) -> FontSpec {
    let (mut temp_px, mut label_px) = css_sizes(dpi, tray_h);
    loop {
        let temp_h = line_box(temp_px, dpi);
        let label_h = line_box(label_px, dpi);
        let gap_y = css_device(1, dpi);
        if temp_h + gap_y + label_h <= tray_h || temp_px <= 11 {
            return FontSpec {
                temp_px,
                label_px,
                temp_h,
                label_h,
                gap_y,
            };
        }
        temp_px -= 1;
        label_px = (temp_px * 11 / 15).max(8);
    }
}

fn css_sizes(dpi: i32, tray_h: i32) -> (i32, i32) {
    let logical = mul_div(tray_h, 96, dpi.max(96));
    if logical < 42 {
        (13, 10)
    } else {
        (15, 11)
    }
}

fn css_device(px: i32, dpi: i32) -> i32 {
    mul_div(px.max(1), dpi.max(96), 96).max(1)
}

fn line_box(css_px: i32, dpi: i32) -> i32 {
    mul_div(css_px.saturating_mul(21), dpi.max(96), 1920).max(1)
}

fn text_extent(dc: isize, font: isize, text: &str) -> (i32, i32) {
    if dc == 0 || font == 0 {
        return (48, 16);
    }
    let text = wide(text);
    unsafe {
        let old = SelectObject(dc, font);
        let mut rc = Rect::zero();
        DrawTextW(dc, text.as_ptr(), -1, &mut rc, DT_MEASURE);
        if old != 0 {
            SelectObject(dc, old);
        }
        ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
    }
}

pub(super) fn create_font(css_px: i32, dpi: i32, weight: i32) -> isize {
    // "Segoe UI" at 600 is snapped to Bold (700) by GDI, which pinches the digit 8.
    // The previous taskbar used CSS font-weight 600, i.e. Segoe UI Semibold.
    let (face, weight) = if weight >= FW_SEMIBOLD {
        match semibold_face() {
            Some(face) => (face, FW_SEMIBOLD),
            None => (preferred_face(), FW_NORMAL),
        }
    } else {
        (preferred_face(), weight)
    };
    let height = -css_device(css_px, dpi);
    unsafe {
        let font = CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            face.charset,
            0,
            0,
            ANTIALIASED_QUALITY,
            0,
            face.name.as_ptr(),
        );
        if font != 0 {
            return font;
        }
        let tahoma = wide("Tahoma");
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            0,
            0,
            ANTIALIASED_QUALITY,
            0,
            tahoma.as_ptr(),
        )
    }
}

fn delete_font(dc: isize, font: isize) {
    if font == 0 {
        return;
    }
    unsafe {
        if dc != 0 {
            let stock = GetStockObject(SYSTEM_FONT);
            if stock != 0 {
                SelectObject(dc, stock);
            }
        }
        DeleteObject(font);
    }
}

struct FaceChoice {
    name: Vec<u16>,
    charset: u32,
}

fn semibold_face() -> Option<&'static FaceChoice> {
    static FACE: OnceLock<Option<FaceChoice>> = OnceLock::new();
    FACE.get_or_init(|| {
        if face_resolves("Segoe UI Semibold", DEFAULT_CHARSET, "semibold") {
            Some(FaceChoice {
                name: wide("Segoe UI Semibold"),
                charset: DEFAULT_CHARSET,
            })
        } else {
            None
        }
    })
    .as_ref()
}

fn preferred_face() -> &'static FaceChoice {
    static FACE: OnceLock<FaceChoice> = OnceLock::new();
    FACE.get_or_init(|| {
        if face_resolves("Segoe UI", DEFAULT_CHARSET, "segoe") {
            FaceChoice {
                name: wide("Segoe UI"),
                charset: DEFAULT_CHARSET,
            }
        } else if face_resolves("Microsoft YaHei UI", GB2312_CHARSET, "yahei")
            || face_resolves("微软雅黑 UI", GB2312_CHARSET, "雅黑")
        {
            FaceChoice {
                name: wide("Microsoft YaHei UI"),
                charset: GB2312_CHARSET,
            }
        } else if face_resolves("微软雅黑", GB2312_CHARSET, "雅黑") {
            FaceChoice {
                name: wide("微软雅黑"),
                charset: GB2312_CHARSET,
            }
        } else {
            FaceChoice {
                name: wide("Tahoma"),
                charset: DEFAULT_CHARSET,
            }
        }
    })
}

fn face_resolves(name: &str, charset: u32, hint: &str) -> bool {
    unsafe {
        let requested = wide(name);
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            FW_NORMAL,
            0,
            0,
            0,
            charset,
            0,
            0,
            ANTIALIASED_QUALITY,
            0,
            requested.as_ptr(),
        );
        if font == 0 {
            return false;
        }
        let dc = CreateCompatibleDC(0);
        if dc == 0 {
            DeleteObject(font);
            return false;
        }
        let old = SelectObject(dc, font);
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(dc, buf.len() as i32, buf.as_mut_ptr());
        if old != 0 {
            SelectObject(dc, old);
        }
        DeleteObject(font);
        DeleteDC(dc);
        if n <= 0 {
            return false;
        }
        let end = buf.iter().position(|&unit| unit == 0).unwrap_or(n as usize);
        let face = String::from_utf16_lossy(&buf[..end.min(buf.len())]);
        face.to_ascii_lowercase().contains(hint) || face.contains(hint)
    }
}

pub(super) fn mm_to_px(dpi: i32, mm: i32) -> i32 {
    mul_div(dpi.max(96), mm.saturating_mul(10), 254).max(1)
}

fn mul_div(value: i32, num: i32, den: i32) -> i32 {
    if den == 0 {
        return value;
    }
    let product = value as i64 * num as i64;
    let den = den as i64;
    let rounded = if product >= 0 {
        product + den / 2
    } else {
        product - den / 2
    };
    (rounded / den) as i32
}

#[cfg(test)]
mod tests {
    use super::{temp_text, tint_span_slice};
    use crate::taskbar::ffi::COLOR_LIGHT;

    #[test]
    fn tint_span_preserves_second_column_in_gdi_fallback() {
        // Two 2x1 columns side by side drawn by GDI (alpha == 0, white RGB).
        let mut px = [0x00FF_FFFFu32, 0x0080_8080, 0x00FF_FFFF, 0x00C0_C0C0];
        tint_span_slice(&mut px, 4, 1, 0, 2, COLOR_LIGHT, false);
        tint_span_slice(&mut px, 4, 1, 2, 4, COLOR_LIGHT, false);
        assert_eq!(px[0] >> 24, 0xFF);
        assert_eq!(px[1] >> 24, 0x80);
        assert_eq!(px[2] >> 24, 0xFF);
        assert_eq!(px[3] >> 24, 0xC0);
    }

    #[test]
    fn temp_text_uses_consistent_unit() {
        assert_eq!(temp_text(Some(52)), "52℃");
        assert_eq!(temp_text(None), "--℃");
    }
}
