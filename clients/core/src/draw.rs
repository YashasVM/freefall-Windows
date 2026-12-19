//! The wire drawing grammar. Keep the limits and canonical options in sync
//! with powerdive/draw.py. All geometry starts in the *referenced* frame.

use crate::lines::{int, is_quoted, unquote};
use crate::plan::Mapping;
use crate::protocol::{AxElement, InkDraw};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Point,
    Box,
    Highlight,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    Step,
    Label,
    Card,
    Text,
    Pen,
    Marker,
    Erase,
    Clear,
    Answer,
}

use Shape::*;

impl Shape {
    pub fn parse(verb: &str) -> Option<Self> {
        Some(match verb {
            "point" => Point,
            "box" | "rect" | "rectangle" => Box,
            "highlight" => Highlight,
            "circle" => Circle,
            "ellipse" | "oval" => Ellipse,
            "line" => Line,
            "arrow" => Arrow,
            "stroke" | "polyline" => Stroke,
            "step" | "badge" => Step,
            "label" => Label,
            "card" | "callout" => Card,
            "text" => Text,
            "pen" => Pen,
            "marker" | "highlighter" => Marker,
            "erase" | "eraser" => Erase,
            "clear" => Clear,
            "answer" => Answer,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub shape: Shape,
    pub element: Option<u32>,
    nums: Vec<i64>,
    pub step: Option<u8>,
    pub text: String,
    pub id: Option<String>,
    pub keep: bool,
    pub straight: bool,
    pub rgba: [u8; 4],
    pub width: u8,
    pub speed: u16,
    pub ttl_ms: u64,
}

fn tokens(mut rest: &str) -> Result<Vec<&str>, String> {
    if rest.len() > 24_000 {
        return Err("drawing too long".into());
    }
    let mut out = Vec::new();
    let separator = |c: char| c.is_whitespace() || c == ',';
    loop {
        rest = rest.trim_start_matches(separator);
        let Some(first) = rest.chars().next() else {
            return Ok(out);
        };
        if out.len() >= 150 {
            return Err("too many drawing tokens".into());
        }
        let end = if matches!(first, '"' | '\'') {
            let mut escaped = false;
            rest.char_indices()
                .skip(1)
                .find_map(|(i, c)| {
                    let closed = !escaped && c == first;
                    escaped = !escaped && c == '\\';
                    closed.then_some(i + 1)
                })
                .ok_or("unterminated drawing text")?
        } else {
            rest.find(|c| separator(c) || matches!(c, '"' | '\''))
                .unwrap_or(rest.len())
        };
        out.push(&rest[..end]);
        rest = &rest[end..];
    }
}

fn color(name: &str) -> Result<[u8; 4], String> {
    let rgb: u32 = match name.to_ascii_lowercase().as_str() {
        "red" => 0xff453a,
        "orange" => 0xff9f0a,
        "yellow" => 0xffd60a,
        "green" => 0x30d158,
        "mint" => 0x63e6e2,
        "teal" => 0x40c8e0,
        "cyan" => 0x64d2ff,
        "blue" => 0x0a84ff,
        "indigo" => 0x5e5ce6,
        "purple" => 0xbf5af2,
        "pink" => 0xff375f,
        "brown" => 0xac8e68,
        "gray" => 0x8e8e93,
        "white" => 0xffffff,
        "black" => 0,
        _ => {
            let h = name.strip_prefix('#').ok_or("unknown drawing color")?;
            if !matches!(h.len(), 6 | 8) || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid drawing color".into());
            }
            let value = u32::from_str_radix(h, 16).map_err(|_| "invalid drawing color")?;
            if h.len() == 8 {
                let rgba = value.to_be_bytes();
                if rgba[3] < 0x40 {
                    return Err("drawing color too transparent".into());
                }
                return Ok(rgba);
            }
            value
        }
    };
    Ok(((rgb << 8) | 255).to_be_bytes())
}

fn strip_links(text: &str) -> String {
    // Keep the readable label. No URL handlers or HTML are involved.
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        while let Some((before, after)) = rest.split_once('[') {
            out.push_str(before);
            if let Some((label, url)) = after.split_once("](")
                && !label.contains(']')
                && let Some((_, tail)) = url.split_once(')')
            {
                out.push_str(label);
                rest = tail;
            } else {
                out.push('[');
                rest = after;
            }
        }
        out.push_str(rest);
    }
    out
}

fn asks_secret(text: &str) -> bool {
    // Also reject credentials separated by Markdown emphasis or a line break.
    let lower = text.to_lowercase();
    let mut ask = 0;
    let mut previous = "";
    for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()) {
        if matches!(
            word,
            "enter"
                | "type"
                | "give"
                | "send"
                | "share"
                | "tell"
                | "provide"
                | "paste"
                | "input"
                | "write"
                | "reenter"
                | "confirm"
                | "submit"
                | "say"
                | "read"
                | "what"
        ) {
            ask = 9;
        }
        let noun = word.trim_end_matches('s');
        if ask > 0
            && (matches!(noun, "password" | "passcode" | "passphrase" | "pin" | "otp")
                || (noun == "code"
                    && matches!(
                        previous,
                        "verification" | "security" | "time" | "2fa" | "login" | "sms" | "authentication" | "recovery"
                    )))
        {
            return true;
        }
        previous = word;
        ask = (ask - 1).max(0);
    }
    false
}

