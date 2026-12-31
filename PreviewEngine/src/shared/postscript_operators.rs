// Original Pitex PostScript operators, from the Adobe PLRM: the ones that ask about or set up the
// interpreter and its device, conversions, resources, and the less common show and path operators.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::fonts::Glyph;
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
    ("==", 1), ("stack", 0), ("pstack", 0), ("handleerror", 0),
];
/// Operators that set the page to a paper size. dvips writes them.
pub(super) const PAPERS: &[(&str, [f64; 2])] = &[
    ("a3", [842., 1191.]), ("a4", [595., 842.]), ("a5", [420., 595.]), ("b4", [709., 1001.]),
    ("b5", [499., 709.]), ("letter", [612., 792.]), ("lettersmall", [612., 792.]),
    ("legal", [612., 1008.]), ("ledger", [1224., 792.]), ("note", [612., 792.]), ("a4small", [595., 842.]),
];
/// These, and the paper sizes, are procedures in Ghostscript, so `bind` leaves the names
/// for the program to define, before or behind the `bind`.
pub(super) const PROCEDURES: &[&str] = &["findfont", "findencoding", "=", "==", "stack", "pstack", "handleerror"];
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
    settransfer setcolortransfer .setblendmode nulldevice identmatrix pdfmark findencoding findresource defineresource undefineresource resourcestatus resourceforall";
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
impl Interpreter {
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
    fn resource(&self, category: &str, key: &str) -> Result<Option<Value>, String> {
        Ok(match category {
            "Font" => self.system_dict("FontDirectory")?.borrow().get(key).cloned(),
            "Encoding" if matches!(key, "StandardEncoding" | "ISOLatin1Encoding") => self.system.borrow().get(key).cloned(),
            // What new categories are made from.
            "Category" if key == "Generic" => Some(Value::Dict(Default::default())),
            // The name that findcolorrendering gives.
            "ColorRendering" if key == "DefaultColorRendering" => Some(Value::Dict(Default::default())),
            "Filter" if images::is_supported_filter(key) => Some(Value::Name(key.into())),
            "FontType" if matches!(key.trim_start_matches(OTHER_KEY), "1" | "3" | "42") => Some(Value::from_key(key)),
            "ColorSpaceFamily"
                if matches!(key, "DeviceGray" | "DeviceRGB" | "DeviceCMYK" | "CIEBasedA" | "CIEBasedABC"
                    | "CIEBasedDEF" | "CIEBasedDEFG" | "Indexed" | "Separation" | "DeviceN" | "Pattern") =>
            {
                Some(Value::Name(key.into()))
            }
            _ => match self.system_dict(RESOURCES)?.borrow().get(category) {
                Some(Value::Dict(entries)) => entries.borrow().get(key).cloned(),
                _ => None,
            },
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
            let request = BTreeMap::from([("PageSize".into(), size)]);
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
                self.stack.push(Value::Dict(Rc::new(RefCell::new(BTreeMap::from([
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
            "currentcolorrendering" => self.stack.push(Value::Dict(Rc::new(RefCell::new(BTreeMap::from([(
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
                let mut entries = BTreeMap::from([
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
            "setcacheparams" | "pdfmark" => self.operator("cleartomark")?,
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
                self.graphics.path = reversed(&self.graphics.path);
                let start = self.graphics.path.iter().rfind(|s| matches!(s, Segment::Move(..)));
                self.graphics.start = start.and_then(|s| points(std::slice::from_ref(s)).next());
                self.graphics.point = match self.graphics.path.last() {
                    Some(Segment::Close) => self.graphics.start,
                    Some(last) => points(std::slice::from_ref(last)).last(),
                    None => None,
                };
            }
            "uappend" => {
                let path = self.pop()?;
                if !matches!(path, Value::Array(_) | Value::Proc(_)) {
                    return Err("typecheck: user path".into());
                }
                self.stack.push(path);
                self.operator("cvx")?;
                self.dicts.push(self.system.clone());
                let result = self.operator("exec");
                self.dicts.pop();
                result?;
            }
            "ufill" | "ueofill" | "ustroke" => {
                let path = self.pop()?;
                self.operator("gsave")?;
                self.operator("newpath")?;
                self.stack.push(path);
                let result = self.operator("uappend").and_then(|()| self.operator(&op[1..]));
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
                let name = self.pop()?.name()?;
                self.text(&[Glyph::Name(name)], false, &|_, width| width)?;
            }
            "xshow" | "yshow" | "xyshow" => {
                let steps = self.pop()?;
                let codes = self.code_string()?;
                let steps = color::numbers(&steps)?;
                let each = if op == "xyshow" { 2 } else { 1 };
                if steps.len() < codes.len() * each {
                    return Err(format!("rangecheck: {op}"));
                }
                let glyphs = codes.into_iter().map(Glyph::Code).collect::<Vec<_>>();
                self.text(&glyphs, false, &|i, _| match op {
                    "xshow" => (steps[i], 0.),
                    "yshow" => (0., steps[i]),
                    _ => (steps[2 * i], steps[2 * i + 1]),
                })?;
            }
            "kshow" => {
                let codes = self.code_string()?;
                let procedure = self.pop()?;
                for (i, code) in codes.iter().enumerate() {
                    self.text(&[Glyph::Code(*code)], false, &|_, width| width)?;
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
                for (code, width) in codes.iter().zip(self.widths(&codes)?) {
                    self.stack.extend([*code as f64, width.0, width.1].map(Value::Number));
                    self.execute(procedure.clone())?;
                    if std::mem::take(&mut self.exit) { break; }
                }
            }
            "rootfont" => self.operator("currentfont")?,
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
                let keys = entries.map_or(vec![], |e| e.borrow().keys().cloned().collect::<Vec<_>>());
                for key in &keys {
                    self.check_time()?;
                    if !matches_template(&template, key.as_bytes()) { continue; }
                    self.fill_string(scratch.clone(), key.as_bytes())?;
                    self.execute(procedure.clone())?;
                    if std::mem::take(&mut self.exit) { break; }
                }
            }
            _ => return Err(format!("unsupported operator {op}")),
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
            "16777217. 16777216 eq 16777217 16777216 eq not and",
        ] {
            holds(program);
        }
        // More than the 300,000 operands that Ghostscript takes, and still a limit.
        holds("mark 1 1 299000 {} for counttomark 299000 eq {cleartomark true} {clear false} ifelse");
        assert!(Interpreter::new().special("pst: 1 {1} loop", 0., 0., |_| None).unwrap_err().contains("stackoverflow"));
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
        for op in ["file", "deletefile", "renamefile", "filenameforall", "run"] {
            holds(&format!("{{(%pipe%true) (r) {op}}} stopped 3 1 roll pop pop"));
            assert!(!Interpreter::new().system.borrow().contains_key(op));
        }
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
