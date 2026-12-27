//! 轻量 GDI+ 绘图封装：渐变、圆角矩形、路径、抗锯齿线条。
//! 相比 GPUI/D3D 渲染栈几乎不占内存。
#![allow(non_snake_case)]

use std::ptr::null_mut;

use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::Graphics::GdiPlus::*;

/// 不透明颜色（0xRRGGBB -> 0xFFRRGGBB）
pub const fn rgb(hex: u32) -> u32 {
    0xFF00_0000 | (hex & 0x00FF_FFFF)
}

/// 带透明度颜色（rgb: 0xRRGGBB, a: 0..255）
pub const fn rgba(hex: u32, a: u8) -> u32 {
    ((a as u32) << 24) | (hex & 0x00FF_FFFF)
}

pub struct GdiPlus {
    token: usize,
}

impl GdiPlus {
    pub fn new() -> Option<Self> {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: 0,
            SuppressExternalCodecs: 0,
        };
        let mut token = 0usize;
        let status = unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
        if status == 0 {
            Some(Self { token })
        } else {
            None
        }
    }
}

impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.token) }
    }
}

unsafe fn round_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> *mut GpPath {
    let mut p: *mut GpPath = null_mut();
    GdipCreatePath(FillModeAlternate, &mut p);
    if p.is_null() {
        return p;
    }
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    if r <= 0.01 {
        GdipAddPathRectangle(p, x, y, w, h);
    } else {
        let d = r * 2.0;
        GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
        GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
        GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
        GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
        GdipClosePathFigure(p);
    }
    p
}

/// CSS 角度（0=向上，90=向右，180=向下）的线性渐变端点
fn gradient_points(x: f32, y: f32, w: f32, h: f32, css_deg: f32) -> (PointF, PointF) {
    let rad = css_deg.to_radians();
    let dx = rad.sin();
    let dy = -rad.cos();
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    // 覆盖矩形四角在渐变方向上的最大投影
    let half = (w * dx.abs() + h * dy.abs()) * 0.5;
    (
        PointF {
            X: cx - dx * half,
            Y: cy - dy * half,
        },
        PointF {
            X: cx + dx * half,
            Y: cy + dy * half,
        },
    )
}

pub struct Canvas {
    g: *mut GpGraphics,
}