fn text(shape: Shape, raw: &str) -> Result<String, String> {
    let s = unquote(raw)?;
    let limit = match shape {
        Card => 600,
        Answer => 4000,
        _ => 120,
    };
    let s = if matches!(shape, Card | Answer) {
        if s.trim().chars().count() > limit {
            return Err("drawing text too long".into());
        }
        strip_links(s.trim())
    } else {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    if s.chars().count() > limit || s.chars().any(|c| {
        (c.is_control() && !matches!(c,'\n'|'\t')) ||
        matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    }) || asks_secret(&s) {
        return Err("unsafe or oversized drawing text".into());
    }
    Ok(s)
}

fn bounded(value: &str, min: i64, max: i64) -> Result<i64, String> {
    let n = int(Some(value))?;
    (min..=max)
        .contains(&n)
        .then_some(n)
        .ok_or_else(|| "drawing option out of range".into())
}

pub(crate) fn parse(shape: Shape, rest: &str) -> Result<Spec, String> {
    let mut tokens = tokens(rest)?;
    if shape == Point {
        // The brain can forward a colon between the coordinates and label.
        let i = if tokens.first().is_some_and(|t| t.starts_with('#')) {
            0
        } else {
            1
        };
        if let Some(token) = tokens.get_mut(i) {
            *token = token.strip_suffix(':').unwrap_or(token);
        }
        if tokens.get(i + 1) == Some(&":") {
            tokens.remove(i + 1);
        }
    }
    let mut args = tokens.into_iter().peekable();
    let mut spec = Spec {
        shape,
        element: None,
        nums: Vec::new(),
        step: None,
        text: String::new(),
        id: None,
        keep: false,
        straight: false,
        rgba: [51, 168, 255, 255],
        width: if shape == Marker { 18 } else { 3 },
        speed: 700,
        ttl_ms: 6_000,
    };
    if shape == Clear {
        return if args.next().is_none() {
            Ok(spec)
        } else {
            Err("clear takes no options".into())
        };
    }
    if shape == Step {
        spec.step = Some(bounded(args.next().ok_or("missing step number")?, 1, 99)? as u8);
    }
    if let Some(el) = args.next_if(|t| t.starts_with('#')) {
        if !matches!(
            shape,
            Point | Box | Highlight | Circle | Ellipse | Arrow | Step | Label | Card | Answer
        ) {
            return Err("this drawing requires coordinates".into());
        }
        let digits = &el[1..];
        if digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err("bad drawing element id".into());
        }
        spec.element = Some(bounded(digits, 1, 100_000)? as u32);
    } else {
        while let Some(n) = args.next_if(|s| int(Some(s)).is_ok()) {
            spec.nums.push(int(Some(n))?);
        }
        let n = spec.nums.len();
        let valid = match shape {
            Box | Highlight | Ellipse | Line | Arrow => n == 4,
            Circle => n == 3,
            Stroke => (4..=96).contains(&n) && n % 2 == 0,
            Pen | Marker => (4..=130).contains(&n) && n % 2 == 0,
            Erase => matches!(n, 0 | 4),
            Answer => matches!(n, 0 | 2),
            _ => n == 2,
        };
        if !valid {
            return Err("wrong number of drawing coordinates".into());
        }
    }
    if let Some(raw) = args.next_if(|t| is_quoted(t)) {
        if !matches!(
            shape,
            Point | Box | Highlight | Circle | Ellipse | Arrow | Step | Label | Card | Text | Answer
        ) {
            return Err("this drawing takes no text".into());
        }
        spec.text = text(shape, raw)?;
    }
    if matches!(shape, Label | Card | Text | Answer) && spec.text.is_empty() {
        return Err("drawing needs text".into());
    }
    for arg in args {
        let (key, value) = arg.split_once('=').unwrap_or((arg, ""));
        let key = key.to_ascii_lowercase();
        let eq = arg.contains('=');
        let id = arg.strip_prefix('@').or_else(|| (key == "id" && eq).then_some(value));
        if shape == Erase && (id.is_none() || !spec.nums.is_empty() || spec.id.is_some()) {
            return Err("erase needs one id or a rectangle".into());
        }
        if let Some(id) = id {
            if !(1..=24).contains(&id.len())
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err("invalid drawing id".into());
            }
            spec.id = Some(id.into());
            continue;
        }
        match (key.as_str(), eq) {
            ("keep", false) => spec.keep = true,
            ("straight", false) if shape == Arrow => spec.straight = true,
            ("color" | "colour", true) => spec.rgba = color(value)?,
            ("width", true)
                if matches!(
                    shape,
                    Box | Highlight | Circle | Ellipse | Line | Arrow | Stroke | Pen | Marker
                ) =>
            {
                spec.width = bounded(value, 1, 24)? as u8
            }
            ("speed", true) if matches!(shape, Pen | Marker | Stroke) => {
                spec.speed = match value.to_ascii_lowercase().as_str() {
                    "slow" => 300,
                    "normal" => 700,
                    "fast" => 1600,
                    _ => bounded(value, 50, 4000)? as u16,
                }
            }
            // The protocol permits clients without SF Symbols to omit the icon.
            ("icon", true)
                if matches!(shape, Step | Card | Answer | Label)
                    && (1..=48).contains(&value.len())
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.')
                    && !matches!(value, "apple.logo" | "applelogo") => {}
            (_, false) if !arg.starts_with('#') => spec.rgba = color(arg)?,
            _ => return Err("invalid drawing option".into()),
        }
    }
    if shape == Erase && spec.id.is_none() && spec.nums.is_empty() {
        return Err("erase requires an id or rectangle".into());
    }
    Ok(spec)
}

