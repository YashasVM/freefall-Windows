//! Anti-aliased marks rendered into a top-down, premultiplied DIB. The CPU
//! renderer works on remote desktops without a DirectComposition device.

use super::board::{Mark, Window, distance, paced, padded};
use powerdive_client_core::draw::{PointPx, Rect, Shape};
use std::ptr::{null, null_mut};
use std::time::Instant;
use windows::Win32::Graphics::GdiPlus as gp;
use windows::core::{PCWSTR, w};

fn check(status: gp::Status) -> Result<(), String> {
    if status == gp::Ok {
        Ok(())
    } else {
        Err(format!("overlay graphics error {}", status.0))
    }
}

pub(super) struct Graphics(usize);
impl Graphics {
    pub fn start() -> Result<Self, String> {
        let mut token = 0;
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: true.into(),
            ..Default::default()
        };
        // SAFETY: started once on this worker before any GDI+ object is created.
        unsafe {
            check(gp::GdiplusStartup(&mut token, &input, null_mut()))?;
        }
        Ok(Self(token))
    }
}
impl Drop for Graphics {
    fn drop(&mut self) {
        // SAFETY: every canvas has already been destroyed.
        unsafe {
            gp::GdiplusShutdown(self.0);
        }
    }
}

fn rect([x, y, w, h]: Rect) -> gp::RectF {
    gp::RectF {
        X: x as f32,
        Y: y as f32,
        Width: w as f32,
        Height: h as f32,
    }
}
fn point([x, y]: PointPx) -> gp::PointF {
    gp::PointF {
        X: x as f32,
        Y: y as f32,
    }
}

fn argb([r, g, b, a]: [u8; 4], opacity: f64) -> u32 {
    u32::from_be_bytes([(f64::from(a) * opacity) as u8, r, g, b])
}

struct Pen(*mut gp::GpPen);
impl Pen {
    fn new(color: u32, width: f64) -> Result<Self, String> {
        let mut ptr = null_mut();
        // SAFETY: each pen owns the returned GDI+ object.
        unsafe {
            check(gp::GdipCreatePen1(color, width as f32, gp::UnitPixel, &mut ptr))?;
            let pen = Self(ptr);
            check(gp::GdipSetPenLineCap197819(
                ptr,
                gp::LineCapRound,
                gp::LineCapRound,
                gp::DashCapRound,
            ))?;
            check(gp::GdipSetPenLineJoin(ptr, gp::LineJoinRound))?;
            Ok(pen)
        }
    }
}
impl Drop for Pen {
    fn drop(&mut self) {
        // SAFETY: uniquely owned.
        unsafe {
            gp::GdipDeletePen(self.0);
        }
    }
}

struct Brush(*mut gp::GpBrush);
impl Brush {
    fn new(color: u32) -> Result<Self, String> {
        let mut ptr = null_mut();
        // SAFETY: solid fills are a subtype of GpBrush.
        unsafe {
            check(gp::GdipCreateSolidFill(color, &mut ptr))?;
        }
        Ok(Self(ptr.cast()))
    }
}
impl Drop for Brush {
    fn drop(&mut self) {
        // SAFETY: uniquely owned.
        unsafe {
            gp::GdipDeleteBrush(self.0);
        }
    }
}

struct Font(*mut gp::GpFont);
impl Font {
    fn new(size: f64, bold: bool) -> Result<Self, String> {
        let mut family = null_mut();
        let mut ptr = null_mut();
        // SAFETY: the family is needed only to construct this font.
        unsafe {
            if gp::GdipCreateFontFamilyFromName(w!("Segoe UI"), null_mut(), &mut family) != gp::Ok {
                check(gp::GdipGetGenericFontFamilySansSerif(&mut family))?;
            }
            let status = gp::GdipCreateFont(family, size as f32, i32::from(bold), gp::UnitPixel, &mut ptr);
            gp::GdipDeleteFontFamily(family);
            check(status)?;
        }
        Ok(Self(ptr))
    }
}
impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: uniquely owned.
        unsafe {
            gp::GdipDeleteFont(self.0);
        }
    }
}

pub(super) struct Canvas<'a> {
    _pixels: &'a mut [u8],
    bitmap: *mut gp::GpBitmap,
    g: *mut gp::GpGraphics,
}

