//! Overlay state in virtual desktop pixels. No window handle is trusted by
//! name, position or z-order. Each mark stays attached to its original HWND.

use powerdive_client_core::draw::{Drawing, Feedback, Placement, PointPx, Rect, Shape};
use powerdive_client_core::protocol::AxElement;
use std::time::{Duration, Instant};

use Shape::*;

pub(super) fn contains([x, y, w, h]: Rect, [a, b]: PointPx) -> bool {
    a >= x && b >= y && a < x + w && b < y + h
}

pub(super) fn padded([x, y, w, h]: Rect, p: f64) -> Rect {
    [x - p, y - p, w + 2. * p, h + 2. * p]
}

pub(super) fn intersection([x, y, w, h]: Rect, [a, b, c, d]: Rect) -> Option<Rect> {
    let (l, t) = (x.max(a), y.max(b));
    let (r, b) = ((x + w).min(a + c), (y + h).min(b + d));
    (l < r && t < b).then_some([l, t, r - l, b - t])
}

pub(super) fn distance(a: PointPx, b: PointPx) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Traverse a path by distance, so longer segments do not run faster.
pub(super) fn paced(points: &[PointPx], fraction: f64) -> Vec<PointPx> {
    if fraction >= 1. {
        return points.to_vec();
    }
    let mut left = length(points) * fraction;
    let mut out = vec![points[0]];
    for pair in points.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        let d = distance(a, b);
        if d > left {
            out.push([a[0] + (b[0] - a[0]) * left / d, a[1] + (b[1] - a[1]) * left / d]);
            break;
        }
        out.push(b);
        left -= d;
    }
    out
}

fn length(points: &[PointPx]) -> f64 {
    points.windows(2).map(|p| distance(p[0], p[1])).sum()
}

#[derive(Default, Clone, PartialEq)]
pub(super) struct Scan {
    pub protected: Vec<Rect>,
    pub elements: Vec<(AxElement, Rect)>,
}

#[derive(Clone)]
pub(super) struct Window {
    pub id: isize,
    pub rect: Rect,
    pub clip: Rect,
    pub scale: f64,
    pub scan: Scan,
}

impl Window {
    pub fn protected(&self, rect: Rect) -> bool {
        self.scan.protected.iter().any(|&r| intersection(r, rect).is_some())
    }

    fn locate(&self, el: &AxElement, expected: Rect, initial: bool) -> Option<Rect> {
        let mut matches = self.scan.elements.iter().filter_map(|(now, r)| {
            (now.role == el.role && now.id == el.id && now.title == el.title && now.label == el.label).then_some(*r)
        });
        let first = matches.next()?;
        let near = |r: &Rect| r.iter().zip(expected).all(|(a, b)| (a - b).abs() <= 3.);
        if near(&first) {
            return Some(first);
        }
        let second = matches.next();
        if second.is_none() && !initial && (el.id.is_some() || el.title.is_some()) {
            return Some(first);
        }
        second.into_iter().chain(matches).find(near)
    }
}

#[derive(Clone)]
pub(super) struct Mark {
    pub drawing: Drawing,
    pub window: isize,
    pub origin: [f64; 2],
    pub start: Instant,
    pub duration: f64,
    pub end: Option<Instant>,
    pub caption: Option<Rect>,
    pub next_page: Option<Instant>,
}