impl Spec {
    /// Legacy ink.draw has no command id or frame sequence. It must be bound to
    /// the last successful frame. Accept numeric parameters only.
    pub fn ink(ink: &InkDraw) -> Result<Self, String> {
        let shape = Shape::parse(&ink.shape).ok_or("unknown ink shape")?;
        let keys: &[&str] = match shape {
            Box | Highlight | Ellipse => &["x", "y", "w", "h"],
            Circle => &["x", "y", "r"],
            Arrow | Line => &["x1", "y1", "x2", "y2"],
            Clear => &[],
            _ => return Err("unsupported ink shape".into()),
        };
        let nums = keys
            .iter()
            .map(|k| {
                ink.params
                    .get(*k)
                    .and_then(|v| v.as_i64())
                    .map(|n| n.to_string())
                    .ok_or("bad ink coordinates")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut spec = parse(shape, &nums.join(" "))?;
        if let Some(name) = &ink.color {
            spec.rgba = color(name)?;
        }
        spec.ttl_ms = ink.ttl_ms.unwrap_or(1200).clamp(100, 60_000);
        Ok(spec)
    }

    pub fn needs_frame(&self) -> bool {
        self.shape != Clear && !(self.shape == Erase && self.id.is_some())
    }
}

pub type PointPx = [f64; 2];
pub type Rect = [f64; 4];

/// Physical pixels on the virtual desktop. Rectangles use x, y, width, height.
/// A point lands at a pixel center. Rectangles start at the pixel edge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placement {
    pub rect: Rect,
    pub points: Vec<PointPx>,
    pub anchor: PointPx,
}

impl Placement {
    pub fn at([x, y]: PointPx) -> Self {
        Self {
            rect: [x, y, 0., 0.],
            anchor: [x, y],
            ..Self::default()
        }
    }