impl Drop for Canvas<'_> {
    fn drop(&mut self) {
        // SAFETY: graphics borrow the bitmap, which borrows the DIB.
        unsafe {
            if !self.g.is_null() {
                gp::GdipDeleteGraphics(self.g);
            }
            gp::GdipDisposeImage(self.bitmap.cast());
        }
    }
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u8], w: &Window) -> Result<Self, String> {
        let [x, y, width, height] = w.clip;
        let (width, height) = (width as i32, height as i32);
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        pixels.fill(0);
        // PixelFormat32bppPARGB from gdipluspixelformats.h.
        let fmt = 11 | (32 << 8) | gp::PixelFormatAlpha | gp::PixelFormatPAlpha | gp::PixelFormatGDI;
        let mut bitmap = null_mut();
        // SAFETY: the DIB is exclusively borrowed until both GDI+ objects drop.
        unsafe {
            check(gp::GdipCreateBitmapFromScan0(
                width,
                height,
                width * 4,
                fmt as i32,
                Some(pixels.as_mut_ptr()),
                &mut bitmap,
            ))?;
            let mut canvas = Self {
                _pixels: pixels,
                bitmap,
                g: null_mut(),
            };
            check(gp::GdipGetImageGraphicsContext(bitmap.cast(), &mut canvas.g))?;
            let g = canvas.g;
            check(gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias))?;
            check(gp::GdipSetTextRenderingHint(g, gp::TextRenderingHintAntiAliasGridFit))?;
            check(gp::GdipTranslateWorldTransform(
                g,
                -x as f32,
                -y as f32,
                gp::MatrixOrderPrepend,
            ))?;
            // Also clip decoration, animated curves, glyphs and shadows.
            for r in &w.scan.protected {
                let b = rect(*r);
                check(gp::GdipSetClipRect(
                    g,
                    b.X,
                    b.Y,
                    b.Width,
                    b.Height,
                    gp::CombineModeExclude,
                ))?;
            }
            Ok(canvas)
        }
    }

    pub fn finish(&self) -> Result<(), String> {
        // SAFETY: complete the CPU writes before the bitmap is presented.
        unsafe { check(gp::GdipFlush(self.g, gp::FlushIntentionSync)) }
    }

    fn fill(&self, r: Rect, color: u32, oval: bool) -> Result<(), String> {
        let b = rect(r);
        let brush = Brush::new(color)?;
        // SAFETY: all objects belong to this renderer and outlive the call.
        unsafe {
            check(if oval {
                gp::GdipFillEllipse(self.g, brush.0, b.X, b.Y, b.Width, b.Height)
            } else {
                gp::GdipFillRectangle(self.g, brush.0, b.X, b.Y, b.Width, b.Height)
            })
        }
    }

    fn outline(&self, r: Rect, color: u32, width: f64, oval: bool) -> Result<(), String> {
        let b = rect(r);
        let pen = Pen::new(color, width)?;
        // SAFETY: pen and graphics live throughout this call.
        unsafe {
            check(if oval {
                gp::GdipDrawEllipse(self.g, pen.0, b.X, b.Y, b.Width, b.Height)
            } else {
                gp::GdipDrawRectangle(self.g, pen.0, b.X, b.Y, b.Width, b.Height)
            })
        }
    }

    fn lines(&self, points: &[PointPx], color: u32, width: f64, smooth: bool) -> Result<(), String> {
        let pts = points.iter().copied().map(point).collect::<Vec<_>>();
        let pen = Pen::new(color, width)?;
        // SAFETY: the line's point count matches the buffer.
        unsafe {
            check(if smooth && pts.len() > 2 {
                gp::GdipDrawCurve2(self.g, pen.0, pts.as_ptr(), pts.len() as i32, 0.35)
            } else {
                gp::GdipDrawLines(self.g, pen.0, pts.as_ptr(), pts.len() as i32)
            })
        }
    }

    fn string(&self, s: &[u16], font: &Font, r: Rect, color: u32) -> Result<(), String> {
        let brush = Brush::new(color)?;
        // SAFETY: length counts UTF-16 units in the borrowed text.
        unsafe {
            check(gp::GdipDrawString(
                self.g,
                PCWSTR(s.as_ptr()),
                s.len() as i32,
                font.0,
                &rect(r),
                null(),
                brush.0,
            ))
        }
    }

    fn caption(
        &self,
        w: &Window,
        m: &Mark,
        anchor: PointPx,
        now: Instant,
        opacity: f64,
    ) -> Result<(Rect, bool), String> {
        let spec = &m.drawing.spec;
        let card = matches!(spec.shape, Shape::Card | Shape::Answer);
        let scale = w.scale;
        let font = Font::new(if card { 15. * scale } else { 14. * scale }, !card)?;
        let [x, y, bw, bh] = w.clip;
        let pad = if card { 12. * scale } else { 7. * scale };
        let max_width = (bw - 4. * pad).min(if card { 460. * scale } else { 320. * scale });
        let max_height = (bh - 4. * pad).min(if card { 560. * scale } else { 124. * scale });
        if max_width < 24. || max_height < 18. {
            return Err("draw_limit: insufficient space for label".into());
        }
        let text: Vec<u16> = spec.text.encode_utf16().collect();
        let mut start = 0;
        let mut pages = Vec::new();
        // Measure using the actual glyphs, font fallback and monitor scale.
        while start < text.len() {
            let mut size = gp::RectF::default();
            let mut fit = 0;
            let layout = rect([0., 0., max_width, max_height]);
            // SAFETY: text remains valid for the call, output buffers are owned.
            unsafe {
                check(gp::GdipMeasureString(
                    self.g,
                    PCWSTR(text[start..].as_ptr()),
                    (text.len() - start) as i32,
                    font.0,
                    &layout,
                    null(),
                    &mut size,
                    &mut fit,
                    null_mut(),
                ))?;
            }
            if fit <= 0 || pages.len() >= 64 {
                return Err("draw_limit: text does not fit".into());
            }
            let end = (start + fit as usize).min(text.len());
            pages.push((
                start,
                end,
                f64::from(size.Width).ceil().min(max_width),
                f64::from(size.Height).ceil().min(max_height),
            ));
            start = end;
        }
        let page = (now.duration_since(m.start).as_secs() / 6) as usize % pages.len();
        let (from, to, tw, th) = pages[page];
        let (cw, ch) = (tw + pad * 2., th + pad * 2.);
        let [a, b] = anchor;
        let gap = 14. * scale;
        let positions = [
            [a - cw * 0.5, b + gap],
            [a - cw * 0.5, b - gap - ch],
            [a + gap, b - ch * 0.5],
            [a - gap - cw, b - ch * 0.5],
            [x + pad, y + pad],
            [x + bw - cw - pad, y + pad],
            [x + pad, y + bh - ch - pad],
            [x + bw - cw - pad, y + bh - ch - pad],
        ];
        let r = positions
            .into_iter()
            .map(|[l, t]| {
                [
                    l.clamp(x + pad, x + bw - cw - pad),
                    t.clamp(y + pad, y + bh - ch - pad),
                    cw,
                    ch,
                ]
            })
            .find(|r| !w.protected(padded(*r, 2.)))
            .ok_or("draw_secure_field")?;
        let [left, top, _, _] = r;
        let accent = argb(spec.rgba, opacity);
        if spec.shape != Shape::Text {
            self.fill(r, argb([16, 25, 43, 243], opacity), false)?;
            self.fill([left, top, 3. * scale, ch], accent, false)?;
        }
        let body = [left + pad, top + pad, tw + 2., th + 2.];
        let glyphs = &text[from..to];
        if spec.shape == Shape::Text {
            for [dx, dy] in [[-1., 0.], [1., 0.], [0., 1.], [0., -1.]] {
                self.string(
                    glyphs,
                    &font,
                    [body[0] + dx, body[1] + dy, body[2], body[3]],
                    argb([0, 0, 0, 230], opacity),
                )?;
            }
        }
        self.string(
            glyphs,
            &font,
            body,
            if spec.shape == Shape::Text {
                accent
            } else {
                argb([255; 4], opacity)
            },
        )?;
        if pages.len() > 1 {
            self.fill(
                [
                    left + cw * page as f64 / pages.len() as f64,
                    top + ch - 2. * scale,
                    cw / pages.len() as f64,
                    2. * scale,
                ],
                accent,
                false,
            )?;
        }
        Ok((r, pages.len() > 1))
    }

    // Use the same font and layout width for measurement and painting. GDI+
    // accounts for fallback fonts, explicit line breaks and unbroken words.
    pub fn bubble_pages(&self, label: &str, scale: f64, max_height: f64) -> Result<Vec<(Vec<u16>, f64)>, String> {
        let font = Font::new(14. * scale, false)?;
        let text: Vec<u16> = label.encode_utf16().collect();
        let mut pages = Vec::new();
        let mut start = 0;
        while start < text.len() {
            let mut size = gp::RectF::default();
            let mut fit = 0;
            let area = rect([0., 0., 250. * scale, max_height - 24. * scale]);
            // SAFETY: GDI+ borrows the UTF-16 slice for this call only.
            unsafe {
                check(gp::GdipMeasureString(
                    self.g,
                    PCWSTR(text[start..].as_ptr()),
                    (text.len() - start) as i32,
                    font.0,
                    &area,
                    null(),
                    &mut size,
                    &mut fit,
                    null_mut(),
                ))?;
            }
            if fit <= 0 {
                return Err("Cannot measure assistant text".into());
            }
            let end = (start + fit as usize).min(text.len());
            pages.push((
                text[start..end].to_vec(),
                (size.Height as f64 + 24. * scale).ceil().max(46. * scale),
            ));
            start = end;
        }
        if pages.is_empty() {
            pages.push((vec![], 46. * scale));
        }
        Ok(pages)
    }

    pub fn buddy(
        &self,
        [left, top]: PointPx,
        s: f64,
        pulse: f64,
        label: &[u16],
        height: f64,
        progress: Option<f64>,
    ) -> Result<(), String> {
        let width = 310. * s;
        let radius = 18. * s;
        let radius = radius.min(height / 2.);
        let diameter = (2. * radius) as f32;
        let right = left + width - 2. * radius;
        let bottom = top + height - 2. * radius;
        let mut path = null_mut();
        let mut gradient = null_mut();
        let rim = Pen::new(0xdfffffff, 1.5 * s)?;
        let shadow = Pen::new(0x30123354, 4. * s)?;
        // SAFETY: GDI+ owns the path and gradient until the matching deletes.
        // Release both on drawing failures as well as successful frames.
        unsafe {
            check(gp::GdipCreatePath(gp::FillModeWinding, &mut path))?;
            let drawn = (|| -> Result<(), String> {
                for (a, b, angle) in [
                    (left, top, 180.),
                    (right, top, 270.),
                    (right, bottom, 0.),
                    (left, bottom, 90.),
                ] {
                    check(gp::GdipAddPathArc(
                        path, a as f32, b as f32, diameter, diameter, angle, 90.,
                    ))?;
                }
                check(gp::GdipClosePathFigure(path))?;
                check(gp::GdipCreateLineBrush(
                    &point([left, top]),
                    &point([left, top + height]),
                    0xfbfafcff,
                    0xf6e3eeff,
                    gp::WrapModeTileFlipY,
                    &mut gradient,
                ))?;
                check(gp::GdipDrawPath(self.g, shadow.0, path))?;
                check(gp::GdipFillPath(self.g, gradient.cast(), path))?;
                check(gp::GdipDrawPath(self.g, rim.0, path))
            })();
            if !gradient.is_null() {
                gp::GdipDeleteBrush(gradient.cast());
            }
            gp::GdipDeletePath(path);
            drawn?;
        }
        self.lines(
            &[[left + radius, top + 2. * s], [left + width - radius, top + 2. * s]],
            0xeaffffff,
            2. * s,
            false,
        )?;
        let halo = (15. + 1.8 * pulse) * s;
        self.fill(
            [left + 23. * s - halo, top + 23. * s - halo, halo * 2., halo * 2.],
            0x35265cff,
            true,
        )?;
        self.fill([left + 10. * s, top + 10. * s, 26. * s, 26. * s], 0xff285bcc, true)?;
        for (i, base) in [4., 8., 12., 8., 4.].into_iter().enumerate() {
            let length = (base + pulse * if i % 2 == 0 { 2. } else { 3. }) * s;
            let x = left + (16. + i as f64 * 3.5) * s;
            self.lines(
                &[[x, top + 23. * s - length / 2.], [x, top + 23. * s + length / 2.]],
                0xffffffff,
                2. * s,
                false,
            )?;
        }
        if let Some(fraction) = progress {
            self.lines(
                &[
                    [left + radius, top + height - 5. * s],
                    [left + radius + (width - 2. * radius) * fraction, top + height - 5. * s],
                ],
                0xff2989be,
                2. * s,
                false,
            )?;
        }
        if !label.is_empty() {
            self.string(
                label,
                &Font::new(14. * s, false)?,
                [left + 44. * s, top + 11. * s, 250. * s, height - 20. * s],
                0xff0a2339,
            )?;
        }
        Ok(())
    }

    /// A paper glider. Its tip follows the ink or a pending safety preview.
    pub fn companion(&self, [x, y]: PointPx, scale: f64, opacity: f64) -> Result<(), String> {
        let path = |p: [PointPx; 3], color: [u8; 4]| {
            let points = p.map(|[a, b]| point([x + a * scale, y + b * scale]));
            let brush = Brush::new(argb(color, opacity))?;
            // SAFETY: three initialized points per triangle.
            unsafe { check(gp::GdipFillPolygon2(self.g, brush.0, points.as_ptr(), 3)) }
        };
        path([[0., 0.], [9., -26.], [28., -7.]], [11, 24, 45, 255])?;
        path([[2., -2.], [10., -23.], [14., -12.]], [235, 251, 255, 255])?;
        path([[2., -2.], [14., -12.], [25., -8.]], [58, 191, 255, 255])
    }

    pub fn mark(&self, w: &Window, m: &mut Mark, now: Instant, companion: bool, animate: bool) -> Result<bool, String> {
        use Shape::*;
        let spec = &m.drawing.spec;
        let placement = &m.drawing.place;
        let progress = m.progress(now);
        let opacity = if animate { m.opacity(now) } else { 1. };
        let color = argb(spec.rgba, opacity);
        let dark = argb([9, 18, 33, 180], opacity);
        let scale = w.scale;
        let width = f64::from(spec.width) * scale;
        let p = placement.anchor;
        let mut anchor = p;
        let mut tip = p;
        let redraw = progress < 1. || opacity < 1.;
        let [x, y, rw, rh] = placement.rect;
        match spec.shape {
            Point | Step => {
                let radius = if spec.shape == Step {
                    14. * scale
                } else {
                    (12. + 9. * (1. - progress)) * scale
                };
                let r = padded([p[0], p[1], 0., 0.], radius);
                self.fill(
                    r,
                    if spec.shape == Step {
                        dark
                    } else {
                        argb(spec.rgba, opacity * 0.18)
                    },
                    true,
                )?;
                self.outline(r, dark, 5. * scale, true)?;
                self.outline(r, color, 3. * scale, true)?;
                if let Some(number) = spec.step {
                    let text = number.to_string().encode_utf16().collect::<Vec<_>>();
                    let font = Font::new(14. * scale, true)?;
                    self.string(
                        &text,
                        &font,
                        [
                            p[0] - (if number < 10 { 6. } else { 10. }) * scale,
                            p[1] - 10. * scale,
                            26. * scale,
                            24. * scale,
                        ],
                        argb([255; 4], opacity),
                    )?;
                } else {
                    self.fill(padded([p[0], p[1], 0., 0.], 3.5 * scale), color, true)?;
                    if companion {
                        tip = [
                            p[0] + (1. - progress).powi(2) * 60. * scale,
                            p[1] - progress * (1. - progress) * 80. * scale,
                        ];
                    }
                }
                anchor[1] += radius;
            }
            Box | Highlight | Circle | Ellipse => {
                let oval = matches!(spec.shape, Circle | Ellipse);
                let mut r = placement.rect;
                if spec.element.is_some() {
                    r = if spec.shape == Circle {
                        padded([p[0], p[1], 0., 0.], rw.hypot(rh) / 2. + 4. * scale)
                    } else {
                        padded(r, 4. * scale)
                    };
                }
                if spec.shape == Highlight {
                    self.fill(r, argb(spec.rgba, opacity * 0.24), false)?;
                }
                self.outline(r, dark, width + 2. * scale, oval)?;
                self.outline(r, color, width, oval)?;
                anchor = [p[0], y + rh];
                tip = [x + rw, y];
            }
            Line | Arrow | Stroke | Pen | Marker => {
                let mut path = if spec.element.is_some() {
                    let [l, t, bw, bh] = w.clip;
                    let sx = if x - l > l + bw - x - rw { -1. } else { 1. };
                    let sy = if y - t > t + bh - y - rh { -1. } else { 1. };
                    let start = [
                        (p[0] + sx * (rw / 2. + 90. * scale)).clamp(l, l + bw),
                        (p[1] + sy * (rh / 2. + 56. * scale)).clamp(t, t + bh),
                    ];
                    let (dx, dy) = (start[0] - p[0], start[1] - p[1]);
                    let u = ((rw / 2. + 3. * scale) / dx.abs())
                        .min((rh / 2. + 3. * scale) / dy.abs())
                        .min(1.);
                    vec![start, [p[0] + dx * u, p[1] + dy * u]]
                } else {
                    paced(&placement.points, progress)
                };
                anchor = path[0];
                if spec.shape == Arrow && !spec.straight {
                    let (a, b) = (path[0], path[1]);
                    let len = distance(a, b).max(1.);
                    let bend = (len * 0.2).min(80. * scale) * if a[0] <= b[0] { -1. } else { 1. };
                    let c = [
                        (a[0] + b[0]) * 0.5 - (b[1] - a[1]) * bend / len,
                        (a[1] + b[1]) * 0.5 + (b[0] - a[0]) * bend / len,
                    ];
                    path = (0..=24)
                        .map(|i| {
                            let u = i as f64 / 24.;
                            let f = |k: usize| a[k] * (1. - u).powi(2) + 2. * c[k] * u * (1. - u) + b[k] * u * u;
                            [f(0), f(1)]
                        })
                        .collect();
                }
                tip = *path.last().unwrap();
                let smooth = spec.shape == Stroke;
                if spec.shape != Marker {
                    self.lines(&path, dark, width + 2. * scale, smooth)?;
                }
                self.lines(
                    &path,
                    if spec.shape == Marker {
                        argb(spec.rgba, opacity * 0.42)
                    } else {
                        color
                    },
                    width,
                    smooth,
                )?;
                if spec.shape == Arrow {
                    let a = path[path.len() - 2];
                    let angle = (tip[1] - a[1]).atan2(tip[0] - a[0]);
                    let wing = |v: f64| {
                        [
                            tip[0] - v.cos() * (9. * scale + width),
                            tip[1] - v.sin() * (9. * scale + width),
                        ]
                    };
                    let head = [wing(angle - 0.55), tip, wing(angle + 0.55)];
                    self.lines(&head, dark, width + 2. * scale, false)?;
                    self.lines(&head, color, width, false)?;
                }
            }
            Label | Text | Card | Answer => {}
            Erase | Clear => unreachable!(),
        }
        if !spec.text.is_empty() {
            let (caption, paged) = self.caption(w, m, anchor, now, opacity)?;
            m.caption = Some(caption);
            m.next_page = paged.then(|| {
                let page = now.duration_since(m.start).as_secs() / 6;
                m.start + std::time::Duration::from_secs(6 * (page + 1))
            });
        }
        if companion && !matches!(spec.shape, Answer | Label | Card | Text | Step) {
            self.companion(tip, scale, opacity)?;
        }
        Ok(redraw)
    }
}

#[test]
fn pages_preserve_all_text() {
    let _graphics = Graphics::start().unwrap();
    let clip = [0., 0., 344., 360.];
    let window = Window {
        id: 0,
        clip,
        rect: clip,
        scale: 1.,
        scan: Default::default(),
    };
    let mut pixels = vec![0; 344 * 360 * 4];
    let canvas = Canvas::new(&mut pixels, &window).unwrap();
    let text = "Long reply 🪂 with line breaks.
"
    .repeat(160)
        + &"a".repeat(1600);
    let pages = canvas.bubble_pages(&text, 1., 340.).unwrap();
    assert!(pages.len() > 1);
    let mut result = String::new();
    for (part, height) in pages {
        result.push_str(&String::from_utf16(&part).unwrap());
        assert!(height <= 360.);
        canvas.buddy([5., 5.], 1., 0., &part, height, Some(0.5)).unwrap();
    }
    assert_eq!(result, text);
}