impl Mark {
    pub fn progress(&self, now: Instant) -> f64 {
        if self.duration == 0. {
            1.
        } else {
            (now.saturating_duration_since(self.start).as_secs_f64() / self.duration).clamp(0., 1.)
        }
    }
    pub fn opacity(&self, now: Instant) -> f64 {
        self.end.map_or(1., |end| {
            (end.saturating_duration_since(now).as_secs_f64() / 0.32).min(1.)
        })
    }
    fn hit(&self, p: PointPx) -> bool {
        if self.caption.is_some_and(|r| contains(r, p)) {
            return true;
        }
        let r = self.drawing.place.rect;
        let slop = 6. + self.drawing.spec.width as f64 / 2.;
        if !contains(padded(r, slop.max(17.)), p) {
            return false;
        }
        match self.drawing.spec.shape {
            Point | Step => distance(self.drawing.place.anchor, p) <= 18.,
            Label | Text | Card | Answer => false,
            Box | Highlight => contains(padded(r, slop), p) && !contains(padded(r, -slop), p),
            Circle | Ellipse => {
                let [cx, cy] = self.drawing.place.anchor;
                let delta = ((p[0] - cx) / r[2] * 2.).hypot((p[1] - cy) / r[3] * 2.);
                (delta - 1.).abs() * r[2].min(r[3]) / 2. <= slop
            }
            _ => self.drawing.place.points.windows(2).any(|pair| {
                let [x, y] = pair[0];
                let (dx, dy) = (pair[1][0] - x, pair[1][1] - y);
                let u = (((p[0] - x) * dx + (p[1] - y) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0., 1.);
                distance([x + dx * u, y + dy * u], p) <= slop
            }),
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Board {
    pub marks: Vec<Mark>,
    pub events: Vec<Feedback>,
    pub preview: Option<(String, isize, PointPx, Instant)>,
}

fn validate(drawing: &Drawing, w: &Window) -> Result<(), String> {
    let p = &drawing.place;
    if drawing.spec.auto_place() {
        return Ok(());
    }
    if !contains(w.clip, p.anchor) || p.points.iter().any(|&point| !contains(w.clip, point)) {
        return Err("off_target_window: drawing outside the selected window".into());
    }
    let pad = match drawing.spec.shape {
        Step | Point => 16.,
        _ => drawing.spec.width as f64 / 2. + 2.,
    };
    if w.protected(padded(p.rect, pad * w.scale)) {
        return Err("draw_secure_field".into());
    }
    Ok(())
}

impl Board {
    pub fn add(&mut self, mut drawing: Drawing, windows: &[Window], now: Instant, animate: bool) -> Result<(), String> {
        let s = &drawing.spec;
        match s.shape {
            Clear => {
                self.marks.clear();
                self.preview = None;
                return Ok(());
            }
            Erase => {
                self.marks.retain(|m| {
                    if s.id.is_some() {
                        m.drawing.spec.id != s.id
                    } else {
                        let region = drawing.place.rect;
                        intersection(padded(m.drawing.place.rect, 1.), region).is_none()
                            && m.caption.is_none_or(|r| intersection(r, region).is_none())
                    }
                });
                return Ok(());
            }
            _ => {}
        }
        let win = windows
            .iter()
            .find(|w| s.auto_place() || contains(w.clip, drawing.place.anchor))
            .ok_or("off_target_window: no selected window at that point")?;
        if let Some(el) = &drawing.element {
            let rect = win.locate(el, drawing.place.rect, true).ok_or("stale_target")?;
            drawing.place = Placement::rect(rect);
        }
        if s.auto_place() {
            drawing.place = Placement::rect(win.clip);
        }
        validate(&drawing, win)?;
        let replaces = |m: &Mark| {
            (s.id.is_some() && m.drawing.spec.id == s.id)
                || (s.shape == Answer && m.drawing.spec.shape == Answer)
                || (s.shape == Point && m.drawing.spec.shape == Point)
        };
        if s.keep
            && self
                .marks
                .iter()
                .filter(|m| !replaces(m) && m.drawing.spec.keep)
                .count()
                >= 8
        {
            return Err("draw_limit: at most eight kept drawings".into());
        }
        self.marks.retain(|m| !replaces(m));
        if self.marks.len() >= 24 {
            let index = self
                .marks
                .iter()
                .position(|m| !m.drawing.spec.keep && m.drawing.spec.shape != Answer)
                .ok_or("draw_limit: too many drawings")?;
            let old = self.marks.remove(index);
            self.event("dismissed", "client", old.drawing.spec.id.into_iter().collect());
        }
        let duration = if !animate {
            0.
        } else if matches!(s.shape, Pen | Marker | Stroke) {
            (length(&drawing.place.points) / (s.speed as f64 * win.scale)).clamp(0.2, 6.)
        } else if s.shape == Point {
            0.28
        } else {
            0.
        };
        let end = (!s.keep && s.shape != Answer)
            .then(|| now + Duration::from_millis(s.ttl_ms) + Duration::from_secs_f64(duration));
        self.marks.push(Mark {
            drawing,
            window: win.id,
            origin: [win.rect[0], win.rect[1]],
            start: now,
            duration,
            end,
            caption: None,
            next_page: None,
        });
        Ok(())
    }

    fn event(&mut self, kind: &'static str, by: &'static str, ids: Vec<String>) {
        if self.events.len() >= 32 {
            self.events.remove(0);
        }
        self.events.push(Feedback { kind, by, ids });
    }

    pub fn clear_user(&mut self) {
        if self.marks.is_empty() && self.preview.is_none() {
            return;
        }
        let ids = self.marks.drain(..).filter_map(|m| m.drawing.spec.id).collect();
        self.preview = None;
        self.event("cleared", "user", ids);
    }

    pub fn click(&mut self, window: isize, point: PointPx, right: bool) -> bool {
        let Some(index) = self.marks.iter().rposition(|m| m.window == window && m.hit(point)) else {
            return false;
        };
        if right {
            let mut ids = Vec::new();
            self.marks.retain(|m| {
                if m.window == window {
                    ids.extend(m.drawing.spec.id.clone());
                    false
                } else {
                    true
                }
            });
            self.event("cleared", "user", ids);
        } else {
            let m = self.marks.remove(index);
            self.event("dismissed", "user", m.drawing.spec.id.into_iter().collect());
        }
        true
    }

    pub fn update(&mut self, windows: &[Window], now: Instant) -> bool {
        let mut changed = false;
        let mut moved = Vec::new();
        let mut dismissed = Vec::new();
        if self.preview.as_ref().is_some_and(|(_, id, _, start)| {
            now.duration_since(*start) >= Duration::from_secs(3) || !windows.iter().any(|w| w.id == *id)
        }) {
            self.preview = None;
            changed = true;
        }
        self.marks.retain_mut(|mark| {
            changed |= mark.next_page.is_some_and(|due| due <= now);
            if mark.end.is_some_and(|end| end <= now) {
                changed = true;
                return false;
            }
            let old = mark.drawing.place.rect;
            let valid = windows.iter().find(|w| w.id == mark.window).is_some_and(|w| {
                let [x, y, _, _] = w.rect;
                let d = &mut mark.drawing;
                d.place.offset(x - mark.origin[0], y - mark.origin[1]);
                mark.origin = [x, y];
                if let Some(el) = &d.element {
                    let Some(r) = w.locate(el, d.place.rect, false) else {
                        return false;
                    };
                    d.place = Placement::rect(r);
                } else if d.spec.auto_place() {
                    d.place = Placement::rect(w.clip);
                }
                validate(d, w).is_ok()
            });
            if !valid {
                dismissed.push(mark.drawing.spec.id.clone());
                changed = true;
            } else if old != mark.drawing.place.rect {
                moved.push(mark.drawing.spec.id.clone());
                changed = true;
            }
            valid
        });
        if !moved.is_empty() {
            self.event("moved", "client", moved.into_iter().flatten().collect());
        }
        if !dismissed.is_empty() {
            self.event("dismissed", "client", dismissed.into_iter().flatten().collect());
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::overlay::paint::{Canvas, Graphics};
    use powerdive_client_core::lines::{Line as Command, parse};
    use powerdive_client_core::plan::Mapping;

    fn drawing(s: &str) -> Drawing {
        let Command::Draw(spec) = parse(s).unwrap() else {
            panic!("{s}")
        };
        let m = Mapping {
            region: [-200., 80., 400., 200.],
            frame: [400, 200],
        };
        let place = if spec.needs_frame() {
            spec.place(m, None).unwrap()
        } else {
            Placement::default()
        };
        Drawing {
            spec,
            place,
            element: None,
        }
    }

    fn window() -> Window {
        Window {
            id: 1,
            rect: [-190., 90., 380., 180.],
            clip: [-190., 90., 380., 180.],
            scale: 1.,
            scan: Scan::default(),
        }
    }

    #[test]
    fn enforces_limits_replacement_erase_click_and_lifetime() {
        let mut b = Board::default();
        let windows = [window()];
        let now = Instant::now();
        for i in 0..8 {
            b.add(drawing(&format!("box 40 40 10 10 @id{i} keep")), &windows, now, true)
                .unwrap();
        }
        assert!(
            b.add(drawing("box 40 40 10 10 keep"), &windows, now, true)
                .unwrap_err()
                .contains("draw_limit")
        );
        b.add(drawing("circle 40 40 10 @id1 keep"), &windows, now, true)
            .unwrap();
        assert_eq!(b.marks.len(), 8);
        for i in 0..22 {
            b.add(drawing(&format!("box 100 80 10 10 @temp{i}")), &windows, now, true)
                .unwrap();
        }
        assert_eq!(b.marks.len(), 24);
        assert_eq!(b.events.len(), 6);
        assert!(b.events[0].ids.contains(&"temp0".to_string()));
        assert!(b.update(&windows, now + Duration::from_secs(10)));
        assert_eq!(b.marks.len(), 8);
        b.add(drawing("erase @id7"), &windows, now, true).unwrap();
        assert_eq!(b.marks.len(), 7);
        assert!(!b.click(2, [-160., 120.], false));
        assert!(b.click(1, [-160., 120.], false));
        assert_eq!(b.marks.len(), 6);
        b.add(drawing("erase 30 30 45 45"), &windows, now, true).unwrap();
        assert!(b.marks.is_empty());
    }

    #[test]
    fn clipped_target_and_secure_rectangles_are_revalidated_on_move() {
        let mut b = Board::default();
        let mut windows = [window()];
        let now = Instant::now();
        assert!(b.add(drawing("point 1 1"), &windows, now, true).is_err());
        assert!(b.add(drawing("pen 11 11 -2 0"), &windows, now, true).is_err());
        b.add(drawing("point 50 50 @help"), &windows, now, false).unwrap();
        windows[0].rect[0] += 25.;
        windows[0].clip = windows[0].rect;
        assert!(b.update(&windows, now));
        assert_eq!(b.marks[0].drawing.place.anchor, [-124.5, 130.5]);
        assert_eq!(b.events[0].kind, "moved");
        windows[0].scan.protected.push([-135., 120., 20., 20.]);
        assert!(b.update(&windows, now));
        assert!(b.marks.is_empty());
        assert_eq!(b.events[1].kind, "dismissed");
        assert_eq!(
            b.add(drawing("point 75 50"), &windows, now, false).unwrap_err(),
            "draw_secure_field"
        );
    }

    #[test]
    fn paced_path_takes_equal_time_per_pixel() {
        let path = [[0., 0.], [20., 0.], [20., 80.]];
        assert_eq!(paced(&path, 0.5), [[0., 0.], [20., 0.], [20., 30.]]);
        assert_eq!(paced(&path, 1.), path);
    }

    #[test]
    fn memory_surface_has_real_premultiplied_pixels_and_masks_protected_decorations() {
        // No desktop, HWND, display capture or input. Paint into owned memory.
        let _graphics = Graphics::start().unwrap();
        let mut b = Board::default();
        let mut windows = [window()];
        windows[0].scan.protected.push([-110., 120., 80., 40.]);
        let w = &windows[0];
        let now = Instant::now();
        let mut pixels = vec![0u8; 380 * 180 * 4];
        b.add(drawing("line 22 125 365 125 width=12 red"), &windows, now, true)
            .unwrap();
        {
            let canvas = Canvas::new(&mut pixels, w).unwrap();
            canvas.mark(w, &mut b.marks[0], now, false, true).unwrap();
            canvas.companion([-104., 150.], 1., 1.).unwrap();
            canvas.finish().unwrap();
        }
        let at = |x: usize, y: usize| &pixels[(y * 380 + x) * 4..(y * 380 + x + 1) * 4];
        assert_eq!(at(100, 115), [58, 69, 255, 255], "red line at the mapped position");
        assert_eq!(at(100, 75), [0; 4]);
        for y in 30..70 {
            for x in 80..160 {
                assert_eq!(at(x, y), [0; 4], "unmasked at {x} {y}");
            }
        }
        assert!(
            pixels
                .chunks_exact(4)
                .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3])
        );
    }

    #[test]
    fn all_renderers_produce_visible_pixels_on_a_memory_surface() {
        let _graphics = Graphics::start().unwrap();
        let windows = [window()];
        let w = &windows[0];
        let now = Instant::now();
        for line in [
            "box 55 42 45 18",
            "highlight 45 42 45 20",
            "ellipse 35 40 45 20",
            "circle 60 55 18",
            "step 99 90 127 'Hello'",
            "point 95 66",
            "marker 85 39 22 1 10 3",
            "arrow 160 150 260 100",
            "pen 37 50 25 50",
            "stroke 18 19 24 54 60 19",
            "label 120 74 'Name'",
            "text 140 100 'Hello'",
            "card 35 88 'Check this'",
            "answer 'First\\nSecond'",
        ] {
            let mut b = Board::default();
            b.add(drawing(line), &windows, now, false).unwrap();
            let mut pixels = vec![0u8; 380 * 180 * 4];
            {
                let canvas = Canvas::new(&mut pixels, w).unwrap();
                canvas.mark(w, &mut b.marks[0], now, false, false).unwrap();
                canvas.finish().unwrap();
            }
            assert!(pixels.chunks_exact(4).any(|p| p[3] > 0), "blank rendering for {line}");
        }
    }

    #[test]
    fn movement_resize_occluded_clicks_and_window_close_clean_up_marks() {
        let mut b = Board::default();
        let now = Instant::now();
        let el = AxElement {
            role: "button".into(),
            title: Some("Submit".into()),
            ..Default::default()
        };
        let mut w1 = window();
        w1.id = 1;
        w1.scan.elements.push((el.clone(), [-150., 120., 60., 24.]));
        let w2 = Window {
            id: 2,
            rect: [220., 90., 300., 180.],
            clip: [220., 90., 300., 180.],
            scale: 1.,
            scan: Scan::default(),
        };

        // Add an element-anchored mark and a coordinate mark on window 1, plus one on window 2.
        let Command::Draw(spec) = parse("box #1 @el keep").unwrap() else {
            panic!()
        };
        b.add(
            Drawing {
                spec,
                place: Placement::rect([-150., 120., 60., 24.]),
                element: Some(el.clone()),
            },
            &[w1.clone(), w2.clone()],
            now,
            false,
        )
        .unwrap();
        b.add(
            drawing("box 300 100 20 20 @edge keep"),
            &[w1.clone(), w2.clone()],
            now,
            false,
        )
        .unwrap();
        let Command::Draw(w2_spec) = parse("point 0 0 @other keep").unwrap() else {
            panic!()
        };
        b.add(
            Drawing {
                spec: w2_spec,
                place: Placement::at([260., 130.]),
                element: None,
            },
            &[w1.clone(), w2.clone()],
            now,
            false,
        )
        .unwrap();
        b.preview = Some(("cmd1".into(), 1, [-120., 132.], now));

        // Clicking at w1's mark coordinates while an occluding window (id=99) is under the cursor
        // must NOT dismiss w1's marks.
        assert!(!b.click(99, [-150., 120.], false));
        assert!(!b.click(99, [-150., 120.], true));
        assert_eq!(b.marks.len(), 3);

        // Window 1 moves (+30, +20) and the element also scrolls +15 px vertically inside it.
        w1.rect[0] += 30.;
        w1.rect[1] += 20.;
        w1.clip = w1.rect;
        w1.scan.elements[0].1 = [-120., 155., 60., 24.];
        assert!(b.update(&[w1.clone(), w2.clone()], now));
        assert_eq!(b.marks[0].drawing.place.rect, [-120., 155., 60., 24.]);
        let ev = b.events.pop().unwrap();
        assert_eq!(ev.kind, "moved");
        assert!(ev.ids.contains(&"el".to_string()) && ev.ids.contains(&"edge".to_string()));

        // Shrink window 1 so @edge's anchor falls outside clip while @el stays inside.
        w1.rect[2] = 200.;
        w1.clip = w1.rect;
        assert!(b.update(&[w1.clone(), w2.clone()], now));
        assert_eq!(b.marks.len(), 2);
        let ev = b.events.pop().unwrap();
        assert_eq!(ev.kind, "dismissed");
        assert_eq!(ev.ids, vec!["edge".to_string()]);

        // Window 1 closes (absent from live windows): its remaining mark and preview are cleaned up,
        // while window 2's mark remains untouched.
        assert!(b.update(std::slice::from_ref(&w2), now));
        assert!(b.preview.is_none());
        assert_eq!(b.marks.len(), 1);
        assert_eq!(b.marks[0].window, 2);
        let ev = b.events.pop().unwrap();
        assert_eq!(ev.kind, "dismissed");
        assert_eq!(ev.ids, vec!["el".to_string()]);

        // Right-clicking window 2 clears its mark with user feedback.
        assert!(b.click(2, [260., 130.], true));
        assert!(b.marks.is_empty());
        let ev = b.events.pop().unwrap();
        assert_eq!(ev.kind, "cleared");
        assert_eq!(ev.by, "user");
        assert_eq!(ev.ids, vec!["other".to_string()]);
    }
}