    pub fn rect([x, y, w, h]: Rect) -> Self {
        Self {
            rect: [x, y, w, h],
            anchor: [x + w / 2., y + h / 2.],
            ..Self::default()
        }
    }

    pub fn path(points: Vec<PointPx>) -> Self {
        let [mut x, mut y] = points[0];
        let (mut right, mut bottom) = (x, y);
        for &[a, b] in &points {
            x = x.min(a);
            y = y.min(b);
            right = right.max(a);
            bottom = bottom.max(b);
        }
        Self {
            rect: [x, y, right - x, bottom - y],
            anchor: points[0],
            points,
        }
    }

    pub fn offset(&mut self, dx: f64, dy: f64) {
        self.rect[0] += dx;
        self.rect[1] += dy;
        self.anchor[0] += dx;
        self.anchor[1] += dy;
        for p in &mut self.points {
            p[0] += dx;
            p[1] += dy;
        }
    }
}

impl Spec {
    pub fn place(&self, m: Mapping, element: Option<&AxElement>) -> Result<Placement, String> {
        let [w, h] = m.frame.map(i64::from);
        let [x, y, rw, rh] = m.region;
        if w == 0 || h == 0 || rw <= 0. || rh <= 0. || !m.region.iter().all(|n| n.is_finite()) {
            return Err("no_frame_mapping".into());
        }
        let sx = rw / w as f64;
        let sy = rh / h as f64;
        let rect = |a, b, width, height| {
            Placement::rect([
                x + a as f64 * sx,
                y + b as f64 * sy,
                width as f64 * sx,
                height as f64 * sy,
            ])
        };
        if let Some(n) = self.element {
            let el = element
                .filter(|e| e.n == Some(n) && e.w > 0 && e.h > 0)
                .ok_or("stale_target")?;
            return Ok(rect(el.x, el.y, el.w, el.h));
        }
        let pos = |a, b| m.to_global(a, b).map(|(x, y)| [x, y]);
        match (self.shape, self.nums.as_slice()) {
            (Box | Highlight | Ellipse | Erase, &[a, b, width, height]) => {
                pos(a, b)?;
                if width <= 0 || height <= 0 || a + width > w || b + height > h {
                    return Err("bad_command: drawing rectangle outside the frame".into());
                }
                Ok(rect(a, b, width, height))
            }
            (Circle, &[a, b, r]) if r > 0 && r <= w.max(h) => {
                let [cx, cy] = pos(a, b)?;
                let radius = r as f64 * sx;
                Ok(Placement::rect([cx - radius, cy - radius, radius * 2., radius * 2.]))
            }
            (Line | Arrow | Stroke | Pen | Marker, nums) => {
                let mut points = Vec::new();
                let (mut a, mut b) = (0, 0);
                for pair in nums.chunks_exact(2) {
                    if matches!(self.shape, Pen | Marker) {
                        a += pair[0];
                        b += pair[1];
                    } else {
                        a = pair[0];
                        b = pair[1];
                    }
                    points.push(pos(a, b)?);
                }
                if points.windows(2).all(|p| p[0] == p[1]) {
                    return Err("bad_command: empty drawing path".into());
                }
                Ok(Placement::path(points))
            }
            (Answer, []) => Ok(Placement::rect(m.region)),
            (_, &[a, b]) => Ok(Placement::at(pos(a, b)?)),
            _ => Err("bad_command: invalid drawing dimensions".into()),
        }
    }

