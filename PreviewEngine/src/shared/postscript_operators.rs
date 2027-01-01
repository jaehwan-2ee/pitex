// Original Pitex PostScript operators, from the Adobe PLRM: the ones that ask about or set up the
// interpreter and its device, conversions, resources, and the less common show and path operators.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::fonts::{Character, Glyph};
use super::*;

/// Dictionaries of the interpreter's own, kept in systemdict.
pub(super) const RESOURCES: &str = ".resources";
pub(super) const INTERNAL: &str = ".internaldict";

/// Operators that set something a preview does not have (halftones, caches, job
/// parameters) or write to the terminal, and how many operands they take.
const IGNORED: &[(&str, usize)] = &[
    ("setscreen", 3), ("setcolorscreen", 12), ("sethalftone", 1),
    ("setblackgeneration", 1), ("setundercolorremoval", 1),
    ("setcolorrendering", 1), ("setoverprint", 1), ("setstrokeadjust", 1), ("setsmoothness", 1),
    ("setsystemparams", 1), ("setuserparams", 1), ("setcachelimit", 1), ("vmreclaim", 1),
    ("setvmthreshold", 1), ("setbbox", 4), ("setobjectformat", 1), ("ucache", 0), ("=", 1),
    ("==", 1), ("=only", 1), ("=print", 1), ("stack", 0), ("pstack", 0), ("handleerror", 0), ("echo", 1),
    ("printobject", 2), ("writeobject", 3),
];
/// Operators that set the page to a paper size (Ghostscript `gs_statd.ps`).
pub(super) const PAPERS: &[(&str, [f64; 2])] = &[
    ("11x17", [792., 1224.]),
    ("a0", [2384., 3370.]), ("a1", [1684., 2384.]), ("a2", [1191., 1684.]),
    ("a3", [842., 1191.]), ("a4", [595., 842.]), ("a4small", [595., 842.]),
    ("a5", [420., 595.]), ("a6", [297., 420.]), ("a7", [210., 297.]),
    ("a8", [148., 210.]), ("a9", [105., 148.]), ("a10", [73., 105.]),
    ("isob0", [2835., 4008.]), ("b0", [2835., 4008.]),
    ("isob1", [2004., 2835.]), ("b1", [2004., 2835.]),
    ("isob2", [1417., 2004.]), ("b2", [1417., 2004.]),
    ("isob3", [1001., 1417.]), ("b3", [1001., 1417.]),
    ("isob4", [709., 1001.]), ("b4", [709., 1001.]),
    ("isob5", [499., 709.]), ("b5", [499., 709.]),
    ("isob6", [354., 499.]), ("b6", [354., 499.]),
    ("jisb0", [2920., 4127.]), ("jisb1", [2064., 2920.]), ("jisb2", [1460., 2064.]),
    ("jisb3", [1032., 1460.]), ("jisb4", [729., 1032.]), ("jisb5", [516., 729.]),
    ("jisb6", [363., 516.]),
    ("c0", [2599., 3677.]), ("c1", [1837., 2599.]), ("c2", [1298., 1837.]),
    ("c3", [918., 1298.]), ("c4", [649., 918.]), ("c5", [459., 649.]),
    ("c6", [323., 459.]),
    ("archE", [2592., 3456.]), ("arche", [2592., 3456.]),
    ("archD", [1728., 2592.]), ("archd", [1728., 2592.]),
    ("archC", [1296., 1728.]), ("archc", [1296., 1728.]),
    ("archB", [864., 1296.]), ("archb", [864., 1296.]),
    ("archA", [648., 864.]), ("archa", [648., 864.]),
    ("flsa", [612., 936.]), ("flse", [612., 936.]),
    ("halfletter", [396., 612.]), ("pa4", [595., 792.]), ("hagaki", [283., 420.]),
    ("letter", [612., 792.]), ("lettersmall", [612., 792.]), ("note", [612., 792.]),
    ("legal", [612., 1008.]), ("ledger", [1224., 792.]), ("tabloid", [792., 1224.]),
    ("ANSI_A", [612., 792.]), ("ansi_a", [612., 792.]),
    ("ANSI_B", [792., 1224.]), ("ansi_b", [792., 1224.]),
    ("ANSI_C", [1224., 1585.]), ("ansi_c", [1224., 1585.]),
    ("ANSI_D", [1585., 2448.]), ("ansi_d", [1585., 2448.]),
    ("ANSI_E", [2448., 3168.]), ("ansi_e", [2448., 3168.]),
    ("ANSI_F", [2016., 2880.]), ("ansi_f", [2016., 2880.]),
];
/// Paper names whose `<paper>tray` procedures Ghostscript defines in `statusdict`.
pub(super) const STATUS_TRAYS: &[&str] = &[
    "11x17", "a3", "a4", "a5", "a6", "b4", "b5",
    "flsa", "flse", "halfletter", "ledger", "legal", "letter",
];
/// These, and the paper sizes, are procedures in Ghostscript, so `bind` leaves the names
/// for the program to define, before or behind the `bind`.
pub(super) const PROCEDURES: &[&str] = &["findfont", "findencoding", "=", "==", "stack", "pstack", "handleerror", "max", "min"];
/// Entries of errordict; programs look for them and replace them.
pub(super) const ERRORS: &str = "configurationerror dictfull dictstackoverflow dictstackunderflow \
    execstackoverflow handleerror interrupt invalidaccess invalidexit invalidfileaccess invalidfont \
    invalidrestore ioerror limitcheck nocurrentpoint rangecheck stackoverflow stackunderflow \
    syntaxerror timeout typecheck undefined undefinedfilename undefinedresource undefinedresult \
    unmatchedmark unregistered VMerror";
/// Keys of currentsystemparams and currentuserparams whose values are sizes.
const LIMITS: &str = "MaxDictStack MaxExecStack MaxOpStack MaxLocalVM MaxPatternItem MaxFormItem \
    MaxScreenItem MaxUPathItem MaxSuperScreen MaxFontItem MinFontCompress VMThreshold MaxFontCache \
    CurFontCache MaxPatternCache MaxFormCache MaxScreenStorage MaxUPathCache MaxDisplayList \
    CurDisplayList MaxSourceList MaxOutlineCache MaxDisplayAndSourceList PageCount VMReclaim";
const OPERATORS: &str = "currentscreen currentcolorscreen currenthalftone currenttransfer \
    currentcolortransfer currentblackgeneration currentundercolorremoval currentcolorrendering \
    findcolorrendering currentoverprint currentstrokeadjust currentsmoothness currentsystemparams \
    currentuserparams currentobjectformat currentcacheparams setcacheparams cachestatus vmstatus \
    cvn cvs cvrs search anchorsearch undef maxlength countexecstack execstack countdictstack \
    dictstack cleardictstack internaldict status flushfile eexec currenthsbcolor initgraphics \
    initmatrix gstate currentgstate setgstate clippath clipsave cliprestore reversepath uappend ufill ueofill ustroke \
    setcachedevice setcachedevice2 setcharwidth glyphshow xshow yshow xyshow kshow cshow rootfont \
    arcsin arccos max min execform file run write writestring writehexstring serialnumber \
    setucacheparams ucachestatus strokepath ustrokepath upath infill ineofill instroke inufill inueofill inustroke \
    settransfer setcolortransfer .setblendmode nulldevice composefont identmatrix pdfmark findencoding findresource defineresource undefineresource resourcestatus resourceforall";