impl Canvas {
    pub fn new(hdc: HDC) -> Self {
        let mut g: *mut GpGraphics = null_mut();
        unsafe {
            GdipCreateFromHDC(hdc, &mut g);
            if !g.is_null() {
                GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);
            }
        }
        Self { g }
    }

    pub fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if self.g.is_null() || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let mut b: *mut GpSolidFill = null_mut();
            if GdipCreateSolidFill(color, &mut b) == 0 {
                GdipFillRectangle(self.g, b as *mut GpBrush, x, y, w, h);
                GdipDeleteBrush(b as *mut GpBrush);
            }
        }
    }

    pub fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: u32) {
        if self.g.is_null() || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let mut b: *mut GpSolidFill = null_mut();
            if GdipCreateSolidFill(color, &mut b) == 0 {
                GdipFillPath(self.g, b as *mut GpBrush, path);
                GdipDeleteBrush(b as *mut GpBrush);
            }
            GdipDeletePath(path);
        }
    }

    pub fn fill_round_grad(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        c1: u32,
        c2: u32,
        css_deg: f32,
    ) {
        if self.g.is_null() || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let (p1, p2) = gradient_points(x, y, w, h, css_deg);
            let mut brush: *mut GpLineGradient = null_mut();
            if GdipCreateLineBrush(&p1, &p2, c1, c2, WrapModeTile, &mut brush) == 0 {
                GdipFillPath(self.g, brush as *mut GpBrush, path);
                GdipDeleteBrush(brush as *mut GpBrush);
            }
            GdipDeletePath(path);
        }
    }

    /// 整窗线性渐变背景
    pub fn fill_rect_grad(&self, x: f32, y: f32, w: f32, h: f32, c1: u32, c2: u32, css_deg: f32) {
        if self.g.is_null() || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let (p1, p2) = gradient_points(x, y, w, h, css_deg);
            let mut brush: *mut GpLineGradient = null_mut();
            if GdipCreateLineBrush(&p1, &p2, c1, c2, WrapModeTile, &mut brush) == 0 {
                GdipFillRectangle(self.g, brush as *mut GpBrush, x, y, w, h);
                GdipDeleteBrush(brush as *mut GpBrush);
            }
        }
    }

    pub fn stroke_round(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        width: f32,
        color: u32,
    ) {
        if self.g.is_null() || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let mut pen: *mut GpPen = null_mut();
            if GdipCreatePen1(color, width, UnitPixel, &mut pen) == 0 {
                GdipDrawPath(self.g, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }
    }

    pub fn fill_round_border(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        fill: u32,
        border: u32,
        border_w: f32,
    ) {
        self.fill_round(x, y, w, h, radius, fill);
        // 描边居中在几何边界上，内缩半个线宽避免外溢
        let inset = border_w * 0.5;
        self.stroke_round(
            x + inset,
            y + inset,
            w - border_w,
            h - border_w,
            (radius - inset).max(0.0),
            border_w,
            border,
        );
    }

    pub fn fill_ellipse(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if self.g.is_null() || w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let mut b: *mut GpSolidFill = null_mut();
            if GdipCreateSolidFill(color, &mut b) == 0 {
                GdipFillEllipse(self.g, b as *mut GpBrush, x, y, w, h);
                GdipDeleteBrush(b as *mut GpBrush);
            }
        }
    }

    pub fn dot(&self, cx: f32, cy: f32, r: f32, color: u32) {
        self.fill_ellipse(cx - r, cy - r, r * 2.0, r * 2.0, color);
    }

    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: u32, round: bool) {
        if self.g.is_null() {
            return;
        }
        unsafe {
            let mut pen: *mut GpPen = null_mut();
            if GdipCreatePen1(color, width, UnitPixel, &mut pen) == 0 {
                if round {
                    GdipSetPenStartCap(pen, LineCapRound);
                    GdipSetPenEndCap(pen, LineCapRound);
                }
                GdipDrawLine(self.g, pen, x1, y1, x2, y2);
                GdipDeletePen(pen);
            }
        }
    }

    pub fn fill_polygon(&self, pts: &[(f32, f32)], color: u32) {
        if self.g.is_null() || pts.len() < 3 {
            return;
        }
        let points: Vec<PointF> = pts.iter().map(|&(x, y)| PointF { X: x, Y: y }).collect();
        unsafe {
            let mut path: *mut GpPath = null_mut();
            if GdipCreatePath(FillModeAlternate, &mut path) != 0 || path.is_null() {
                return;
            }
            GdipAddPathPolygon(path, points.as_ptr(), points.len() as i32);
            let mut b: *mut GpSolidFill = null_mut();
            if GdipCreateSolidFill(color, &mut b) == 0 {
                GdipFillPath(self.g, b as *mut GpBrush, path);
                GdipDeleteBrush(b as *mut GpBrush);
            }
            GdipDeletePath(path);
        }
    }

    pub fn clip_round(&self, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        if self.g.is_null() {
            return;
        }
        unsafe {
            let path = round_rect_path(x, y, w, h, radius);
            if !path.is_null() {
                GdipSetClipPath(self.g, path, CombineModeReplace);
                GdipDeletePath(path);
            }
        }
    }

    pub fn reset_clip(&self) {
        if !self.g.is_null() {
            unsafe { GdipResetClip(self.g); }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        if !self.g.is_null() {
            unsafe {
                GdipFlush(self.g, FlushIntentionSync);
                GdipDeleteGraphics(self.g);
            }
        }
    }
}