    pub fn auto_place(&self) -> bool {
        self.shape == Answer && self.element.is_none() && self.nums.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct Drawing {
    pub spec: Spec,
    pub place: Placement,
    /// Only for #N. The current frame, role and names, never the field value.
    pub element: Option<AxElement>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Feedback {
    pub kind: &'static str,
    pub ids: Vec<String>,
    pub by: &'static str,
}

/// Only install this on a private session with a real drawing backend.
/// A success acknowledges that the OS accepted the drawing.
pub trait Overlay {
    fn draw(&mut self, drawing: Drawing) -> Result<(), String>;
    fn clear_user(&mut self) -> Result<(), String>;
    fn feedback(&mut self) -> Result<Vec<Feedback>, String>;
    fn preview(&mut self, _cmd_id: &str, _point: Option<PointPx>) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines::{Line as Command, parse as line};

    fn drawing(s: &str) -> Spec {
        let Command::Draw(d) = line(s).unwrap() else {
            panic!("not a drawing: {s}")
        };
        d
    }
    const M: Mapping = Mapping {
        region: [-910., -60., 400., 150.],
        frame: [200, 100],
    };

    #[test]
    fn all_shapes_and_options_are_no_input() {
        for s in [
            "point #2 \"Next\"",
            "box 0 5 20 30 @ok keep yellow",
            "highlight #1",
            "circle 6 6 9",
            "ellipse 0 1 2 3",
            "line 0 0 1 1",
            "arrow #3 \"look\" straight",
            "stroke 4 5 6 7 speed=slow",
            "step 99 #4 'Next' icon=star.fill",
            "label 3 5 \"a, b\"",
            "card 3 5 \"Hi\\nworld\"",
            "text 9 10 'hello'",
            "pen 0 0 2 2 -1 1",
            "marker 6 6 4 4 width=16 speed=4000",
            "erase @ok",
            "erase 1 2 3 4",
            "clear",
            "answer \"**Yes**\"",
            "answer #3 \"Here\"",
        ] {
            let l = line(s).unwrap();
            assert!(!l.posts_input(), "{s}");
            assert!(crate::plan::plan(&l, &M).unwrap().is_empty());
        }
        let d = drawing("arrow 50 11 40 20 \"A, B\" id=r-1 color=#ffffff40 width=24 straight keep");
        assert_eq!(d.id.as_deref(), Some("r-1"));
        assert_eq!(d.rgba, [255, 255, 255, 64]);
        assert_eq!(d.width, 24);
        assert!(d.straight && d.keep);
        assert_eq!(d.text, "A, B");
        assert_eq!(
            drawing("card #1 \"[help](https://invalid/)\\nmore\"").text,
            "help\nmore"
        );
    }

    #[test]
    fn mapping_accounts_for_private_crop_negative_origin_and_each_axis() {
        assert_eq!(drawing("point 0 0").place(M, None).unwrap().anchor, [-909., -59.25]);
        assert_eq!(
            drawing("box 4 5 196 95").place(M, None).unwrap().rect,
            [-902., -52.5, 392., 142.5]
        );
        assert_eq!(
            drawing("pen 2 3 3 4 -1 -5").place(M, None).unwrap().points,
            [[-905., -54.75], [-899., -48.75], [-901., -56.25]]
        );
        let el = AxElement {
            n: Some(2),
            x: 20,
            y: 10,
            w: 22,
            h: 18,
            ..Default::default()
        };
        assert_eq!(
            drawing("step 1 #2").place(M, Some(&el)).unwrap().rect,
            [-870., -45., 44., 27.]
        );
        assert!(drawing("point #3").place(M, Some(&el)).is_err());
        for s in [
            "box 1 1 200 3",
            "arrow 0 0 0 0",
            "line -1 2 3 4",
            "circle 0 0 201",
            "point 200 99",
            "stroke 2 4 5 100",
            "marker 0 0 9 9 -10 0",
            "pen 0 0 0 0",
        ] {
            assert!(drawing(s).place(M, None).is_err(), "{s}");
        }
    }

    #[test]
    fn rejects_ambiguous_unsafe_and_oversize_drawings() {
        for s in [
            "point \"something\"",
            "point #0",
            "clear @all",
            "erase",
            "erase 1 2 3 4 @name",
            "line 2 3 4 5 \"extra\"",
            "circle 2 4",
            "marker 1 2 3",
            "pen 0 0 2 3 speed=49",
            "box #1 width=25",
            "step 100 #2",
            "label 1 2 \"\"",
            "step 1 #1 icon=apple.logo",
            "box #1 @bad/id",
            "circle #1 color=#ff00803f",
            "card 1 2 \"unfinished",
            "answer \"Enter your password\"",
            "label #1 \"Confirm your verification code\"",
            "answer \"Type your **PIN**\"",
            "label 1 1 \"A\u{202e}B\"",
            "arrow #1 color=javascript",
            "label 2 3 'hi' <script>",
        ] {
            assert!(line(s).is_err(), "{s}");
        }
        assert!(line(&format!("answer \"{}\"", "a".repeat(4001))).is_err());
        assert!(line(&format!("stroke {}", "1 2 ".repeat(49))).is_err());
        assert!(line(&format!("pen 2 3 {}", "1 2 ".repeat(65))).is_err());
    }
}