pub(super) fn names() -> impl Iterator<Item = &'static str> {
    OPERATORS
        .split_whitespace()
        .chain(IGNORED.iter().map(|(name, _)| *name))
        .chain(PAPERS.iter().map(|(name, _)| *name))
}
/// The PostScript name that an error message begins with.
pub(super) fn error_name(error: &str) -> &str {
    error.split([':', ' ']).next().unwrap_or(error)
}
/// A number as Ghostscript prints it: whole, or with six significant digits. The
/// text of a real number shows that it is one.
fn number_text(value: &Value) -> Result<String, String> {
    // Without the sign of a negative zero.
    let n = value.number()? + 0.;
    if !value.is_real() {
        return Ok(format!("{n:.0}"));
    }
    let scientific = format!("{n:.5e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent = exponent.parse::<i32>().unwrap_or(0);
    let trim = |s: &str| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s.into() };
    Ok(if (-4..6).contains(&exponent) {
        let text = trim(&format!("{n:.*}", (5 - exponent) as usize));
        if text.contains('.') { text } else { text + ".0" }
    } else {
        format!("{}e{exponent:+03}", trim(digits))
    })
}
/// Does `name` match a resource template with `*` and `?`?
fn matches_template(template: &[u8], name: &[u8]) -> bool {
    // The last star and where its text ended so far: enough to go back to.
    let (mut t, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        match template.get(t) {
            Some(b'*') => {
                star = Some((t, n));
                t += 1;
            }
            Some(c) if *c == b'?' || *c == name[n] => {
                t += 1;
                n += 1;
            }
            _ => {
                let Some((at, end)) = star else { return false };
                star = Some((at, end + 1));
                t = at + 1;
                n = end + 1;
            }
        }
    }
    template[t..].iter().all(|c| *c == b'*')
}
fn reversed(path: &[Segment]) -> Vec<Segment> {
    let mut out = Vec::with_capacity(path.len());
    let end = |s: &Segment| match s {
        Segment::Move(x, y) | Segment::Line(x, y) => Some((*x, *y)),
        Segment::Curve(a) => Some((a[4], a[5])),
        Segment::Close => None,
    };
    let mut at = 0;
    while at < path.len() {
        let next = path[at + 1..]
            .iter()
            .position(|s| matches!(s, Segment::Move(..)))
            .map_or(path.len(), |n| at + 1 + n);
        let closed = matches!(path[next - 1], Segment::Close);
        let part = &path[at..if closed { next - 1 } else { next }];
        if let Some((x, y)) = part.last().and_then(end) {
            out.push(Segment::Move(x, y));
        }
        for pair in part.windows(2).rev() {
            let Some((x, y)) = end(&pair[0]) else { continue };
            out.push(match pair[1] {
                Segment::Curve(a) => Segment::Curve([a[2], a[3], a[0], a[1], x, y]),
                _ => Segment::Line(x, y),
            });
        }
        if closed {
            out.push(Segment::Close);
        }
        at = next;
    }
    out
}
pub(super) fn bounds(points: impl Iterator<Item = (f64, f64)>) -> [f64; 4] {
    points.fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, p| {
        [b[0].min(p.0), b[1].min(p.1), b[2].max(p.0), b[3].max(p.1)]
    })
}
pub(super) fn points(path: &[Segment]) -> impl Iterator<Item = (f64, f64)> + '_ {
    path.iter().flat_map(|s| match s {
        Segment::Move(x, y) | Segment::Line(x, y) => vec![(*x, *y)],
        Segment::Curve(a) => a.chunks(2).map(|p| (p[0], p[1])).collect(),
        Segment::Close => vec![],
    })
}
/// Segments that an operator may make of a path.
const MAX_SEGMENTS: usize = MAX_MEMORY / std::mem::size_of::<Segment>();
/// The path with its curves as lines.
pub(super) fn flattened(path: &[Segment]) -> Result<Vec<Segment>, String> {
    let curves = path.iter().filter(|s| matches!(s, Segment::Curve(_))).count();
    if path.len() + curves * 32 > MAX_SEGMENTS {
        return Err("limitcheck: path length".into());
    }
    let mut out = Vec::new();
    let (mut start, mut p) = ((0., 0.), (0., 0.));
    for s in path {
        match s {
            Segment::Move(x, y) => {
                start = (*x, *y);
                p = start;
                out.push(s.clone());
            }
            Segment::Line(x, y) => {
                p = (*x, *y);
                out.push(s.clone());
            }
            Segment::Curve(a) => {
                let from = p;
                for i in 1..=32 {
                    let t = i as f64 / 32.;
                    let u = 1. - t;
                    p = (
                        u * u * u * from.0 + 3. * u * u * t * a[0] + 3. * u * t * t * a[2] + t * t * t * a[4],
                        u * u * u * from.1 + 3. * u * u * t * a[1] + 3. * u * t * t * a[3] + t * t * t * a[5],
                    );
                    out.push(Segment::Line(p.0, p.1));
                }
            }
            Segment::Close => {
                p = start;
                out.push(Segment::Close);
            }
        }
    }
    Ok(out)
}
type Point = (f64, f64);
/// The subpaths that have a line, as corners, and whether each is closed.
fn polygons(path: &[Segment]) -> Result<Vec<(Vec<Point>, bool)>, String> {
    let mut out = Vec::new();
    let mut corners: Vec<Point> = Vec::new();
    for s in flattened(path)? {
        match s {
            Segment::Line(x, y) => corners.push((x, y)),
            Segment::Close if !corners.is_empty() => {
                // A line behind it starts where this subpath did.
                let next = vec![corners[0]];
                out.push((std::mem::replace(&mut corners, next), true));
            }
            Segment::Move(x, y) => {
                let done = std::mem::replace(&mut corners, vec![(x, y)]);
                out.push((done, false));
            }
            _ => {}
        }
    }
    out.push((corners, false));
    out.retain(|(corners, closed)| corners.len() > 1 || *closed);
    Ok(out)
}
/// The pieces of a line that the dashes leave. `room` is how many the path may still have.
fn dashed(corners: &[Point], dash: &[f64], phase: f64, room: &mut f64) -> Result<Vec<Vec<Point>>, String> {
    let length = |a: Point, b: Point| (b.0 - a.0).hypot(b.1 - a.1);
    let (all, period) = (corners.windows(2).map(|p| length(p[0], p[1])).sum::<f64>(), dash.iter().sum::<f64>());
    *room -= all / period * (dash.len() as f64);
    if !(*room > 0.) {
        return Err("limitcheck: number of dashes".into());
    }
    let (mut i, mut left) = (0, dash[0]);
    let mut skip = phase.rem_euclid(2. * period);
    while skip > 0. && skip >= left && i < 2 * dash.len() {
        skip -= left;
        i += 1;
        left = dash[i % dash.len()];
    }
    left -= skip;
    let (mut out, mut piece) = (Vec::new(), vec![corners[0]]);
    for pair in corners.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let (whole, mut at) = (length(a, b), 0.);
        while whole - at > left {
            at += left;
            let p = (a.0 + (b.0 - a.0) * at / whole, a.1 + (b.1 - a.1) * at / whole);
            piece.push(p);
            let done = std::mem::replace(&mut piece, vec![p]);
            if i % 2 == 0 {
                out.push(done);
            }
            i += 1;
            left = dash[i % dash.len()];
        }
        left -= whole - at;
        piece.push(b);
    }
    if i % 2 == 0 {
        out.push(piece);
    }
    Ok(out)
}
/// Is the point inside the filled path?
fn inside(area: &[(Vec<Point>, bool)], even: bool, (x, y): Point) -> bool {
    let mut winding = 0;
    for (corners, _) in area {
        for (i, a) in corners.iter().enumerate() {
            let b = corners[(i + 1) % corners.len()];
            if (a.1 <= y) != (b.1 <= y) && a.0 + (y - a.1) / (b.1 - a.1) * (b.0 - a.0) > x {
                winding += if a.1 <= y { 1 } else { -1 };
            }
        }
    }
    if even { winding % 2 != 0 } else { winding != 0 }
}
/// Numbers that a string holds in binary form (PLRM 3.14.5).
pub(super) fn encoded_numbers(data: &[u8]) -> Result<Vec<f64>, String> {
    let [149, form, a, b, data @ ..] = data else {
        return Err("typecheck: encoded number string".into());
    };
    let (little, form) = (*form >= 128, form % 128);
    let count = if little { u16::from_le_bytes([*a, *b]) } else { u16::from_be_bytes([*a, *b]) } as usize;
    let size = if (32..48).contains(&form) { 2 } else { 4 };
    let data = data.get(..count * size).filter(|_| form <= 49).ok_or("rangecheck: encoded number string")?;
    Ok(data
        .chunks(size)
        .map(|bytes| {
            let bits = bytes.iter().enumerate().fold(0u32, |n, (i, byte)| {
                n | (*byte as u32) << (8 * if little { i } else { size - 1 - i })
            });
            match form {
                0..=31 => bits as i32 as f64 / 2f64.powi(form as i32),
                32..=47 => bits as i16 as f64 / 2f64.powi(form as i32 - 32),
                _ => f32::from_bits(bits) as f64,
            }
        })
        .collect())
}
impl Interpreter {
    /// A filter that writes: what goes in goes nowhere, like all that a file takes.
    pub(super) fn encode_filter(&mut self) -> Result<(), String> {
        let name = self.pop()?.name()?;
        if !matches!(name.as_str(), "NullEncode" | "ASCIIHexEncode" | "ASCII85Encode" | "RunLengthEncode"
            | "LZWEncode" | "FlateEncode" | "CCITTFaxEncode" | "DCTEncode") {
            return Err(format!("undefined: filter {name}"));
        }
        if matches!(self.stack.last(), Some(Value::Dict(_))) {
            self.pop()?;
        }
        if name == "RunLengthEncode" {
            self.num()?;
        }
        let target = self.pop()?;
        if !matches!(target, Value::File(_)) {
            return Err(format!("undefined: filter {name} without a file"));
        }
        self.vm.write(&target)?;
        self.stack.push(Self::nowhere());
        Ok(())
    }
    /// A file to write to.
    fn nowhere() -> Value {
        let mut file: File = Rc::new(RefCell::new((vec![], 0))).into();
        file.access = Access::Unlimited;
        Value::File(file)
    }
    /// The matrix that ustroke, ustrokepath, inustroke and rectstroke take or leave.
    pub(super) fn matrix_operand(&mut self) -> Option<[f64; 6]> {
        let matrix = Self::matrix_value(self.stack.last()?).ok()?;
        self.stack.pop();
        Some(matrix)
    }
    /// Make this the current path.
    fn set_path(&mut self, path: Vec<Segment>) {
        self.vm.allocated += path.len() * std::mem::size_of::<Segment>();
        let start = path.iter().rfind(|s| matches!(s, Segment::Move(..)));
        self.graphics.start = start.and_then(|s| points(std::slice::from_ref(s)).next());
        self.graphics.point = match path.last() {
            Some(Segment::Close) => self.graphics.start,
            Some(last) => points(std::slice::from_ref(last)).last(),
            None => None,
        };
        self.graphics.path = path;
    }
    /// The outline of a stroked path: like Ghostscript's, a piece for each line and each
    /// corner. All turn the same way, so that they join when they are filled.
    fn stroked(&self, path: &[Segment]) -> Result<Vec<Segment>, String> {
        let g = &self.graphics;
        let (back, r) = (inverse(g.matrix)?, g.width / 2.);
        let mut out = Vec::new();
        let area = |corners: &[Point], out: &mut Vec<Segment>| {
            for (i, p) in corners.iter().enumerate() {
                let (x, y) = transform(g.matrix, p.0, p.1);
                out.push(if i == 0 { Segment::Move(x, y) } else { Segment::Line(x, y) });
            }
            out.push(Segment::Close);
        };
        let circle = |p: Point, out: &mut Vec<Segment>| {
            let at = |x: f64, y: f64| transform(g.matrix, p.0 + x * r, p.1 + y * r);
            let start = at(1., 0.);
            out.push(Segment::Move(start.0, start.1));
            let k = 0.552_284_75;
            for (c, s) in [(1., 0.), (0., 1.), (-1., 0.), (0., -1.)] {
                let (a, b, e) = (at(c - k * s, s + k * c), at(k * c - s, k * s + c), at(-s, c));
                out.push(Segment::Curve([a.0, a.1, b.0, b.1, e.0, e.1]));
            }
            out.push(Segment::Close);
        };
        let dash = g.dash.iter().sum::<f64>() > 0. && g.dash.iter().all(|d| *d >= 0.);
        let mut room = 1e6;
        for (corners, closed) in polygons(path)? {
            let mut corners = corners.into_iter().map(|p| transform(back, p.0, p.1)).collect::<Vec<_>>();
            if closed && dash {
                corners.push(corners[0]);
            }
            let lines = if dash { dashed(&corners, &g.dash, g.phase, &mut room)? } else { vec![corners] };
            let closed = closed && !dash;
            for mut line in lines {
                line.dedup();
                if closed && line.len() > 1 && line.first() == line.last() {
                    line.pop();
                }
                let ends = [line[0], line[line.len() - 1]];
                if line.len() == 1 {
                    if g.cap == 2 {
                        let (x, y) = ends[0];
                        area(&[(x - r, y - r), (x + r, y - r), (x + r, y + r), (x - r, y + r)], &mut out);
                    }
                } else {
                    let count = if closed { line.len() } else { line.len() - 1 };
                    let direction = |i: usize| {
                        let (a, b) = (line[i % line.len()], line[(i + 1) % line.len()]);
                        let length = (b.0 - a.0).hypot(b.1 - a.1);
                        ((b.0 - a.0) / length, (b.1 - a.1) / length)
                    };
                    for i in 0..count {
                        if out.len() > MAX_SEGMENTS {
                            return Err("limitcheck: outline of a stroke".into());
                        }
                        let (mut a, mut b) = (line[i], line[(i + 1) % line.len()]);
                        let (d, corner) = (direction(i), b);
                        if g.cap == 2 && !closed && i == 0 {
                            a = (a.0 - d.0 * r, a.1 - d.1 * r);
                        }
                        if g.cap == 2 && !closed && i + 1 == count {
                            b = (b.0 + d.0 * r, b.1 + d.1 * r);
                        }
                        let n = (-d.1 * r, d.0 * r);
                        area(&[(a.0 - n.0, a.1 - n.1), (b.0 - n.0, b.1 - n.1), (b.0 + n.0, b.1 + n.1), (a.0 + n.0, a.1 + n.1)], &mut out);
                        if !closed && i + 1 == count {
                            continue;
                        }
                        let e = direction(i + 1);
                        let (turn, along) = (d.0 * e.1 - d.1 * e.0, d.0 * e.0 + d.1 * e.1);
                        // The corners of a curve that was made of lines are all but flat.
                        let flat = along > 0.97;
                        if g.join == 1 && !flat {
                            circle(corner, &mut out);
                            continue;
                        }
                        // The gap is on the outer side of the turn.
                        let side = if turn > 0. { -1. } else { 1. };
                        let m = (-e.1 * r, e.0 * r);
                        let at = |x: f64, y: f64| (corner.0 + side * x, corner.1 + side * y);
                        let mut gap = vec![corner, at(n.0, n.1)];
                        // 1 / sin(angle / 2) of the corner is its miter length.
                        if flat || g.join == 0 && (2. / (1. + along)).sqrt() <= g.miter {
                            gap.push(at((n.0 + m.0) / (1. + along), (n.1 + m.1) / (1. + along)));
                        }
                        gap.push(at(m.0, m.1));
                        if side > 0. {
                            gap.reverse();
                        }
                        area(&gap, &mut out);
                    }
                }
                if g.cap == 1 && !closed || line.len() == 1 && g.cap == 1 {
                    circle(ends[0], &mut out);
                    circle(ends[1], &mut out);
                }
            }
        }
        Ok(out)
    }
    /// The path that a user path makes; the current one stays.
    fn user_path(&mut self, path: Value) -> Result<Vec<Segment>, String> {
        let prior = self.graphics.clone();
        self.graphics.path.clear();
        self.stack.push(path);
        let result = self.operator("uappend");
        let made = std::mem::replace(&mut self.graphics, prior).path;
        result.map(|()| made)
    }
    /// A user path of numbers and a string of operator codes (PLRM 4.6.2).
    fn append_encoded(&mut self, data: &Value, codes: &[u8]) -> Result<(), String> {
        const OPERATORS: [(&str, usize); 12] = [
            ("setbbox", 4), ("moveto", 2), ("rmoveto", 2), ("lineto", 2), ("rlineto", 2), ("curveto", 6),
            ("rcurveto", 6), ("arc", 5), ("arcn", 5), ("arct", 5), ("closepath", 0), ("ucache", 0),
        ];
        let data = color::numbers(data)?;
        let (mut rest, mut turns) = (&data[..], 1);
        for code in codes {
            if *code > 32 {
                turns = code - 32;
                continue;
            }
            let (name, count) = OPERATORS.get(*code as usize).ok_or("typecheck: user path")?;
            for _ in 0..std::mem::replace(&mut turns, 1) {
                self.tick()?;
                self.stack.extend(rest.get(..*count).ok_or("rangecheck: user path")?.iter().map(|n| Value::real(*n)));
                rest = &rest[*count..];
                self.operator(name)?;
            }
        }
        Ok(())
    }
    /// infill and its relatives: does the point, or the area of a user path, meet what
    /// the current path or another user path would paint?
    fn hits(&mut self, op: &str) -> Result<bool, String> {
        let (user, stroke) = (op.starts_with("inu"), op.ends_with("stroke"));
        let matrix = if user && stroke { self.matrix_operand() } else { None };
        let mut path = if user {
            let path = self.pop()?;
            self.user_path(path)?
        } else {
            self.graphics.path.clone()
        };
        if stroke {
            let outer = self.graphics.matrix;
            self.graphics.matrix = matrix.map_or(outer, |m| multiply(outer, m));
            let outline = self.stroked(&path);
            self.graphics.matrix = outer;
            path = outline?;
        }
        let (area, even) = (polygons(&path)?, op.contains("eo"));
        if self.stack.last().is_some_and(|v| v.number().is_ok()) {
            let [x, y] = self.pair()?;
            return Ok(inside(&area, even, transform(self.graphics.matrix, x, y)));
        }
        let aperture = self.pop()?;
        let aperture = polygons(&self.user_path(aperture)?)?;
        let side = |a: Point, b: Point, p: Point| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        for (corners, _) in &aperture {
            for (i, a) in corners.iter().enumerate() {
                self.check_time()?;
                let b = corners[(i + 1) % corners.len()];
                let crosses = |other: &Vec<Point>| {
                    other.iter().enumerate().any(|(i, c)| {
                        let d = other[(i + 1) % other.len()];
                        side(*a, b, *c) * side(*a, b, d) < 0. && side(*c, d, *a) * side(*c, d, b) < 0.
                    })
                };
                if inside(&area, even, *a) || area.iter().any(|(other, _)| crosses(other)) {
                    return Ok(true);
                }
            }
        }
        // The area may lie in the aperture as a whole.
        for (corners, _) in &area {
            self.check_time()?;
            if inside(&aperture, false, corners[0]) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn system_dict(&self, name: &str) -> Result<Dict, String> {
        match self.system.borrow().get(name) {
            Some(Value::Dict(dict)) => Ok(dict.clone()),
            _ => Err(format!("undefined: {name}")),
        }
    }
    /// `$error` after a program caught an error with `stopped`.
    pub(super) fn record_error(&self, error: &str) {
        let name = error_name(error);
        if name == "stop" {
            return;
        }
        if let Ok(dict) = self.system_dict("$error") {
            dict.borrow_mut().extend([
                ("newerror".to_string(), Value::Bool(true)),
                ("errorname".to_string(), Value::Name(name.into())),
            ]);
        }
    }
    /// The clip path, exact when one of the clips lies inside all others,
    /// else the box they have in common.
    fn clip_outline(&self) -> Vec<Segment> {
        let page = self.page.corners;
        let mut common = bounds(page.iter().copied());
        let mut inner = None;
        for (path, _) in &self.graphics.clips {
            let b = bounds(points(path));
            let inside = (0..2).all(|i| b[i] >= common[i] - 1e-6 && b[i + 2] <= common[i + 2] + 1e-6);
            inner = if inside { Some(path) } else { None };
            for i in 0..2 {
                common[i] = common[i].max(b[i]);
                common[i + 2] = common[i + 2].min(b[i + 2]);
            }
        }
        if let Some(path) = inner.filter(|path| !path.is_empty()) {
            return path.clone();
        }
        // Ghostscript has a point in a corner of the page for an empty clip.
        if common[0] > common[2] || common[1] > common[3] {
            return vec![Segment::Move(page[3].0, page[3].1)];
        }
        let corners = if self.graphics.clips.is_empty() {
            page
        } else {
            [(common[0], common[1]), (common[2], common[1]), (common[2], common[3]), (common[0], common[3])]
        };
        let mut path = vec![Segment::Move(corners[0].0, corners[0].1)];
        path.extend(corners[1..].iter().map(|p| Segment::Line(p.0, p.1)));
        path.push(Segment::Close);
        path
    }
    /// A resource category as a dictionary; unknown categories are empty.
    pub(super) fn resource(&self, category: &str, key: &str) -> Result<Option<Value>, String> {
        Ok(match category {
            "Font" => self.system_dict("FontDirectory")?.borrow().get(key).cloned(),
            "Encoding" if matches!(key, "StandardEncoding" | "ISOLatin1Encoding") => self.system.borrow().get(key).cloned(),
            // What new categories are made from.
            "Category" if key == "Generic" => Some(Value::Dict(Default::default())),
            // The name that findcolorrendering gives.
            "ColorRendering" if key == "DefaultColorRendering" => Some(Value::Dict(Default::default())),
            "Filter" if images::is_supported_filter(key) => Some(Value::Name(key.into())),
            "FontType" if matches!(key.trim_start_matches(OTHER_KEY), "0" | "1" | "2" | "3" | "9" | "10" | "11" | "42") => Some(Value::from_key(key)),
            "ColorSpaceFamily"
                if matches!(key, "DeviceGray" | "DeviceRGB" | "DeviceCMYK" | "CIEBasedA" | "CIEBasedABC"
                    | "CIEBasedDEF" | "CIEBasedDEFG" | "Indexed" | "Separation" | "DeviceN" | "Pattern") =>
            {
                Some(Value::Name(key.into()))
            }
            _ => match self.system_dict(RESOURCES)?.borrow().get(category) {
                Some(Value::Dict(entries)) => entries.borrow().get(key).cloned(),
                _ => None,
            }
            .or_else(|| if category == "CMap" { composite::identity_cmap(key) } else { None }),
        })
    }
    fn code_string(&mut self) -> Result<Vec<u8>, String> {
        let Value::String(s) = self.pop()? else {
            return Err("typecheck: expected string".into());
        };
        s.read()?;
        let bytes = s.borrow().to_vec();
        Ok(bytes)
    }
    /// The string operand of cvs and cvrs, with the text in its first part.
    fn fill_string(&mut self, target: Value, text: &[u8]) -> Result<(), String> {
        let Value::String(target) = target else {
            return Err("typecheck: expected string".into());
        };
        target.write()?;
        let part = target.interval(0, text.len()).map_err(|_| "rangecheck: string is too short")?;
        part.borrow_mut().copy_from_slice(text);
        self.stack.push(Value::String(part));
        Ok(())
    }
    pub(super) fn other_operator(&mut self, op: &str) -> Result<(), String> {
        if let Some((_, operands)) = IGNORED.iter().find(|(name, _)| *name == op) {
            for _ in 0..*operands {
                self.pop()?;
            }
            return Ok(());
        }
        if let Some((_, size)) = PAPERS.iter().find(|(name, _)| *name == op) {
            let size = Value::Array(size.map(Value::Number).to_vec().into());
            let request = Entries::from_iter([("PageSize".into(), size)]);
            self.stack.push(Value::Dict(Rc::new(RefCell::new(request))));
            // By name: programs replace setpagedevice to keep their page.
            return self.execute(Value::Word("setpagedevice".into()));
        }
        let procedure = |source: &[u8]| -> Result<Value, String> {
            Ok(Value::Proc(Reader { bytes: source, pos: 0, one: false }.values(None)?.into()))
        };
        match op {
            "currentscreen" | "currentcolorscreen" => {
                for _ in 0..if op == "currentscreen" { 1 } else { 4 } {
                    let spot = procedure(b"dup mul exch dup mul add 1 exch sub")?;
                    self.stack.extend([Value::Number(60.), Value::Number(45.), spot]);
                }
            }
            "currenthalftone" => {
                let spot = procedure(b"dup mul exch dup mul add 1 exch sub")?;
                self.stack.push(Value::Dict(Rc::new(RefCell::new(Entries::from_iter([
                    ("HalftoneType".into(), Value::Number(1.)),
                    ("Frequency".into(), Value::Number(60.)),
                    ("Angle".into(), Value::Number(45.)),
                    ("SpotFunction".into(), spot),
                ])))));
            }
            "currentblackgeneration" | "currentundercolorremoval" => self.stack.push(procedure(b"")?),
            "settransfer" => {
                let procedure = self.pop()?;
                self.set_transfer(vec![procedure])?;
            }
            "setcolortransfer" => {
                let at = self.stack.len().checked_sub(4).ok_or("stackunderflow")?;
                let procedures = self.stack.split_off(at);
                self.set_transfer(procedures)?;
            }
            "currenttransfer" | "currentcolortransfer" => {
                let count = if op == "currenttransfer" { 1 } else { 4 };
                let none = procedure(b"")?;
                let known = self.graphics.transfer.iter().cycle().take(4).skip(4 - count);
                self.stack.extend(known.cloned());
                if self.graphics.transfer.is_empty() {
                    self.stack.extend(vec![none; count]);
                }
            }
            ".setblendmode" => {
                let mode = self.pop()?.name()?;
                self.graphics.states[1] = match mode.as_str() {
                    "Normal" | "Compatible" => String::new(),
                    "Multiply" | "Screen" | "Overlay" | "Darken" | "Lighten" | "ColorDodge" | "ColorBurn" | "HardLight"
                    | "SoftLight" | "Difference" | "Exclusion" | "Hue" | "Saturation" | "Color" | "Luminosity" => {
                        self.state(&format!("/BM /{mode}"), vec![])
                    }
                    _ => return Err("rangecheck: blend mode".into()),
                };
            }
            "currentcolorrendering" => self.stack.push(Value::Dict(Rc::new(RefCell::new(Entries::from_iter([(
                "ColorRenderingType".into(),
                Value::Number(1.),
            )]))))),
            "findcolorrendering" => {
                self.pop()?.name()?;
                self.stack.extend([Value::Name("DefaultColorRendering".into()), Value::Bool(false)]);
            }
            "currentoverprint" | "currentstrokeadjust" => self.stack.push(Value::Bool(false)),
            "currentsmoothness" => self.pushnum(0.02)?,
            "currentobjectformat" => self.pushnum(0.)?,
            "currentsystemparams" | "currentuserparams" => {
                let mut entries = Entries::from_iter([
                    ("AccurateScreens".to_string(), Value::Bool(false)),
                    ("IdiomRecognition".into(), Value::Bool(false)),
                    ("ByteOrder".into(), Value::Bool(true)),
                    ("RealFormat".into(), Value::String(b"IEEE".to_vec().into())),
                    ("JobName".into(), Value::String(vec![].into())),
                ]);
                entries.extend(LIMITS.split_whitespace().map(|key| (key.into(), Value::Number(1_000_000.))));
                self.stack.push(Value::Dict(Rc::new(RefCell::new(entries))));
            }
            "currentcacheparams" => {
                self.stack.push(Value::Mark);
                self.stack.extend([1_000_000., 100., 100_000.].map(Value::Number));
            }
            "ucachestatus" => {
                self.stack.push(Value::Mark);
                self.stack.extend([0., 1_000_000., 0., 1000., 5000.].map(Value::Number));
            }
            "serialnumber" => self.pushnum(42.)?,
            "setcacheparams" | "setucacheparams" | "pdfmark" => self.operator("cleartomark")?,
            "cachestatus" => self.stack.extend([0., 1_000_000., 0., 100., 0., 1000., 100_000.].map(Value::Number)),
            "vmstatus" => self.stack.extend([self.vm.saves() as f64, 0., MAX_MEMORY as f64].map(Value::Number)),
            "cvn" => {
                let executable = matches!(self.stack.last(), Some(Value::String(Sequence { executable: true, .. })));
                let name = String::from_utf8_lossy(&self.code_string()?).as_ref().into();
                self.stack.push(if executable { Value::Word(name) } else { Value::Name(name) });
            }
            "cvs" => {
                let target = self.pop()?;
                let text = match self.pop()? {
                    n @ (Value::Number(_) | Value::Real(_)) => number_text(&n)?.into_bytes(),
                    Value::Bool(b) => b.to_string().into_bytes(),
                    Value::String(s) => {
                        s.read()?;
                        let bytes = s.borrow().to_vec();
                        bytes
                    }
                    Value::Name(n) | Value::Word(n) => n.as_bytes().to_vec(),
                    Value::Op(n) => n.into(),
                    _ => b"--nostringval--".to_vec(),
                };
                self.fill_string(target, &text)?;
            }
            "cvrs" => {
                let target = self.pop()?;
                let radix = self.num()?;
                let value = self.pop()?;
                let n = value.number()?;
                if !(2. ..=36.).contains(&radix) {
                    return Err("rangecheck: radix".into());
                }
                let text = if radix == 10. {
                    number_text(&value)?
                } else {
                    // Negative numbers show their 32 bits, as in the PLRM.
                    let mut rest = if n < 0. { n as i32 as u32 as u64 } else { n as u64 };
                    let mut digits = Vec::new();
                    loop {
                        let digit = char::from_digit((rest % radix as u64) as u32, radix as u32);
                        digits.push(digit.unwrap_or('0').to_ascii_uppercase());
                        rest /= radix as u64;
                        if rest == 0 { break; }
                    }
                    digits.iter().rev().collect()
                };
                self.fill_string(target, text.as_bytes())?;
            }
            "search" | "anchorsearch" => {
                let seek = self.code_string()?;
                let Value::String(text) = self.pop()? else {
                    return Err("typecheck: search".into());
                };
                text.read()?;
                let at = if op == "anchorsearch" {
                    text.borrow().starts_with(&seek).then_some(0)
                } else if seek.is_empty() {
                    Some(0)
                } else {
                    let mut at = None;
                    for (i, window) in text.borrow().windows(seek.len()).enumerate() {
                        if window == seek {
                            at = Some(i);
                            break;
                        }
                        // Two long strings alike would compare for minutes.
                        if i % 1024 == 1023 {
                            self.check_time()?;
                        }
                    }
                    at
                };
                if let Some(at) = at {
                    let behind = at + seek.len();
                    let length = text.borrow().len();
                    self.stack.push(Value::String(text.interval(behind, length - behind)?));
                    self.stack.push(Value::String(text.interval(at, seek.len())?));
                    if op == "search" {
                        self.stack.push(Value::String(text.interval(0, at)?));
                    }
                    self.stack.push(Value::Bool(true));
                } else {
                    self.stack.extend([Value::String(text), Value::Bool(false)]);
                }
            }
            "undef" => {
                let key = self.pop()?.key()?;
                let dict = self.pop()?;
                self.vm.write(&dict)?;
                self.vm.touch(&dict);
                let Value::Dict(dict) = dict else {
                    return Err("typecheck: undef".into());
                };
                dict.borrow_mut().remove(&*key);
            }
            // Dictionaries grow as needed, as in every Level 2 interpreter.
            "maxlength" => {
                let Value::Dict(dict) = self.pop()? else {
                    return Err("typecheck: maxlength".into());
                };
                let length = dict.borrow().len();
                self.pushnum((length + 10) as f64)?;
            }
            "countexecstack" => self.pushnum(self.executing.len() as f64)?,
            "countdictstack" => self.pushnum(self.dicts.len() as f64)?,
            "execstack" | "dictstack" => {
                let array = self.array()?;
                let values: Vec<Value> = if op == "execstack" {
                    self.executing.iter().cloned().map(Value::Proc).collect()
                } else {
                    self.dicts.iter().cloned().map(Value::Dict).collect()
                };
                array.write()?;
                let part = array.interval(0, values.len()).map_err(|_| "rangecheck: array is too short")?;
                part.borrow_mut().clone_from_slice(&values);
                self.stack.push(Value::Array(part));
            }
            "cleardictstack" => self.dicts.truncate(3),
            "internaldict" => {
                if self.num()? != 1183615869. {
                    return Err("invalidaccess: internaldict".into());
                }
                let dict = self.system_dict(INTERNAL)?;
                self.stack.push(Value::Dict(dict));
            }
            "status" => {
                // No file but the program itself exists here.
                let open = match self.pop()? {
                    Value::File(file) => {
                        let file = file.borrow();
                        file.1 < file.0.len() || file.0.is_empty()
                    }
                    Value::String(_) => false,
                    _ => return Err("typecheck: status".into()),
                };
                self.stack.push(Value::Bool(open));
            }
            // As for the Ghostscript that TeX starts, there are no files, neither those of
            // the user nor those of the TeX installation, only the three streams.
            "file" => {
                let access = self.code_string()?;
                let name = self.code_string()?;
                let file = match (&name[..], access.first()) {
                    (b"%stdout" | b"%stderr", Some(b'w')) => Self::nowhere(),
                    // epstopdf gives the figure to Ghostscript on this stream.
                    (b"%stdin", Some(b'r')) => Value::File(self.current_file.clone().ok_or("invalidfileaccess: %stdin")?),
                    _ => return Err(format!("invalidfileaccess: {}", String::from_utf8_lossy(&name))),
                };
                self.stack.push(file);
            }
            "run" => {
                let name = self.code_string()?;
                return Err(format!("invalidfileaccess: {}", String::from_utf8_lossy(&name)));
            }
            "write" | "writestring" | "writehexstring" => {
                if op == "write" {
                    self.num()?;
                } else {
                    self.code_string()?;
                }
                let file = self.pop()?;
                if !matches!(file, Value::File(_)) {
                    return Err(format!("typecheck: {op}"));
                }
                self.vm.write(&file)?;
            }
            "flushfile" => {
                let Value::File(file) = self.pop()? else {
                    return Err("typecheck: flushfile".into());
                };
                self.materialize_file(&file)?;
                let mut file = file.borrow_mut();
                file.1 = file.0.len();
            }
            "eexec" => self.eexec()?,
            "currenthsbcolor" => {
                let rgb = self.current_color_rgb()?;
                let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
                let (max, min) = (r.max(g).max(b), r.min(g).min(b));
                let range = max - min;
                let hue = if range == 0. {
                    0.
                } else if max == r {
                    ((g - b) / range).rem_euclid(6.)
                } else if max == g {
                    (b - r) / range + 2.
                } else {
                    (r - g) / range + 4.
                };
                self.pushnum(hue / 6.)?;
                self.pushnum(if max == 0. { 0. } else { range / max })?;
                self.pushnum(max)?;
            }
            "identmatrix" => {
                let array = self.array()?;
                self.set_array_matrix(&array, [1., 0., 0., 1., 0., 0.])?;
                self.stack.push(Value::Array(array));
            }
            "execform" => {
                let Value::Dict(form) = self.pop()? else {
                    return Err("typecheck: execform".into());
                };
                let get = |key: &str| form.borrow().get(key).cloned().ok_or_else(|| format!("undefined: form {key}"));
                let (matrix, bbox) = (Self::matrix_value(&get("Matrix")?)?, color::numbers(&get("BBox")?)?);
                let (procedure, dicts) = (get("PaintProc")?, self.dicts.len());
                let [l, b, r, t] = bbox[..] else {
                    return Err("rangecheck: form BBox".into());
                };
                let (saved, prior) = (self.saved.len(), self.graphics.clone());
                self.graphics.matrix = multiply(prior.matrix, matrix);
                self.stack.extend([l, b, r - l, t - b].map(Value::Number));
                self.operator("rectclip")?;
                self.stack.push(Value::Dict(form.clone()));
                let result = self.holding(prior.weight(), |s| s.execute(procedure));
                self.graphics = prior;
                self.saved.truncate(saved);
                self.dicts.truncate(dicts);
                result?;
            }
            "nulldevice" => {
                self.graphics.null = true;
                self.graphics.matrix = [1., 0., 0., 1., 0., 0.];
            }
            "initmatrix" => self.graphics.matrix = self.page.matrix,
            "initgraphics" => {
                self.graphics = Graphics {
                    matrix: self.page.matrix,
                    clips: self.page.clips.clone(),
                    font: self.graphics.font.take(),
                    transfer: std::mem::take(&mut self.graphics.transfer),
                    states: [std::mem::take(&mut self.graphics.states[0]), String::new()],
                    page_size: self.graphics.page_size,
                    orientation: self.graphics.orientation,
                    ..Graphics::default()
                };
            }
            "gstate" => self.stack.push(Value::State(Rc::new(RefCell::new(self.graphics.clone())))),
            "currentgstate" | "setgstate" => {
                let Value::State(state) = self.pop()? else {
                    return Err(format!("typecheck: {op}"));
                };
                if op == "setgstate" {
                    self.graphics = state.borrow().clone();
                } else {
                    self.vm.allocated += self.graphics.weight();
                    *state.borrow_mut() = self.graphics.clone();
                    self.stack.push(Value::State(state));
                }
            }
            "clippath" => {
                self.graphics.path = self.clip_outline();
                self.graphics.start = points(&self.graphics.path).next();
                self.graphics.point = self.graphics.start;
            }
            "clipsave" => {
                self.vm.allocated += self.graphics.weight();
                self.graphics.clip_stack.push(self.graphics.clips.clone());
            }
            "cliprestore" => {
                if let Some(clips) = self.graphics.clip_stack.pop() {
                    self.graphics.clips = clips;
                }
            }
            "reversepath" => {
                let path = reversed(&self.graphics.path);
                self.set_path(path);
            }
            "strokepath" => {
                let outline = self.stroked(&self.graphics.path)?;
                self.set_path(outline);
            }
            "ustrokepath" => {
                let (matrix, path) = (self.matrix_operand(), self.pop()?);
                self.operator("newpath")?;
                self.stack.push(path);
                self.operator("uappend")?;
                let outer = self.graphics.matrix;
                self.graphics.matrix = matrix.map_or(outer, |m| multiply(outer, m));
                let result = self.operator("strokepath");
                self.graphics.matrix = outer;
                result?;
            }
            "upath" => {
                let cache = self.pop()?.boolean()?;
                let back = inverse(self.graphics.matrix)?;
                let word = |name: &str| Value::Word(name.into());
                let path = &self.graphics.path;
                let mut bbox = bounds(points(path).map(|p| transform(back, p.0, p.1)));
                if path.is_empty() {
                    bbox = [0.; 4];
                }
                let mut out = if cache { vec![word("ucache")] } else { vec![] };
                out.extend(bbox.map(Value::real));
                out.push(word("setbbox"));
                for s in path {
                    for p in points(std::slice::from_ref(s)) {
                        let p = transform(back, p.0, p.1);
                        out.extend([Value::real(p.0), Value::real(p.1)]);
                    }
                    out.push(word(match s {
                        Segment::Move(..) => "moveto",
                        Segment::Line(..) => "lineto",
                        Segment::Curve(_) => "curveto",
                        Segment::Close => "closepath",
                    }));
                }
                self.stack.push(Value::Proc(out.into()));
            }
            "infill" | "ineofill" | "instroke" | "inufill" | "inueofill" | "inustroke" => {
                let hit = self.hits(op)?;
                self.stack.push(Value::Bool(hit));
            }
            "uappend" => {
                let path = self.pop()?;
                let encoded = match &path {
                    Value::Array(a) | Value::Proc(a) => match &a.borrow()[..] {
                        [data @ (Value::Array(_) | Value::Proc(_) | Value::String(_)), Value::String(codes)] => {
                            codes.read()?;
                            Some((data.clone(), codes.borrow().to_vec()))
                        }
                        _ => None,
                    },
                    _ => return Err("typecheck: user path".into()),
                };
                if let Some((data, codes)) = encoded {
                    return self.append_encoded(&data, &codes);
                }
                self.stack.push(path);
                self.operator("cvx")?;
                self.dicts.push(self.system.clone());
                let result = self.operator("exec");
                self.dicts.pop();
                result?;
            }
            "ufill" | "ueofill" | "ustroke" => {
                let matrix = if op == "ustroke" { self.matrix_operand() } else { None };
                let path = self.pop()?;
                self.operator("gsave")?;
                self.operator("newpath")?;
                self.stack.push(path);
                let result = self.operator("uappend").and_then(|()| {
                    self.graphics.matrix = matrix.map_or(self.graphics.matrix, |m| multiply(self.graphics.matrix, m));
                    self.operator(&op[1..])
                });
                self.operator("grestore")?;
                result?;
            }
            "setcachedevice" | "setcachedevice2" | "setcharwidth" => {
                let operands = match op {
                    "setcharwidth" => 2,
                    "setcachedevice" => 6,
                    _ => 10,
                };
                let a = self.nums(operands)?;
                self.glyph_width = (a[0], a[1]);
            }
            "glyphshow" => {
                let glyph = match self.pop()? {
                    Value::Number(cid) | Value::Real(cid) => Glyph::Cid(cid as u32),
                    name => Glyph::Name(name.name()?),
                };
                let font = self.graphics.font.clone().ok_or("invalidfont: no currentfont")?;
                let character = Character { font, parent: [1., 0., 0., 1., 0., 0.], glyph, code: 0, vertical: false };
                self.text(&[character], false, &|_, width| width)?;
            }
            "xshow" | "yshow" | "xyshow" => {
                let steps = self.pop()?;
                let codes = self.code_string()?;
                let steps = color::numbers(&steps)?;
                let each = if op == "xyshow" { 2 } else { 1 };
                let characters = self.characters(&codes)?;
                if steps.len() < characters.len() * each {
                    return Err(format!("rangecheck: {op}"));
                }
                self.text(&characters, false, &|i, _| match op {
                    "xshow" => (steps[i], 0.),
                    "yshow" => (0., steps[i]),
                    _ => (steps[2 * i], steps[2 * i + 1]),
                })?;
            }
            "kshow" => {
                let codes = self.code_string()?;
                let procedure = self.pop()?;
                for (i, code) in codes.iter().enumerate() {
                    let character = self.characters(&[*code])?;
                    self.text(&character, false, &|_, width| width)?;
                    if let Some(next) = codes.get(i + 1) {
                        self.stack.extend([Value::Number(*code as f64), Value::Number(*next as f64)]);
                        self.execute(procedure.clone())?;
                        if std::mem::take(&mut self.exit) { break; }
                    }
                }
            }
            "cshow" => {
                let codes = self.code_string()?;
                let procedure = self.pop()?;
                let characters = self.characters(&codes)?;
                let root = self.graphics.font.clone();
                for (character, width) in characters.iter().zip(self.widths(&characters)?) {
                    let code = match character.glyph {
                        Glyph::Cid(cid) => cid,
                        _ => character.code & 255,
                    };
                    self.stack.extend([code as f64, width.0, width.1].map(Value::Number));
                    let outer = self.root_font.clone();
                    if !root.as_ref().is_some_and(|root| Rc::ptr_eq(root, &character.font)) {
                        // The program may show the character with this font as it is.
                        self.stack.extend([Value::Dict(character.font.clone()), Value::Array(character.parent.map(Value::Number).to_vec().into())]);
                        self.operator("makefont")?;
                        self.operator("setfont")?;
                        self.root_font.clone_from(&root);
                    }
                    let result = self.execute(procedure.clone());
                    if self.root_font.is_some() {
                        self.graphics.font.clone_from(&root);
                        self.root_font = outer;
                    }
                    result?;
                    if std::mem::take(&mut self.exit) { break; }
                }
            }
            "rootfont" => match self.root_font.clone() {
                Some(font) => self.stack.push(Value::Dict(font)),
                None => self.operator("currentfont")?,
            },
            "findencoding" => {
                self.stack.push(Value::Name("Encoding".into()));
                self.operator("findresource")?;
            }
            "findresource" => {
                let category = self.pop()?.name()?;
                if category == "Font" {
                    return self.operator("findfont");
                }
                let key = self.pop()?.key()?;
                let value = self.resource(&category, &key)?;
                self.stack.push(value.ok_or_else(|| format!("undefinedresource: {key} in {category}"))?);
            }
            "defineresource" => {
                let category = self.pop()?.name()?;
                if category == "Font" {
                    return self.operator("definefont");
                }
                let value = self.pop()?;
                let key = self.pop()?.key()?;
                if let ("CIDFont", Value::Dict(font)) = (&*category, &value) {
                    self.complete_cid_font(font)?;
                }
                let resources = self.system_dict(RESOURCES)?;
                let entries = resources
                    .borrow_mut()
                    .entry(category)
                    .or_insert_with(|| Value::Dict(Default::default()))
                    .clone();
                self.vm.store(&entries, &value)?;
                if let Value::Dict(entries) = entries {
                    entries.borrow_mut().insert(key.to_string(), value.clone());
                }
                self.stack.push(value);
            }
            "undefineresource" => {
                let category = self.pop()?.name()?;
                if category == "Font" {
                    return self.operator("undefinefont");
                }
                let key = self.pop()?.key()?;
                // A program can make the categories contain themselves: no borrow lasts.
                let entries = self.system_dict(RESOURCES)?.borrow().get(&category).cloned();
                if let Some(Value::Dict(entries)) = entries {
                    self.vm.touch(&Value::Dict(entries.clone()));
                    entries.borrow_mut().remove(&*key);
                }
            }
            "resourcestatus" => {
                let category = self.pop()?.name()?;
                let key = self.pop()?.key()?;
                let found = self.resource(&category, &key)?.is_some()
                    || category == "Font" && self.load_font_by_name(&key).unwrap_or(false);
                if found {
                    self.stack.extend([Value::Number(0.), Value::Number(0.)]);
                }
                self.stack.push(Value::Bool(found));
            }
            "resourceforall" => {
                let category = self.pop()?.name()?;
                let scratch = self.pop()?;
                let procedure = self.pop()?;
                let template = self.code_string()?;
                if template.len() > images::MAX_PATTERN {
                    return Err("limitcheck: resource template".into());
                }
                let entries = if category == "Font" {
                    Some(self.system_dict("FontDirectory")?)
                } else {
                    match self.system_dict(RESOURCES)?.borrow().get(&category) {
                        Some(Value::Dict(entries)) => Some(entries.clone()),
                        _ => None,
                    }
                };
                let mut keys = entries.map_or(vec![], |e| e.borrow().keys().cloned().collect::<Vec<_>>());
                keys.sort_unstable();
                for key in &keys {
                    self.check_time()?;
                    if !matches_template(&template, key.as_bytes()) { continue; }
                    self.fill_string(scratch.clone(), key.as_bytes())?;
                    self.execute(procedure.clone())?;
                    if std::mem::take(&mut self.exit) { break; }
                }
            }
            _ => self.composite_operator(op)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The program leaves one boolean, and nothing else on the stack.
    fn holds(program: &str) {
        let mut i = Interpreter::new();
        i.budget = 1_000_000;
        i.execute_bytes(program.as_bytes()).unwrap_or_else(|e| panic!("{program}: {e}"));
        assert!(matches!(i.stack[..], [Value::Bool(true)]), "{program}: {:?}", i.stack);
    }
    #[test]
    fn conversions_and_searches_follow_the_plrm() {
        for program in [
            "(abcdef) (cd) search {(ab) eq 3 1 roll (cd) eq exch (ef) eq and and} {false} ifelse",
            "(abc) (x) search not exch (abc) eq and",
            "(abc) (ab) anchorsearch {(ab) eq exch (c) eq and} {false} ifelse",
            "(abc) (bc) anchorsearch not exch (abc) eq and",
            "(name) cvn /name eq",
            "123 10 string cvs (123) eq",
            "1 3 div 10 string cvs (0.333333) eq",
            "-0.5 10 string cvs (-0.5) eq",
            "1e10 1 3 div add 20 string cvs (1e+10) eq",
            "/abc 10 string cvs (abc) eq",
            "true 10 string cvs (true) eq",
            "255 16 10 string cvrs (FF) eq",
            "1 -2147483648 bitshift 0 eq",
            "-1 16 10 string cvrs (FFFFFFFF) eq",
            "{12345 2 string cvs} stopped exch pop exch pop",
            "(12.5) cvr 12.5 eq",
            "(16#ff) cvi 255 eq",
        ] {
            holds(program);
        }
    }
    #[test]
    fn real_numbers_are_told_from_integers() {
        let list = |types: &str| types.split(' ').map(|t| format!("exch type /{t}type eq and ")).collect::<String>();
        for (program, types) in [
            ("1 1. 1e3 1.5 16#FF -2. 99999999999999999999", "real real integer real real real integer"),
            ("1 2 add 1 2. add 4 2 div 2 3 mul 3. 2 sub 9223372036854775807 1 add", "real real integer real real integer"),
            ("4 sqrt 2 neg 2. neg 2.7 floor 3 round 2.5 cvi 2 cvr (3.) cvr (3.) cvi", "integer real real integer integer real real integer real"),
            ("7 2 idiv 7 2 mod 2 3 exp 0 sin rand count", "integer integer real real integer integer"),
            ("5 6 moveto currentpoint 1 2 transform matrix 0 get matrix currentmatrix 3 get currentlinewidth currentlinecap", "integer real real real real real real real"),
        ] {
            holds(&format!("{program} true {}", list(types)));
        }
        for program in [
            "1. 9 string cvs (1.0) eq 100000. 9 string cvs (100000.0) eq and 1000000. 9 string cvs (1e+06) eq and",
            "123456.7 9 string cvs (123457.0) eq 0 neg 9 string cvs (0) eq and 4 2 div 10 9 string cvrs (2.0) eq and",
            "1. 1 eq 1. cvi 1 eq and 3 dict dup 1. (x) put 1 known and",
            "true 0 1 3. {type /integertype eq and} for 0. 1 3 {type /realtype eq and} for 0 1. 3 {type /realtype eq and} for",
            // Single precision.
            "0 0 .1 1 {pop 1 add} for 10 eq",
            "0 1 -.1 0 {pop 1 add} for 10 eq",
            "0 /x 0 def {x 1 ge {exit} if /x x .1 add def 1 add} loop 10 eq",
            ".1 .2 add .3 eq .1 3 mul .3 eq and 1 3 div 3 mul 1 eq and .7 .1 add .8 lt not and",
            "0 16777217 1 16777217 {add} for 16777217 eq",
            "16777217. 16777216 eq 16777217 16777216 eq not and",
        ] {
            holds(program);
        }
        // More than the 300,000 operands that Ghostscript takes, and still a limit.
        holds("mark 1 1 299000 {} for counttomark 299000 eq {cleartomark true} {clear false} ifelse");
        assert!(Interpreter::new().special("pst: 1 {1} loop", 0., 0., |_| None).unwrap_err().contains("stackoverflow"));
    }
    #[test]
    fn user_paths_and_outlines_follow_the_plrm() {
        for program in [
            "10 20 moveto 30 40 lineto 1 2 3 4 5 6 curveto closepath false upath length 19 eq",
            "10 20 moveto 30 40 lineto false upath dup 0 get 10 eq exch dup 3 get 40 eq exch dup 4 get /setbbox eq exch dup xcheck exch 0 get type /realtype eq and and and and",
            "newpath false upath length 5 eq",
            "/n 0 def newpath 0 0 moveto 1 1 lineto 2 2 lineto {pop pop} {pop pop /n n 1 add def exit} {} {} pathforall n 1 eq",
            "1 1 moveto true upath 0 get /ucache eq",
            "newpath 0 0 moveto 10 0 lineto 10 10 lineto 0 10 lineto closepath 5 5 infill 11 5 infill not and -.4 5 infill not and",
            "newpath 0 0 moveto 10 0 lineto 10 10 lineto 0 10 lineto closepath {3 3 20 20 setbbox 3 3 moveto 5 0 rlineto 0 5 rlineto closepath} infill",
            "newpath 0 0 moveto 10 0 lineto 10 10 lineto 0 10 lineto closepath {13 13 20 20 setbbox 13 13 moveto 5 0 rlineto 0 5 rlineto closepath} infill not",
            "newpath 0 0 moveto 10 0 lineto 10 10 lineto 0 10 lineto closepath {-5 3 20 20 setbbox -5 3 moveto 25 0 rlineto 0 1 rlineto -25 0 rlineto closepath} infill",
            "newpath 0 0 moveto 10 0 lineto 5 5 instroke not 5 0.3 instroke and 5 3 instroke not and",
            "newpath 0 0 30 30 rectfill 0 0 moveto 30 0 lineto 30 30 lineto 0 30 lineto closepath 10 10 moveto 20 10 lineto 20 20 lineto 10 20 lineto closepath 15 15 infill 15 15 ineofill not and",
            "5 5 {0 0 10 10 setbbox 0 0 moveto 10 0 lineto 10 10 lineto closepath} inufill not not",
            "5 2 {0 0 10 10 setbbox 0 0 moveto 10 0 lineto 10 10 lineto closepath} inueofill",
            "5 0 {0 0 10 10 setbbox 0 0 moveto 10 0 lineto} inustroke",
            "5 2 {0 0 10 10 setbbox 0 0 moveto 10 0 lineto} [5 0 0 5 0 0] inustroke 5 2 {0 0 10 10 setbbox 0 0 moveto 10 0 lineto} inustroke not and",
            "{0 0 10 10 setbbox 0 0 moveto 10 0 lineto 10 10 lineto closepath} dup inufill",
            "newpath {[0 0 10 10 0 0 10 0 10 10] <00 01 03 03 0A>} exec 2 array astore uappend 5 2 infill 2 5 infill not and",
            "newpath {[0 0 10 10 0 0 10 0 10 10] <00 01 22 03 0A>} exec 2 array astore uappend 5 2 infill 2 5 infill not and",
            "newpath [<95 20 00 0A 0000 0000 000A 000A 0000 0000 000A 0000 000A 000A> <00 01 22 03 0A>] uappend 5 2 infill 2 5 infill not and",
            "newpath [<95 A8 0A 00 0000 0000 000A 000A 0000 0000 000A 0000 000A 000A> <00 01 22 03 0A>] uappend currentpoint pop 0 eq",
            "newpath [<95 30 00 0A 00000000 00000000 41200000 41200000 00000000 00000000 41200000 00000000 41200000 41200000> <00 01 22 03 0A>] uappend 5 2 infill 2 5 infill not and",
            "newpath [[0 0 50 50 10 10 5 0 90] <00 07>] uappend currentpoint 15 sub abs .1 lt exch 10 sub abs .1 lt and",
            "newpath 10 10 moveto 20 0 rlineto 4 setlinewidth strokepath 0 {pop pop 1 add} {pop pop 10 add} {stop} {100 add} pathforall 131 eq",
            "newpath 10 10 moveto 20 0 rlineto 0 20 rlineto 4 setlinewidth strokepath 0 {pop pop 1 add} {pop pop 10 add} {stop} {100 add} pathforall 393 eq",
            "newpath 10 10 moveto 20 0 rlineto [5 5] 0 setdash 4 setlinewidth strokepath 0 {pop pop 1 add} {pop pop 10 add} {stop} {100 add} pathforall 262 eq",
            "{0 0 50 50 setbbox 10 10 moveto 30 10 lineto} ustrokepath 20 10.2 infill 20 12 infill not and",
            "{0 0 50 50 setbbox 10 10 moveto 30 10 lineto} [6 0 0 6 0 0] ustrokepath 20 12 infill 20 14 infill not and",
            "newpath 10 10 moveto 20 0 rlineto strokepath currentpoint pop pop true",
            "newpath 10 10 moveto 10 10 lineto strokepath {pathbbox} stopped not {pop pop pop pop} if 1 setlinecap newpath 10 10 moveto 10 10 lineto 10 setlinewidth strokepath 12 10 infill",
            "newpath 10 10 moveto closepath 1 setlinecap 10 setlinewidth strokepath 12 10 infill",
            "newpath 10 10 moveto 1 setlinecap 10 setlinewidth strokepath 12 10 infill not",
        ] {
            holds(program);
        }
        for program in [
            "newpath 0 0 moveto 1e6 0 lineto [1e-3] 0 setdash strokepath",
            // Dashes without a length and without a cap leave no outline.
            "newpath 100 {0 0 moveto 1e3 0 lineto} repeat [0 .05] 0 setdash strokepath",
            "newpath 0 0 moveto 160000 {1 1 2 2 3 3 curveto} repeat flattenpath",
            "[<9530FFFF> <00>] uappend",
            "[[1 2] <01 21 01>] uappend",
            "[[1 2] <0C>] uappend",
        ] {
            assert!(Interpreter::new().special(&format!("pst: {program}"), 0., 0., |_| None).is_err(), "{program}");
        }
    }
    #[test]
    fn copy_gives_the_part_it_filled() {
        for program in [
            "(abc) (0123456789) copy (abc) eq",
            "[1 2] 4 array copy length 2 eq",
            "4 array dup [1 2] exch copy pop dup 1 get 2 eq exch 2 get null eq and",
            "[1 2] {0 0 0} copy dup xcheck exch length 2 eq and",
            "/join {2 copy length exch length add string dup dup 4 3 roll 4 index length exch putinterval 3 1 roll copy pop} def (ab) (cde) join (abcde) eq",
            "(ab) dup length 9 string dup 3 -1 roll 4 -1 roll putinterval 0 2 getinterval () 9 string copy length 0 eq exch (cd) exch copy (cd) eq and",
            "<< /a 1 >> << /b 2 >> copy length 2 eq",
        ] {
            holds(program);
        }
    }
    #[test]
    fn a_string_or_file_runs_only_when_it_is_executable() {
        for program in [
            "(3 4 add) cvx exec 7 eq",
            "/s (7) cvx def s 7 eq",
            "[(7) cvx] cvx exec 7 eq",
            "mark (>>) cvx exec length 0 eq",
            "{(stop) cvx exec} stopped",
            "(stop) cvx stopped",
            "(stop) stopped not exch (stop) eq and",
            "(stop) exec (stop) eq",
            "(41>) /ASCIIHexDecode filter dup xcheck not exch cvx xcheck and",
            "(3334>) /ASCIIHexDecode filter exec type /filetype eq (3334>) /ASCIIHexDecode filter cvx exec 34 eq and",
            // It is a string all the same.
            "(abc) cvx dup xcheck exch dup type /stringtype eq exch dup length 3 eq exch dup 0 get 97 eq exch (abc) eq and and and and",
            "(abc) cvx cvlit dup xcheck not exch exec (abc) eq and",
            "(abc) cvx 0 2 getinterval xcheck (abc) xcheck not and",
            "(abc) cvx cvn xcheck (abc) cvn xcheck not and",
        ] {
            holds(program);
        }
    }
    #[test]
    fn dictionaries_take_any_key_and_forget_entries() {
        holds("<< /a 1 >> dup /a undef /a known not");
        holds("5 dict dup 1 (one) put dup 1 get (one) eq exch dup 1 known exch /1 known not and and");
        holds("5 dict dup [1] 7 put length 1 eq");
        holds("<< 3 (three) >> {(three) eq exch 3 eq and} forall");
        holds("<< /a 1 >> dup maxlength exch length ge");
        holds("countdictstack 5 dict begin countdictstack end 1 sub eq");
        holds("countdictstack array dictstack dup length 1 sub get currentdict eq");
        holds("5 dict begin cleardictstack countdictstack 3 eq");
        holds("1183615869 internaldict /x 1 put 1183615869 internaldict /x known");
    }
    #[test]
    fn missing_things_raise_errors_that_stopped_catches() {
        holds("{<< /a 1 >> /b get} stopped 3 1 roll pop pop");
        // The operands are back, as programs with `stopped {pop pop}` expect.
        holds("{/Nope /ProcSet findresource} stopped {/ProcSet eq exch /Nope eq and} {false} ifelse");
        holds("{nosuchoperator} stopped $error /errorname get /undefined eq and");
        holds("errordict /undefined known");
        holds("{stop} stopped");
    }
    #[test]
    fn handlers_of_the_program_run() {
        let to = |error: &str, handler: &str| format!("errordict /{error} {{{handler}}} put ");
        for (handler, program) in [
            // Supermongo asks for the current point before there is one.
            (to("nocurrentpoint", "pop 3 4 moveto currentpoint"), "currentpoint 4 eq exch 3 eq and"),
            // The command lies on the operands.
            (to("undefined", "type"), "nosuch /nametype eq"),
            (to("typecheck", "type /operatortype eq exch (a) eq and exch 1 eq and"), "1 (a) add"),
            (to("typecheck", "pop pop pop 5"), "/f {1 (a) add 5 eq} bind def f"),
            (to("unmatchedmark", "pop 2 eq exch 1 eq and"), "1 2 ]"),
            (to("rangecheck", "pop pop pop 9"), "[1 2] 7 get 9 eq"),
            (to("undefined", "pop exit"), "{nosuch false} loop true"),
            // `stopped` sees what no handler takes, and what a handler leaves.
            (to("undefined", "pop 5"), "{nosuch 5 eq} stopped not and"),
            (to("undefined", "pop 5"), "{1 (a) add} stopped 3 1 roll pop pop $error /errorname get /typecheck eq and"),
            (to("undefined", "stop"), "{nosuch} stopped exch pop"),
            (to("typecheck", "pop pop pop currentpoint"), "{1 (a) add} stopped $error /errorname get /nocurrentpoint eq and"),
            // An error in a handler does not start a handler, a later one does.
            (to("undefined", "pop nosuch"), "{nosuch} stopped"),
            (to("undefined", "pop (a) 1 add") + &to("typecheck", "pop pop pop 5"), "{nosuch} stopped 3 1 roll pop pop 1 (a) add 5 eq and"),
            // The error of a procedure is none of the operator that runs it.
            (to("typecheck", "count exch pop"), "true {(a) 2 add} if 3 eq exch 2 eq and exch (a) eq and"),
            (to("typecheck", "pop pop 1 eq"), "1 {2} if"),
            ("errordict begin /undefined {pop 5} def end".into(), "nosuch 5 eq"),
            // The interpreter's own handler is no handler of the program.
            ("errordict /typecheck errordict /undefined get put".into(), "{1 (a) add} stopped 3 1 roll pop pop"),
            ("save errordict /undefined {pop 5} put restore".into(), "{nosuch} stopped"),
        ] {
            holds(&format!("{handler} {program}"));
        }
    }
    #[test]
    fn handlers_cannot_run_on_after_a_limit() {
        for program in [
            "errordict /limitcheck {pop} put {} loop",
            "errordict /undefined {pop} put {nosuch} loop",
            "errordict /undefined {{} loop} put nosuch",
            "errordict /undefined {pop nosuch} put errordict /limitcheck {pop nosuch} put {nosuch} loop",
            "errordict /limitcheck {pop} put {{} loop} stopped",
        ] {
            let mut i = Interpreter::new();
            i.budget = 100_000;
            let error = i.execute_bytes(format!("{program} 0 0 9 9 rectfill").as_bytes()).unwrap_err();
            assert!(i.fatal && error.contains("budget") || program.contains("pop nosuch"), "{program}: {error}");
            assert!(i.output.is_empty(), "{program}");
        }
        // One figure's handler is gone in the next.
        let mut i = Interpreter::new();
        let mut draw = |program: &str| i.special("PSfile=\"f\"", 0., 0., |_| Some(program.as_bytes().to_vec()));
        assert!(draw("errordict /undefined {pop} put nosuch 0 0 9 9 rectfill").unwrap().unwrap().contains("9.000000 9.000000 l"));
        assert!(draw("nosuch 0 0 9 9 rectfill").unwrap_err().contains("nosuch"));
    }
    #[test]
    fn resources_are_kept_by_category() {
        holds("/R 7 /Cat defineresource /R /Cat findresource eq");
        holds("/R 7 /Cat defineresource pop /R /Cat resourcestatus 3 1 roll pop pop");
        holds("/R 7 /Cat defineresource pop /R /Cat undefineresource /R /Cat resourcestatus not");
        holds("/Rab 1 /Cat defineresource pop /Sab 1 /Cat defineresource pop 0 (R*) {pop 1 add} 9 string /Cat resourceforall 1 eq");
        holds("/FlateDecode /Filter resourcestatus 3 1 roll pop pop");
        holds("/StandardEncoding findencoding 65 get /A eq");
        holds("/N /Generic /Category findresource /Category defineresource pop true");
        // The categories may contain themselves.
        holds(".resources /Cat .resources put /k /Cat undefineresource true");
        holds("{2000 string {} 9 string /Cat resourceforall} stopped $error /errorname get /limitcheck eq and {clear true} if");
    }
    #[test]
    fn boxes_and_bound_procedures_follow_the_plrm() {
        holds("0 0 moveto 5 6 moveto 10 20 lineto 50 50 moveto pathbbox 20 eq exch 10 eq and exch 6 eq and exch 5 eq and");
        holds("3 4 moveto pathbbox pop pop 4 eq exch 3 eq and");
        holds("0 1 2 moveto 3 4 moveto {pop pop 1 add} {} {} {} pathforall 1 eq");
        // A turned program gets a box around the box on the page.
        holds("10 0 moveto 50 30 lineto 0 30 lineto 30 rotate pathbbox 25.98 sub abs .01 lt exch 58.3 sub abs .01 lt and \
            exch -25 sub abs .01 lt and exch abs .01 lt and");
        // A second bind must not see later meanings of the names inside.
        holds("/p {1 {M} 2} bind def /M /add load def /p load bind 1 get dup wcheck not exch 0 get /M eq and");
    }
    #[test]
    fn bind_leaves_names_that_are_no_operators_in_ghostscript() {
        for name in ["a4", "b4", "note", "letter", "legal", "ledger", "findfont", "=", "stack"] {
            holds(&format!("/f {{{name}}} bind def /{name} 7 def f 7 eq"));
            holds(&format!("/{name} load dup xcheck exch type /operatortype ne and"));
        }
        holds("/f {add} bind def /add {pop pop 7} def 1 2 f 3 eq");
    }
    #[test]
    fn right_angles_are_exact() {
        holds("90 cos 0 eq 180 sin 0 eq and -270 cos 0 eq and 720 cos 1 eq and -90 sin -1 eq and");
        holds("90 matrix rotate aload pop pop pop 0 eq 4 1 roll pop pop 0 eq and");
        holds("{0 0 atan} stopped $error /errorname get /undefinedresult eq and {clear true} if");
    }
    #[test]
    fn templates_match_whole_names() {
        for (template, name, expected) in [
            ("*", "", true),
            ("*a", "banana", true),
            ("b*n?", "banana", true),
            ("b*n", "banana", false),
            ("a?", "a", false),
            ("**x**", "axb", true),
        ] {
            assert_eq!(matches_template(template.as_bytes(), name.as_bytes()), expected, "{template} {name}");
        }
    }
    #[test]
    fn device_settings_are_accepted_and_can_be_asked_for() {
        for (op, operands) in IGNORED.iter().copied().chain(PAPERS.iter().map(|(name, _)| (*name, 0))) {
            let mut i = Interpreter::new();
            i.budget = 1000;
            i.execute_bytes(format!("/left {} {op}", "0 ".repeat(operands)).as_bytes())
                .unwrap_or_else(|e| panic!("{op}: {e}"));
            assert_eq!(i.stack.len(), 1, "{op}");
        }
        for program in [
            "currentscreen setscreen",
            "currentcolorscreen setcolorscreen",
            "currenthalftone sethalftone",
            "currenttransfer settransfer",
            "{1 exch sub} settransfer currenttransfer length 3 eq not {stop} if",
            "{1} {2} {3} {4} setcolortransfer currenttransfer 0 get 4 eq not {stop} if currentcolortransfer 4 {pop} repeat",
            "currentcolortransfer setcolortransfer",
            "currentblackgeneration setblackgeneration",
            "currentundercolorremoval setundercolorremoval",
            "currentcolorrendering setcolorrendering",
            "currentoverprint setoverprint",
            "currentstrokeadjust setstrokeadjust",
            "currentsmoothness setsmoothness",
            "currentsystemparams /MaxFontCache get pop",
            "currentuserparams setuserparams",
            "currentcacheparams setcacheparams",
            "gstate currentgstate setgstate",
            "/RelativeColorimetric findcolorrendering pop /ColorRendering findresource pop",
            "$error /newerror get pop",
            "vmstatus pop pop pop",
            "cachestatus 7 {pop} repeat",
            "[ /Title (x) /DOCINFO pdfmark",
        ] {
            holds(&format!("{program} true"));
        }
        holds("0.2 0.4 0.6 setrgbcolor currenthsbcolor sethsbcolor currentrgbcolor 0.6 sub abs 1e-6 lt 3 1 roll 0.4 sub abs 1e-6 lt exch 0.2 sub abs 1e-6 lt and and");
    }
    #[test]
    fn no_operator_reaches_files_or_programs() {
        for op in ["deletefile", "renamefile", "filenameforall"] {
            holds(&format!("{{(%pipe%true) (r) {op}}} stopped 3 1 roll pop pop"));
            assert!(!Interpreter::new().system.borrow().contains_key(op));
        }
        let asked = RefCell::new(vec![]);
        for name in ["%pipe%true", "/etc/passwd", "main.tex", "pstricks.pro", "../x", "%stdout%", ""] {
            for (program, operands) in [(format!("({name}) (r) file"), 2), (format!("({name}) (w) file"), 2), (format!("({name}) run"), 1)] {
                let program = format!("{{{program}}} stopped {{$error /errorname get /invalidfileaccess eq {{{} 0 0 9 9 rectfill}} if}} if", "pop ".repeat(operands));
                let mut i = Interpreter::new();
                let out = i.special(&format!("pst: {program}"), 0., 0., |file| {
                    asked.borrow_mut().push(file.to_string());
                    None
                });
                assert!(out.unwrap().unwrap().contains("9.000000 9.000000 l"), "{program}");
            }
        }
        assert!(asked.borrow().is_empty());
    }
    #[test]
    fn what_a_program_writes_goes_nowhere() {
        for program in [
            "(%stdout) (w) file dup (note) writestring dup 65 write dup (x) writehexstring dup flushfile closefile true",
            "(%stderr) (w) file dup /NullEncode filter dup (note) writestring closefile wcheck",
            "(%stdout) (w) file << /K 0 >> /CCITTFaxEncode filter /ASCII85Encode filter 5 /RunLengthEncode filter (note) writestring true",
            "true echo 5 =only (a) =print 7 1 printobject true",
            "{(41>) /ASCIIHexDecode filter (note) writestring} stopped exch pop exch pop $error /errorname get /invalidaccess eq and",
            "{(%stdout) (w) file /RotEncode filter} stopped exch pop exch pop",
            "mark 1 2 setucacheparams count 0 eq ucachestatus counttomark 5 eq 7 1 roll cleartomark and",
            "serialnumber type /integertype eq",
            ".5 arcsin 30 sub abs 1e-4 lt .5 arccos 60 sub abs 1e-4 lt and {2 arcsin} stopped exch pop and",
            "5 3 max 5 eq 5 3 min 3 eq and 3 3.0 max type /realtype eq and 3 3.0 min type /integertype eq and {(a) 1 max} stopped exch pop exch pop and",
            "/smaller {5 3 min} bind def /min {pop} def smaller 5 eq",
            "newpath 0 0 -10 0 90 arc currentpoint 10 add abs 1e-4 lt exch abs 1e-4 lt and",
            "newpath 0 0 -10 0 90 arcn 0 {pop pop} dup {pop pop pop pop pop pop 1 add} {} pathforall 3 eq",
            "newpath 10 10 moveto 20 10 20 20 -5 arct currentpoint 5 sub abs 1e-3 lt exch 20 sub abs 1e-3 lt and",
        ] {
            holds(program);
        }
    }
    #[test]
    fn a_form_is_drawn_in_its_box() {
        let form = |paint: &str| format!("pst: 0 0 moveto << /FormType 1 /BBox [1 2 5 6] /Matrix [2 0 0 2 0 0] /PaintProc {{{paint}}} >> execform currentpoint add 0 eq {{3 3 rlineto stroke}} if");
        let draw = |paint: &str| Interpreter::new().special(&form(paint), 0., 0., |_| None).unwrap().unwrap();
        let out = draw("/BBox get 0 get 1 eq {0 0 9 9 rectfill} if gsave 5 dict begin 7 7 translate");
        assert!(out.contains("2.000000 4.000000 m\n10.000000 4.000000 l\n10.000000 12.000000 l"), "{out}");
        assert!(out.contains("18.000000 18.000000 l") && out.contains("3.000000 3.000000 l"), "{out}");
        assert_eq!(out.matches("W n").count(), 1);
        let itself = "pst: /f << /FormType 1 /BBox [1 2 5 6] /Matrix matrix /PaintProc {execform} >> def f execform";
        assert!(Interpreter::new().special(itself, 0., 0., |_| None).unwrap_err().contains("recursion"));
    }
    #[test]
    fn a_figure_without_a_clip_sees_its_own_box() {
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 10 20 110 70\n20 30 10 10 rectclip gsave initclip clippath pathbbox grestore clippath pathbbox\n8 array astore aload pop\nclippath fill initclip clippath fill\n";
        let mut i = Interpreter::new();
        let out = i.special("PSfile=\"f\"", 0., 0., |_| Some(eps.to_vec())).unwrap().unwrap();
        assert!(out.contains("10.000000 10.000000 m\n20.000000 10.000000 l\n20.000000 20.000000 l"), "{out}");
        assert!(out.contains("0.000000 0.000000 m\n100.000000 0.000000 l\n100.000000 50.000000 l"), "{out}");
        holds("clipsave 0 0 1 1 rectclip cliprestore clippath pathbbox pop pop pop pop newpath true");
    }
    #[test]
    fn reversed_paths_keep_their_shape() {
        let path = [
            Segment::Move(0., 0.),
            Segment::Line(1., 0.),
            Segment::Curve([2., 0., 3., 1., 3., 2.]),
            Segment::Close,
            Segment::Move(5., 5.),
            Segment::Line(6., 5.),
        ];
        assert_eq!(
            format_path(&reversed(&path), 1.),
            format_path(
                &[
                    Segment::Move(3., 2.),
                    Segment::Curve([3., 1., 2., 0., 1., 0.]),
                    Segment::Line(0., 0.),
                    Segment::Close,
                    Segment::Move(6., 5.),
                    Segment::Line(5., 5.),
                ],
                1.
            )
        );
        assert_eq!(format_path(&reversed(&reversed(&path)), 1.), format_path(&path, 1.));
    }
}
