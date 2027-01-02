// Pitex-authored. Copyright (c) 2026 Pitex contributors.
// Original implementation from Adobe's PostScript Language Reference, third edition.
// Licensed under the repository's GNU AGPL (AGPL-3.0-or-later). No converter source is used.
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};
#[path = "postscript_fonts.rs"]
mod fonts;
#[path = "postscript_composite.rs"]
mod composite;
#[path = "postscript_images.rs"]
mod images;
#[path = "postscript_operators.rs"]
mod operators;
#[path = "postscript_color.rs"]
mod color;
#[path = "postscript_shading.rs"]
mod shading;
#[path = "postscript_vm.rs"]
mod vm;
use vm::{Access,Sequence};

/// Programs look for most names in half a dozen dictionaries, one after the other.
type Entries = std::collections::HashMap<String, Value, std::hash::BuildHasherDefault<NameHasher>>;
type Dict = Rc<RefCell<Entries>>;
#[derive(Default)]
struct NameHasher(u64);
impl std::hash::Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        for part in bytes.chunks(8) {
            let word = part.iter().fold(0, |word, byte| word << 8 | *byte as u64);
            self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}
type Array = Sequence<Value>;
type File = vm::File;
/// The text of a name; programs copy names all the time.
#[derive(Clone, Debug, PartialEq, PartialOrd)]
struct Name(Rc<str>);
impl std::ops::Deref for Name {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl<T: Into<Rc<str>>> From<T> for Name {
    fn from(text: T) -> Self {
        Self(text.into())
    }
}
impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}
impl PartialEq<str> for Name {
    fn eq(&self, other: &str) -> bool {
        &*self.0 == other
    }
}
#[derive(Clone, Debug)]
enum Value {
    /// An integer, or a real number that has a fraction.
    Number(f64),
    /// A real number without a fraction, such as `1.0`.
    Real(f64),
    Bool(bool),
    Name(Name),
    Word(Name),
    Op(&'static str),
    String(Sequence<u8>),
    File(File),
    Array(Array),
    Proc(Array),
    Save(u64),
    Dict(Dict),
    State(Rc<RefCell<Graphics>>),
    Mark,
    Null,
}
impl Value {
    fn number(&self) -> Result<f64, String> {
        if let Self::Number(n) | Self::Real(n) = self {
            Ok(*n)
        } else {
            Err("typecheck: expected number".into())
        }
    }
    /// The real result of an operator.
    fn real(n: f64) -> Self {
        Self::exact(single(n))
    }
    /// A real number that keeps the digits it has.
    fn exact(n: f64) -> Self {
        if n.fract() == 0. { Self::Real(n) } else { Self::Number(n) }
    }
    fn is_real(&self) -> bool {
        matches!(self, Self::Real(_)) || matches!(self, Self::Number(n) if n.fract() != 0.)
    }
    fn name(&self) -> Result<String, String> {
        match self {
            Self::Name(n) | Self::Word(n) => Ok(n.to_string()),
            Self::Op(n) => Ok(n.to_string()),
            Self::String(s) => {s.read()?;Ok(String::from_utf8_lossy(&s.borrow()).into())},
            _ => Err("typecheck: expected name".into()),
        }
    }
    /// Dictionary keys may be any object but null; what is not a name is kept apart from names.
    fn key(&self) -> Result<Name, String> {
        match self {
            Self::Name(n) | Self::Word(n) => Ok(n.clone()),
            Self::Number(n) | Self::Real(n) => Ok(format!("{OTHER_KEY}{n}").into()),
            Self::Bool(b) => Ok(format!("{OTHER_KEY}{b}").into()),
            other => Ok(match vm::Vm::key(other) {
                Some((kind, address)) if !matches!(other, Self::String(_)) => {
                    format!("{OTHER_KEY}{kind}@{address}").into()
                }
                _ => other.name()?.into(),
            }),
        }
    }
    fn from_key(key: &str) -> Self {
        match key.strip_prefix(OTHER_KEY).and_then(|n| n.parse().ok()) {
            Some(n) => Self::Number(n),
            None => Self::Name(key.into()),
        }
    }
    fn boolean(&self) -> Result<bool, String> {
        if let Self::Bool(b) = self {
            Ok(*b)
        } else {
            Err("typecheck: expected boolean".into())
        }
    }
}

/// Real numbers have 32 bits in PostScript. Programs notice: `0 .1 1 {} for` runs ten
/// times, and `.1 .2 add .3 eq` is true. Positions keep the digits of the source.
fn single(n: f64) -> f64 {
    let single = n as f32 as f64;
    if single.is_finite() { single } else { n }
}

const MAX_PS_DEPTH: usize = 256;
/// Device pixels per point.
const EPS_PIXELS: f64 = 10.;
/// Points of the PDF page per device pixel, the unit of all matrices and paths.
const UNIT: f64 = 1. / EPS_PIXELS;
/// The procedures of PSTricks by which xdvipdfmx moves and turns TeX's text. It takes
/// from other `PST:` specials what they define and draw, not their coordinates.
const MOVES_TEXT: [&str; 4] = ["PutBegin", "PutEnd", "RotBegin", "RotEnd"];
/// TeX has no larger lengths.
const PAGE_SIDES: std::ops::Range<f64> = f64::MIN_POSITIVE..16_000.;
const PRODUCT: &[u8] = b"Pitex embedded PostScript";
const OTHER_KEY: char = '\u{1}';
/// One special may run this long and this many steps, whichever ends first.
const MAX_TIME: std::time::Duration = std::time::Duration::from_secs(10);
const MAX_STEPS: usize = 300_000_000;
/// Ghostscript's operand stack takes 300,000.
const MAX_STACK: usize = 350_000;
/// Bytes one special may keep alive in PostScript objects, and bytes of page content it may write.
const MAX_MEMORY: usize = 256 * 1024 * 1024;
const MAX_OUTPUT: usize = 256 * 1024 * 1024;
/// No font file has a longer name; one that a program made is not kept.
const MAX_FONT_NAME: usize = 255;
/// What a page keeps of a figure that hit a limit. Every edit writes and packs it again.
const MAX_PARTIAL: usize = 32 * 1024 * 1024;

/// What the native stack keeps free for one more level and the deepest recursion
/// that does not go through `nested`: 256 procedures inside each other.
const STACK_RESERVE: usize = 1024 * 1024;
/// Whether the stack of this thread nears its end. An unoptimized build needs some
/// 80 KB for each level of a program, so counting the levels is not enough.
fn stack_is_low() -> bool {
    thread_local!(static FLOOR: usize = {
        let (low, size) = stack_bounds();
        low + STACK_RESERVE.min(size / 2)
    });
    let here = 0u8;
    (&raw const here as usize) < FLOOR.with(|floor| *floor)
}
/// The lowest address and the size of this thread's stack; zeros when unknown.
#[cfg(target_os = "macos")]
fn stack_bounds() -> (usize, usize) {
    let (top, size) = unsafe {
        let thread = libc::pthread_self();
        (libc::pthread_get_stackaddr_np(thread) as usize, libc::pthread_get_stacksize_np(thread))
    };
    (top.saturating_sub(size), size)
}
#[cfg(target_os = "linux")]
fn stack_bounds() -> (usize, usize) {
    let (mut low, mut size) = (std::ptr::null_mut(), 0);
    unsafe {
        let mut attributes = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attributes) != 0 {
            return (0, 0);
        }
        libc::pthread_attr_getstack(&attributes, &mut low, &mut size);
        libc::pthread_attr_destroy(&mut attributes);
    }
    (low as usize, size)
}
/// The names that have a number in binary tokens (PLRM appendix F).
const SYSTEM_NAMES: &str = "\
    abs add aload anchorsearch and arc arcn arct arcto array ashow astore awidthshow begin bind bitshift ceiling charpath \
    clear cleartomark clip clippath closepath concat concatmatrix copy count counttomark currentcmykcolor currentdash \
    currentdict currentfile currentfont currentgray currentgstate currenthsbcolor currentlinecap currentlinejoin \
    currentlinewidth currentmatrix currentpoint currentrgbcolor currentshared curveto cvi cvlit cvn cvr cvrs cvs cvx def \
    defineusername dict div dtransform dup end eoclip eofill eoviewclip eq exch exec exit file fill findfont flattenpath \
    floor flush flushfile for forall ge get getinterval grestore gsave gstate gt identmatrix idiv idtransform if ifelse \
    image imagemask index ineofill infill initviewclip inueofill inufill invertmatrix itransform known le length lineto \
    load loop lt makefont matrix maxlength mod moveto mul ne neg newpath not null or pathbbox pathforall pop print \
    printobject put putinterval rcurveto read readhexstring readline readstring rectclip rectfill rectstroke rectviewclip \
    repeat restore rlineto rmoveto roll rotate round save scale scalefont search selectfont setbbox setcachedevice \
    setcachedevice2 setcharwidth setcmykcolor setdash setfont setgray setgstate sethsbcolor setlinecap setlinejoin \
    setlinewidth setmatrix setrgbcolor setshared shareddict show showpage stop stopped store string stringwidth stroke \
    strokepath sub systemdict token transform translate truncate type uappend ucache ueofill ufill undef upath userdict \
    ustroke viewclip viewclippath where widthshow write writehexstring writeobject writestring wtranslation xor xshow \
    xyshow yshow FontDirectory SharedFontDirectory Courier Courier-Bold Courier-BoldOblique Courier-Oblique Helvetica \
    Helvetica-Bold Helvetica-BoldOblique Helvetica-Oblique Symbol Times-Bold Times-BoldItalic Times-Italic Times-Roman \
    execuserobject currentcolor currentcolorspace currentglobal execform filter findresource globaldict makepattern \
    setcolor setcolorspace setglobal setpagedevice setpattern";

fn white(b: u8) -> bool {
    b == 0 || b.is_ascii_whitespace()
}
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    one: bool,
}
impl<'a> Reader<'a> {
    fn space(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'%' => {
                    while self.pos < self.bytes.len() && !matches!(self.bytes[self.pos], b'\n' | b'\r') {
                        self.pos += 1;
                    }
                }
                b if white(b) => self.pos += 1,
                _ => break,
            }
        }
    }
    fn values(&mut self, end: Option<u8>) -> Result<Vec<Value>, String> {
        self.values_depth(end, 0, false)
    }
    fn values_delim(&mut self, end: Option<u8>) -> Result<Vec<Value>, String> {
        self.values_depth(end, 0, true)
    }
    fn binary_bytes(&mut self, count: usize) -> Result<&[u8], String> {
        let bytes = self.bytes.get(self.pos..self.pos + count).ok_or("syntaxerror: cut off binary token")?;
        self.pos += count;
        Ok(bytes)
    }
    /// The rest of a token in binary form (PLRM 3.14.1), which begins with `kind`.
    fn binary_token(&mut self, kind: u8) -> Result<Value, String> {
        let format = match kind {
            132 => 0,
            133 => 128,
            134 => 32,
            135 => 160,
            136 => return Ok(Value::Number(self.binary_bytes(1)?[0] as i8 as f64)),
            137 => self.binary_bytes(1)?[0],
            138 => 48,
            139 | 140 => 176,
            141 => return Ok(Value::Bool(self.binary_bytes(1)?[0] == 1)),
            142..=144 => {
                let length = match (kind, self.binary_bytes(if kind == 142 { 1 } else { 2 })?) {
                    (143, l) => l[0] as usize * 256 + l[1] as usize,
                    (_, l) => l.iter().rev().fold(0, |n, b| n * 256 + *b as usize),
                };
                return Ok(Value::String(self.binary_bytes(length)?.to_vec().into()));
            }
            145 | 146 => {
                let index = self.binary_bytes(1)?[0] as usize;
                let name = SYSTEM_NAMES.split(' ').nth(index).ok_or("undefined: system name")?;
                return Ok(if kind == 145 { Value::Name(name.into()) } else { Value::Word(name.into()) });
            }
            149 => {
                let format = self.binary_bytes(1)?[0];
                let length = self.binary_bytes(2)?;
                let length = if format < 128 { [length[1], length[0]] } else { [length[0], length[1]] };
                let numbers = (0..u16::from_le_bytes(length)).map(|_| self.binary_number(format)).collect::<Result<Vec<_>, _>>()?;
                return Ok(Value::Array(numbers.into()));
            }
            _ => return Err("syntaxerror: binary object sequence".into()),
        };
        self.binary_number(format)
    }
    /// A number in one of the formats of PLRM table 3.26; 128 more is low byte first.
    fn binary_number(&mut self, format: u8) -> Result<Value, String> {
        let (low_first, format) = (format >= 128, format % 128);
        let mut bytes = self.binary_bytes(if (32..48).contains(&format) { 2 } else { 4 })?.to_vec();
        if low_first {
            bytes.reverse();
        }
        let n = bytes.iter().fold(0u32, |n, b| n << 8 | *b as u32);
        Ok(match format {
            0 => Value::Number(n as i32 as f64),
            32 => Value::Number(n as i16 as f64),
            1..=31 => Value::exact(n as i32 as f64 / f64::from(1u32 << format)),
            33..=47 => Value::exact(n as i16 as f64 / f64::from(1u32 << (format - 32))),
            48 | 49 => Some(f32::from_bits(n)).filter(|n| n.is_finite()).map(|n| Value::exact(n as f64)).ok_or("undefinedresult: binary number")?,
            _ => return Err("syntaxerror: binary number".into()),
        })
    }
    fn values_depth(&mut self, end: Option<u8>, depth: usize, consume_delim: bool) -> Result<Vec<Value>, String> {
        if depth > MAX_PS_DEPTH {
            return Err("limitcheck: procedure nesting".into());
        }
        let mut out = Vec::new();
        loop {
            self.space();
            if self.pos >= self.bytes.len() {
                if end.is_some() {
                    return Err("syntaxerror: unterminated composite".into());
                }
                break;
            }
            let b = self.bytes[self.pos];
            if Some(b) == end {
                self.pos += 1;
                break;
            }
            self.pos += 1;
            let v = match b {
                b'{' => Value::Proc(self.values_depth(Some(b'}'), depth + 1, false)?.into()),
                b'[' => Value::Word("[".into()),
                b']' => Value::Word("]".into()),
                b'<' if self.bytes.get(self.pos) == Some(&b'<') => {
                    self.pos += 1;
                    Value::Word("<<".into())
                }
                b'>' if self.bytes.get(self.pos) == Some(&b'>') => {
                    self.pos += 1;
                    Value::Word(">>".into())
                }
                b'(' => {
                    let mut s = Vec::new();
                    let mut depth = 1;
                    while self.pos < self.bytes.len() && depth > 0 {
                        let c = self.bytes[self.pos];
                        self.pos += 1;
                        match c {
                            b'\\' => {
                                let c = *self
                                    .bytes
                                    .get(self.pos)
                                    .ok_or("syntaxerror: string escape")?;
                                self.pos += 1;
                                match c {
                                    b'n' => s.push(b'\n'),
                                    b'r' => s.push(b'\r'),
                                    b't' => s.push(b'\t'),
                                    b'b' => s.push(8),
                                    b'f' => s.push(12),
                                    b'\n' => {}
                                    b'\r' => {
                                        if self.bytes.get(self.pos) == Some(&b'\n') {
                                            self.pos += 1;
                                        }
                                    }
                                    b'0'..=b'7' => {
                                        let mut n = (c - b'0') as u16;
                                        for _ in 0..2 {
                                            if let Some(c @ b'0'..=b'7') = self.bytes.get(self.pos)
                                            {
                                                n = n * 8 + (c - b'0') as u16;
                                                self.pos += 1;
                                            } else {
                                                break;
                                            }
                                        }
                                        s.push(n as u8);
                                    }
                                    _ => s.push(c),
                                }
                            }
                            b'(' => {
                                depth += 1;
                                s.push(c)
                            }
                            b')' => {
                                depth -= 1;
                                if depth > 0 {
                                    s.push(c)
                                }
                            }
                            _ => s.push(c),
                        }
                    }
                    if depth != 0 {
                        return Err("syntaxerror: unterminated string".into());
                    }
                    Value::String(Rc::new(RefCell::new(s)).into())
                }
                b'<' if self.bytes.get(self.pos) == Some(&b'~') => {
                    let (data, length) = images::decode(&self.bytes[self.pos + 1..], "ASCII85Decode")?;
                    self.pos += 1 + length;
                    Value::String(data.into())
                }
                b'<' => {
                    let mut hex = Vec::new();
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'>' {
                        let c = self.bytes[self.pos];
                        self.pos += 1;
                        if !white(c) {
                            hex.push((c as char).to_digit(16).ok_or("syntaxerror: hexadecimal")? as u8)
                        }
                    }
                    if self.pos == self.bytes.len() {
                        return Err("syntaxerror: hex string".into());
                    }
                    self.pos += 1;
                    if hex.len() % 2 != 0 {
                        hex.push(0)
                    }
                    let s = hex.chunks(2).map(|p| p[0] * 16 + p[1]).collect::<Vec<_>>();
                    Value::String(Rc::new(RefCell::new(s)).into())
                }
                b'}' | b')' | b'>' => return Err("syntaxerror: unexpected delimiter".into()),
                128..=159 => self.binary_token(b)?,
                _ => {
                    let immediate = b == b'/' && self.bytes.get(self.pos) == Some(&b'/');
                    let literal = b == b'/' && !immediate;
                    let start = if literal { self.pos } else { self.pos - 1 };
                    self.pos += immediate as usize;
                    while self.pos < self.bytes.len()
                        && !white(self.bytes[self.pos])
                        && !b"()<>[]{}/%".contains(&self.bytes[self.pos])
                        && !(128..160).contains(&self.bytes[self.pos])
                    {
                        self.pos += 1;
                    }
                    let s = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
                    if consume_delim && end.is_none() && self.pos < self.bytes.len() {
                        if self.bytes[self.pos] == b'\r' {
                            self.pos += 1;
                            if self.bytes.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                        } else if white(self.bytes[self.pos]) {
                            self.pos += 1;
                        }
                    }
                    if literal {
                        Value::Name(s.into())
                    } else if let Some(n) = s.parse::<f64>().ok().filter(|n| n.is_finite()) {
                        if s.parse::<i64>().is_ok() { Value::Number(n) } else { Value::exact(n) }
                    } else if let Some((base, digits)) = s.split_once('#') {
                        // What is not a number after all is a name.
                        let radix = base.parse().ok().filter(|r| (2..=36).contains(r));
                        match radix.and_then(|r| i64::from_str_radix(digits, r).ok()) {
                            Some(n) => Value::Number(n as f64),
                            None => Value::Word(s.into()),
                        }
                    } else {
                        Value::Word(s.into())
                    }
                }
            };
            out.push(v);
            if self.one && end.is_none() { break; }
            if out.len() > 500_000 {
                return Err("limitcheck: source token count".into());
            }
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
enum Segment {
    Move(f64, f64),
    Line(f64, f64),
    Curve([f64; 6]),
    Close,
}
impl Segment {
    fn scaled(&self, by: f64) -> Self {
        self.transformed([by, 0., 0., by, 0., 0.])
    }
    fn transformed(&self, m: [f64; 6]) -> Self {
        match self {
            Self::Move(x, y) => {
                let (x, y) = transform(m, *x, *y);
                Self::Move(x, y)
            }
            Self::Line(x, y) => {
                let (x, y) = transform(m, *x, *y);
                Self::Line(x, y)
            }
            Self::Curve(a) => {
                let (p, q, r) = (transform(m, a[0], a[1]), transform(m, a[2], a[3]), transform(m, a[4], a[5]));
                Self::Curve([p.0, p.1, q.0, q.1, r.0, r.1])
            }
            Self::Close => Self::Close,
        }
    }
}
#[derive(Clone)]
struct Graphics {
    matrix: [f64; 6],
    path: Vec<Segment>,
    point: Option<(f64, f64)>,
    start: Option<(f64, f64)>,
    color: String,
    width: f64,
    cap: i32,
    join: i32,
    miter: f64,
    dash: Vec<f64>,
    phase: f64,
    fill_alpha: f64,
    stroke_alpha: f64,
    clips: Vec<(Vec<Segment>, bool)>,
    clip_stack: Vec<Vec<(Vec<Segment>, bool)>>,
    font: Option<Dict>,
    image_components: usize,
    color_space: color::Space,
    color_definition: Value,
    color_resource: String,
    color_values: Vec<f64>,
    /// What to paint with while `color` is empty.
    pattern: Option<Dict>,
    /// The page size that setpagedevice asked for.
    page_size: Option<(f64, f64)>,
    /// nulldevice: nothing is drawn, whatever the clip is.
    null: bool,
    /// The procedures of settransfer or setcolortransfer unless they change nothing.
    transfer: Vec<Value>,
    /// The operators that select the transfer functions and the blend mode.
    states: [String; 2],
    /// How many quarters of a turn setpagedevice asked for.
    orientation: usize,
}
impl std::fmt::Debug for Graphics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Graphics({:?})", self.matrix)
    }
}
impl Default for Graphics {
    fn default() -> Self {
        Self {
            matrix: [EPS_PIXELS, 0., 0., EPS_PIXELS, 0., 0.],
            path: vec![],
            point: None,
            start: None,
            color: "0 g 0 G".into(),
            width: 1.,
            cap: 0,
            join: 0,
            miter: 10.,
            dash: vec![],
            phase: 0.,
            fill_alpha: 1.,
            stroke_alpha: 1.,
            clips: vec![],
            clip_stack: vec![],
            font: None,
            image_components: 1,
            color_space: color::Space::Gray,
            color_definition: Value::Array(vec![Value::Name("DeviceGray".into())].into()),
            color_resource: "/DeviceGray".into(),
            color_values: vec![0.],
            pattern: None,
            page_size: None,
            null: false,
            transfer: vec![],
            states: Default::default(),
            orientation: 0,
        }
    }
}
impl Graphics {
    /// Bytes of a copy, for the memory limit.
    fn weight(&self) -> usize {
        let clips = |clips: &[(Vec<Segment>, bool)]| {
            clips.iter().map(|(p, _)| p.len() + 1).sum::<usize>()
        };
        let segments = self.path.len()
            + clips(&self.clips)
            + self.clip_stack.iter().map(|c| clips(c)).sum::<usize>();
        std::mem::size_of::<Self>() + segments * std::mem::size_of::<Segment>() + self.dash.len() * 8
    }
}
/// The PostScript of a figure file. An EPS file for DOS has it between a header and
/// a preview picture.
fn postscript_part(bytes: &[u8]) -> &[u8] {
    let [0xc5, 0xd0, 0xd3, 0xc6, a, b, c, d, e, f, g, h, ..] = bytes else {
        return bytes;
    };
    let start = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
    let length = u32::from_le_bytes([*e, *f, *g, *h]) as usize;
    bytes.get(start..start.saturating_add(length)).unwrap_or(bytes)
}
/// The program without what a printer driver puts before it: a ^D or the job
/// commands of a printer.
fn without_job_commands(bytes: &[u8]) -> &[u8] {
    let head = &bytes[..bytes.len().min(2048)];
    match head.windows(2).position(|w| w == b"%!") {
        Some(at) if head.starts_with(b"\x1b%-12345X") || !head[..at].iter().any(|b| b"\r\n".contains(b)) => &bytes[at..],
        _ => bytes,
    }
}
/// The box behind the name of a box comment. What follows the four numbers does
/// not count: some programs write a second box there.
fn box_numbers(text: &str) -> Option<[f64; 4]> {
    let number = |c: char| c.is_ascii_digit() || "+-.eE".contains(c);
    let mut words = text.split_whitespace();
    let mut corners = [0.; 4];
    for corner in &mut corners {
        let word = words.next()?;
        *corner = word[..word.find(|c| !number(c)).unwrap_or(word.len())].parse().ok()?;
    }
    Some(corners)
}
/// The part of its own coordinates that a figure starts with as its page.
/// epstopdf, which pdfLaTeX runs, takes the box from the header of the file, or
/// from behind it if the header says so. xdvipdfmx runs Ghostscript with -dEPSCrop,
/// which looks further, but only in files that say they are EPS, prefers
/// %%HiResBoundingBox and does not follow (atend). Neither is the box that TeX
/// itself reads for XeLaTeX: the first one anywhere in the file.
fn first_page(program: &[u8], epstopdf: bool) -> [f64; 4] {
    let text = String::from_utf8_lossy(program);
    // Files from older Mac programs end their lines with CR alone.
    let mut lines = text.split(['\n', '\r']);
    if epstopdf {
        let mut found = None;
        let header = lines.next().is_some_and(|l| l.starts_with('%'));
        while header && found.is_none() {
            let Some(line) = lines.next() else { break };
            if line.trim().is_empty() {
                continue;
            }
            if !line.starts_with('%') || line.starts_with("%%EndComments") {
                break;
            }
            let Some(values) = line.strip_prefix("%%BoundingBox:") else { continue };
            found = box_numbers(values);
            if values.trim_start().starts_with("(atend)") {
                found = lines.find_map(|l| box_numbers(l.strip_prefix("%%BoundingBox:")?));
                break;
            }
        }
        return found.unwrap_or_else(|| {
            let [width, height] = default_paper();
            [0., 0., width, height]
        });
    }
    let mut found = None;
    if program.starts_with(b"%!PS-Adobe-") && program[..program.len().min(23)].windows(4).any(|w| w == b"EPSF") {
        // A box at the end comes when the page is out.
        let ends = ["%%EndComments", "%%BeginProlog", "%%BeginSetup", "%%BoundingBox: (atend)", "%%Trailer"];
        for line in lines.map(str::trim_start).take_while(|l| !ends.iter().any(|end| l.starts_with(end))) {
            if let Some(corners) = line.strip_prefix("%%HiResBoundingBox:").and_then(box_numbers) {
                return corners;
            }
            found = found.or_else(|| box_numbers(line.strip_prefix("%%BoundingBox:")?));
        }
    }
    // xdvipdfmx asks for a page of A0.
    found.unwrap_or([0., 0., 2384., 3370.])
}
/// The paper of Ghostscript where nothing else gives a page: Debian and its
/// relatives set it up here, everywhere else it is Letter.
fn default_paper() -> [f64; 2] {
    let setup = std::fs::read_to_string("/etc/papersize").unwrap_or_default();
    let name = setup.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("letter");
    operators::PAPERS.iter().find(|(paper, _)| *paper == name).map_or([612., 792.], |(_, size)| *size)
}
/// The size of the page on which a figure is drawn: the one it starts with unless
/// the program calls setpagedevice, which wins. The program runs only up to its
/// first mark, without fonts, so the answer depends on nothing else.
/// shortcut: a page size set after the first mark is ignored; run the whole
/// program when a real file does that.
fn page_size(program: &[u8], first: [f64; 4], epstopdf: bool) -> (f64, f64) {
    let start = (first[2] - first[0], first[3] - first[1]);
    // Without showpage the page ends after epstopdf's own grestore, which brings
    // the first page size back.
    let has = |word: &[u8]| program.windows(word.len()).any(|w| w == word);
    // Image data in hexadecimal is full of a4, which is no word there.
    let sets_page = has(b"setpage") || program
        .split(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .any(|word| {
            let base = word.strip_suffix(b"tray").unwrap_or(word);
            operators::PAPERS.iter().any(|(name, _)| name.as_bytes() == base)
        });
    if !sets_page || epstopdf && !has(b"showpage") {
        return start;
    }
    let mut probe = Interpreter::new();
    // These steps take a fraction of a second, so TeX and the drawing find the same
    // size. The time is for steps that take long, such as copies of huge strings.
    probe.budget = 2_000_000;
    probe.deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
    probe.probing = true;
    probe.new_page = Some((Graphics::default(), start));
    // An error ends the probe like a mark does; the drawing reports it.
    let _ = probe.execute_loaded(program, &mut |_| None);
    let (width, height) = probe.graphics.page_size.unwrap_or(start);
    if probe.graphics.orientation % 2 == 1 { (height, width) } else { (width, height) }
}
/// The size of the PDF that epstopdf makes of an EPS file, which is the size of the
/// figure in pdfLaTeX; None when it makes none. The drawing takes the page from the
/// same functions.
pub fn eps_page_size(bytes: &[u8]) -> Option<(f64, f64)> {
    let program = without_job_commands(postscript_part(bytes));
    let (width, height) = page_size(program, first_page(program, true), true);
    [width, height].iter().all(|side| PAGE_SIDES.contains(side)).then_some((width, height))
}
/// Whether xdvipdfmx shows a file as repstopdf converts it, and if so, whether that
/// must take the %%HiResBoundingBox.
pub fn cropped_as_repstopdf(bytes: &[u8]) -> Option<bool> {
    let bytes = postscript_part(bytes);
    let program = without_job_commands(bytes);
    let first = first_page(bytes, false);
    let hires = first != first_page(program, true);
    if hires {
        let mut header = program
            .split(|b| matches!(b, b'\n' | b'\r'))
            .take_while(|line| line.first() == Some(&b'%') && !line.starts_with(b"%%EndComments"));
        let exact = header.find_map(|line| std::str::from_utf8(line.strip_prefix(b"%%HiResBoundingBox:")?).ok())?;
        if box_numbers(exact) != Some(first) {
            return None;
        }
    }
    // Last, because it reads all of the program.
    (page_size(program, first, false) == (first[2] - first[0], first[3] - first[1])).then_some(hires)
}
fn transform(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}
fn multiply(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}
fn inverse(m: [f64; 6]) -> Result<[f64; 6], String> {
    let d = m[0] * m[3] - m[1] * m[2];
    if d.abs() < 1e-20 {
        return Err("undefinedresult: singular matrix".into());
    }
    Ok([
        m[3] / d,
        -m[1] / d,
        -m[2] / d,
        m[0] / d,
        (m[2] * m[5] - m[3] * m[4]) / d,
        (m[1] * m[4] - m[0] * m[5]) / d,
    ])
}
fn format_path(path: &[Segment], unit: f64) -> String {
    // The last digits of a number with 32 bits would move a line to other pixels:
    // 248.549995 is 248.55. Ghostscript has steps of 1/2560 point.
    let fine = |v: f64| (v * 1e4).round() / 1e4;
    let mut s = String::new();
    for p in path {
        let p = match p.scaled(unit) {
            Segment::Move(x, y) => Segment::Move(fine(x), fine(y)),
            Segment::Line(x, y) => Segment::Line(fine(x), fine(y)),
            Segment::Curve(v) => Segment::Curve(v.map(fine)),
            Segment::Close => Segment::Close,
        };
        match p {
            Segment::Move(x, y) => s += &format!("{x:.6} {y:.6} m\n"),
            Segment::Line(x, y) => s += &format!("{x:.6} {y:.6} l\n"),
            Segment::Curve(v) => {
                s += &format!(
                    "{:.6} {:.6} {:.6} {:.6} {:.6} {:.6} c\n",
                    v[0], v[1], v[2], v[3], v[4], v[5]
                )
            }
            Segment::Close => s += "h\n",
        }
    }
    s
}

/// Exact for right angles: a program may ask whether its viewer looks straight down.
fn sin_cos(degrees: f64) -> (f64, f64) {
    match (degrees / 90.).rem_euclid(4.) {
        0. => (0., 1.),
        1. => (1., 0.),
        2. => (0., -1.),
        3. => (-1., 0.),
        _ => degrees.to_radians().sin_cos(),
    }
}

struct PendingFilter {
    target: std::rc::Weak<RefCell<(Vec<u8>, usize)>>,
    source: Value,
    name: String,
    parameters: Entries,
}

/// Set an entry; most of the time it is there already.
fn put(dict: &Dict, key: &str, value: Value) {
    let mut dict = dict.borrow_mut();
    match dict.get_mut(key) {
        Some(slot) => *slot = value,
        None => {
            dict.insert(key.into(), value);
        }
    }
}

fn encoding_array(extra: &[(usize, &str)], minus_45: bool) -> Array {
    const ASCII: [&str; 95] = [
        "space", "exclam", "quotedbl", "numbersign", "dollar", "percent", "ampersand",
        "quoteright", "parenleft", "parenright", "asterisk", "plus", "comma", "hyphen", "period",
        "slash", "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
        "colon", "semicolon", "less", "equal", "greater", "question", "at", "A", "B", "C", "D",
        "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V",
        "W", "X", "Y", "Z", "bracketleft", "backslash", "bracketright", "asciicircum",
        "underscore", "quoteleft", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l",
        "m", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "braceleft", "bar",
        "braceright", "asciitilde",
    ];
    let mut table = vec![Value::Name(".notdef".into()); 256];
    for (offset, &name) in ASCII.iter().enumerate() {
        table[32 + offset] = Value::Name(name.into());
    }
    if minus_45 {
        table[45] = Value::Name("minus".into());
    }
    for &(index, name) in extra {
        table[index] = Value::Name(name.into());
    }
    let mut array: Array = table.into();
    array.access = Access::ReadOnly;
    array
}

fn standard_encoding() -> Array {
    const EXTRA: &[(usize, &str)] = &[
        (161, "exclamdown"), (162, "cent"), (163, "sterling"), (164, "fraction"), (165, "yen"),
        (166, "florin"), (167, "section"), (168, "currency"), (169, "quotesingle"),
        (170, "quotedblleft"), (171, "guillemotleft"), (172, "guilsinglleft"),
        (173, "guilsinglright"), (174, "fi"), (175, "fl"), (177, "endash"), (178, "dagger"),
        (179, "daggerdbl"), (180, "periodcentered"), (182, "paragraph"), (183, "bullet"),
        (184, "quotesinglbase"), (185, "quotedblbase"), (186, "quotedblright"),
        (187, "guillemotright"), (188, "ellipsis"), (189, "perthousand"), (191, "questiondown"),
        (193, "grave"), (194, "acute"), (195, "circumflex"), (196, "tilde"), (197, "macron"),
        (198, "breve"), (199, "dotaccent"), (200, "dieresis"), (202, "ring"), (203, "cedilla"),
        (205, "hungarumlaut"), (206, "ogonek"), (207, "caron"), (208, "emdash"), (225, "AE"),
        (227, "ordfeminine"), (232, "Lslash"), (233, "Oslash"), (234, "OE"),
        (235, "ordmasculine"), (241, "ae"), (245, "dotlessi"), (248, "lslash"), (249, "oslash"),
        (250, "oe"), (251, "germandbls"),
    ];
    encoding_array(EXTRA, false)
}

fn iso_latin1_encoding() -> Array {
    const EXTRA: &[(usize, &str)] = &[
        (144, "dotlessi"), (145, "grave"), (146, "acute"), (147, "circumflex"), (148, "tilde"),
        (149, "macron"), (150, "breve"), (151, "dotaccent"), (152, "dieresis"), (154, "ring"),
        (155, "cedilla"), (157, "hungarumlaut"), (158, "ogonek"), (159, "caron"), (160, "space"),
        (161, "exclamdown"), (162, "cent"), (163, "sterling"), (164, "currency"), (165, "yen"),
        (166, "brokenbar"), (167, "section"), (168, "dieresis"), (169, "copyright"),
        (170, "ordfeminine"), (171, "guillemotleft"), (172, "logicalnot"), (173, "hyphen"),
        (174, "registered"), (175, "macron"), (176, "degree"), (177, "plusminus"),
        (178, "twosuperior"), (179, "threesuperior"), (180, "acute"), (181, "mu"),
        (182, "paragraph"), (183, "periodcentered"), (184, "cedilla"), (185, "onesuperior"),
        (186, "ordmasculine"), (187, "guillemotright"), (188, "onequarter"), (189, "onehalf"),
        (190, "threequarters"), (191, "questiondown"), (192, "Agrave"), (193, "Aacute"),
        (194, "Acircumflex"), (195, "Atilde"), (196, "Adieresis"), (197, "Aring"), (198, "AE"),
        (199, "Ccedilla"), (200, "Egrave"), (201, "Eacute"), (202, "Ecircumflex"),
        (203, "Edieresis"), (204, "Igrave"), (205, "Iacute"), (206, "Icircumflex"),
        (207, "Idieresis"), (208, "Eth"), (209, "Ntilde"), (210, "Ograve"), (211, "Oacute"),
        (212, "Ocircumflex"), (213, "Otilde"), (214, "Odieresis"), (215, "multiply"),
        (216, "Oslash"), (217, "Ugrave"), (218, "Uacute"), (219, "Ucircumflex"),
        (220, "Udieresis"), (221, "Yacute"), (222, "Thorn"), (223, "germandbls"),
        (224, "agrave"), (225, "aacute"), (226, "acircumflex"), (227, "atilde"),
        (228, "adieresis"), (229, "aring"), (230, "ae"), (231, "ccedilla"), (232, "egrave"),
        (233, "eacute"), (234, "ecircumflex"), (235, "edieresis"), (236, "igrave"),
        (237, "iacute"), (238, "icircumflex"), (239, "idieresis"), (240, "eth"), (241, "ntilde"),
        (242, "ograve"), (243, "oacute"), (244, "ocircumflex"), (245, "otilde"),
        (246, "odieresis"), (247, "divide"), (248, "oslash"), (249, "ugrave"), (250, "uacute"),
        (251, "ucircumflex"), (252, "udieresis"), (253, "yacute"), (254, "thorn"),
        (255, "ydieresis"),
    ];
    encoding_array(EXTRA, true)
}

#[derive(Clone)]
struct Page {
    matrix: [f64; 6],
    clips: Vec<(Vec<Segment>, bool)>,
    corners: [(f64, f64); 4],
    /// The page of a figure, not the one that TeX's text is on.
    figure: bool,
    /// showpage ended the page of a figure.
    done: bool,
    /// Something was painted with a pattern, which the preview leaves out.
    patterns: bool,
}
impl Default for Page {
    fn default() -> Self {
        Self {
            matrix: Graphics::default().matrix,
            clips: vec![],
            corners: [(0., 0.), (612., 0.), (612., 792.), (0., 792.)].map(|(x, y)| (x * EPS_PIXELS, y * EPS_PIXELS)),
            figure: false,
            done: false,
            patterns: false,
        }
    }
}

/// A figure or a drawing that took long. Every edit writes the whole document again,
/// so without this a slow one would hold up each of them.
struct Drawn {
    /// The special, a hash of all else that it depends on, and what the interpreter numbers its resources by.
    key: (String, u64, usize, Vec<(String, f64, f64)>),
    /// Files probed via `load` while drawing, keyed by path and content hash.
    reads: BTreeMap<String, Option<u64>>,
    at: (f64, f64),
    output: String,
    result: Result<(), String>,
    shadings: Vec<shading::Shading>,
    alphas: Vec<(String, f64, f64)>,
    random: u64,
}
static DRAWN: std::sync::Mutex<Vec<Drawn>> = std::sync::Mutex::new(Vec::new());
/// What takes less is simply drawn again.
const SLOW: std::time::Duration = std::time::Duration::from_millis(1);
fn hash(values: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::hash::DefaultHasher::new();
    values.hash(&mut hasher);
    hasher.finish()
}

pub struct Interpreter {
    stack: Vec<Value>,
    dicts: Vec<Dict>,
    system: Dict,
    user: Dict,
    graphics: Graphics,
    saved: Vec<Graphics>,
    output: String,
    budget: usize,
    deadline: Option<std::time::Instant>,
    /// A limit was hit: no `stopped` may catch the error.
    fatal: bool,
    /// The box of the page (user space of the special) and what initmatrix, initclip and clippath go back to.
    page: Page,
    /// How many shadings and saves belong to earlier specials.
    prior_shadings: usize,
    /// Depth of `stopped`: only there does anybody see the operands an error leaves.
    catching: usize,
    /// errordict, and whether the program ever wrote into it.
    errors: Dict,
    handlers: bool,
    /// The error on its way to the next `stopped` has had its handler.
    raised: bool,
    /// A handler of the program runs. An error in it gets no other one.
    handling: bool,
    /// Where the current file stood when it was closed.
    closed_at: Option<usize>,
    /// Width a Type 3 glyph procedure gave to setcachedevice or setcharwidth.
    glyph_width: (f64, f64),
    /// The font of the string while cshow makes a font in it the current one.
    root_font: Option<Dict>,
    /// Collects the shapes of Type 3 glyphs for charpath.
    glyph_path: Option<Vec<Segment>>,
    depth: usize,
    /// Bytes that running operators keep outside the PostScript objects.
    held: usize,
    exit: bool,
    x: f64,
    y: f64,
    alphas: Vec<(String, f64, f64)>,
    headers: std::collections::BTreeSet<String>,
    /// The dictionaries that are open on a new page: a header may leave its own open.
    open_dicts: Vec<Dict>,
    /// xdvipdfmx forgets with each page what `PST:` defined on it. With the `state` of its start.
    page_save: Option<(u64, u64)>,
    /// A hash of all that was done so far and that a drawing may depend on.
    state: u64,
    random: u64,
    /// The commands of the DVI file so far.
    pub commands: u64,
    /// The last `pst:` special, as a command, and the random number it left: those that
    /// follow each other at once are one job.
    drawing: (u64, u64),
    /// xdvipdfmx cuts nothing by a clip without a path, which `pscharclip` sets, but
    /// keeps it for the next special that has to do with Ghostscript.
    empty_clip: bool,
    /// The last drawing that such a clip hid, as a command.
    hidden: u64,
    fonts: BTreeMap<String, Rc<fonts::Font>>,
    /// Fonts without a file.
    missing_fonts: std::collections::BTreeSet<String>,
    /// Those that text was set in Courier for, and whether that is reported.
    unlike_fonts: BTreeMap<String, bool>,
    /// Outlines of the fonts that programs define, by the address of their glyphs.
    embedded: BTreeMap<usize, fonts::Embedded>,
    dvi_global: bool,
    /// `ps:` rotation special emitted by `dvips.def` counts angles in TeX's y-down axes.
    tex_axes: bool,
    /// No special but figures ran, so nothing outside a figure changes what it draws.
    only_figures: bool,
    /// What setpagedevice starts a page with, and the size that the page has
    /// before; None where the operator has no effect.
    new_page: Option<(Graphics, (f64, f64))>,
    /// Stop at the first mark: only the page size is wanted.
    probing: bool,
    /// The PDF form that takes the place of the next figure, and its size.
    pub form: Option<(String, f64, f64)>,
    /// Whether such a form has come up for the figure in work, which then stops.
    pub form_ready: Option<Box<dyn Fn() -> bool>>,
    current_file: Option<File>,
    shadings: Vec<shading::Shading>,
    /// The CIE-based colour spaces this special has selected, which take long to
    /// work out and which some programs select before every word.
    spaces: Vec<(Array, color::Space, String)>,
    vm: vm::Vm,
    global: Dict,
    executing: Vec<Array>,
    loader: Option<*mut dyn FnMut(&str) -> Option<Vec<u8>>>,
    pending_filters: BTreeMap<usize, PendingFilter>,
}
impl Interpreter {
    pub fn new() -> Self {
        let system = Rc::new(RefCell::new(Entries::default()));
        let user = Rc::new(RefCell::new(Entries::default()));
        let global = Rc::new(RefCell::new(Entries::default()));
        let dicts = vec![system.clone(), global.clone(), user.clone()];
        let mut s = Self {
            stack: vec![],
            dicts: dicts.clone(),
            system,
            user,
            graphics: Graphics::default(),
            saved: vec![],
            output: String::new(),
            budget: 0,
            deadline: None,
            fatal: false,
            page: Page::default(),
            prior_shadings: 0,
            catching: 0,
            errors: Default::default(),
            handlers: false,
            raised: false,
            handling: false,
            closed_at: None,
            glyph_width: (0., 0.),
            root_font: None,
            glyph_path: None,
            depth: 0,
            held: 0,
            exit: false,
            x: 0.,
            y: 0.,
            alphas: vec![],
            headers: Default::default(),
            open_dicts: dicts,
            page_save: None,
            state: 0,
            random: 1,
            commands: 0,
            drawing: (0, 1),
            empty_clip: false,
            hidden: 0,
            fonts: BTreeMap::new(),
            missing_fonts: Default::default(),
            unlike_fonts: BTreeMap::new(),
            embedded: BTreeMap::new(),
            dvi_global: false,
            tex_axes: false,
            only_figures: true,
            new_page: None,
            probing: false,
            form: None,
            form_ready: None,
            current_file: None,
            shadings: Vec::new(),
            spaces: Vec::new(),
            vm: vm::Vm::default(),
            global,
            executing: Vec::new(),
            loader: None,
            pending_filters: BTreeMap::new(),
        };
        let ops="add sub mul div idiv mod neg abs sqrt exp ln log sin cos atan floor ceiling round truncate cvi cvr dup exch pop copy index roll clear count mark cleartomark counttomark [ ] << >> dict begin end def store load where known currentdict get put getinterval putinterval length array string aload astore forall repeat for loop exit if ifelse exec bind cvx cvlit xcheck type eq ne lt le gt ge and or xor not bitshift true false null matrix currentmatrix defaultmatrix setmatrix concat translate scale rotate transform dtransform itransform idtransform concatmatrix invertmatrix newpath moveto lineto rmoveto rlineto curveto rcurveto closepath currentpoint arc arcn arct arcto gsave grestore grestoreall save restore stroke fill eofill clip eoclip initclip rectfill rectstroke rectclip pathbbox pathforall flattenpath setgray currentgray setrgbcolor currentrgbcolor setcmykcolor currentcmykcolor sethsbcolor setlinewidth currentlinewidth setlinecap currentlinecap setlinejoin currentlinejoin setmiterlimit currentmiterlimit setdash currentdash setflat currentflat setglobal currentglobal rcheck wcheck gcheck packedarray readonly executeonly noaccess setpacking currentpacking stopped stop print flush flushpage showpage copypage erasepage rand srand rrand realtime usertime setpagedevice currentpagedevice .setopacityalpha .setfillconstantalpha .setstrokeconstantalpha .setshapealpha .setalphaisshape token makepattern setpattern";
        for op in ops.split_whitespace() {
            s.system
                .borrow_mut()
                .insert(op.into(), Value::Op(op.into()));
        }
        for op in "shfill image imagemask colorimage setcolorspace currentcolorspace setcolor currentcolor filter currentfile read readstring readhexstring readline closefile bytesavailable resetfile fileposition setfileposition".split_whitespace() {
            s.system.borrow_mut().insert(op.into(), Value::Op(op.into()));
        }
        for op in "findfont selectfont scalefont makefont setfont currentfont definefont undefinefont stringwidth show ashow widthshow awidthshow charpath".split_whitespace() {
            s.system.borrow_mut().insert(op.into(), Value::Op(op.into()));
        }
        for op in operators::names() {
            s.system.borrow_mut().insert(op.into(), Value::Op(op.into()));
        }
        for name in operators::PROCEDURES.iter().copied().chain(operators::PAPERS.iter().map(|(name, _)| *name)) {
            s.system.borrow_mut().insert(name.into(), Value::Proc(vec![Value::Op(name)].into()));
        }
        s.system.borrow_mut().insert("errordict".into(), Value::Dict(s.errors.clone()));
        for name in ["statusdict", "$error", operators::RESOURCES, operators::INTERNAL] {
            s.system.borrow_mut().insert(name.into(), Value::Dict(Default::default()));
        }
        // Files for a printer have job commands around the program and in it.
        for (name, program) in [("\u{4}", &b""[..]), ("\u{1b}", b""), ("@PJL", b"currentfile 1024 string readline pop pop")] {
            let program = Reader { bytes: program, pos: 0, one: false }.values(None).unwrap();
            s.system.borrow_mut().insert(name.into(), Value::Proc(program.into()));
        }
        if let Some(Value::Dict(resources)) = s.system.borrow().get(operators::RESOURCES) {
            resources.borrow_mut().insert("ProcSet".into(), composite::procsets());
        }
        s.system.borrow_mut().extend([
            ("systemdict".into(), Value::Dict(s.system.clone())),
            ("userdict".into(), Value::Dict(s.user.clone())),
            ("globaldict".into(), Value::Dict(s.global.clone())),
            ("languagelevel".into(), Value::Number(3.)),
            ("revision".into(), Value::Number(1000.)),
            // Programs of Adobe and Microsoft use what they expect from this version of
            // PostScript; it is that of Ghostscript.
            ("version".into(), Value::String(b"3010".to_vec().into())),
            ("product".into(), Value::String(PRODUCT.to_vec().into())),
        ]);
        if let Some(Value::Dict(status)) = s.system.borrow().get("statusdict") {
            let mut status = status.borrow_mut();
            let proc_from = |program: &[u8]| {
                Value::Proc(Reader { bytes: program, pos: 0, one: false }.values(None).unwrap().into())
            };
            status.extend([
                ("product".into(), Value::String(PRODUCT.to_vec().into())),
                ("processcolors".into(), Value::Number(4.)),
                ("revision".into(), Value::Number(1000.)),
                ("ramsize".into(), Value::Number(4_194_304.)),
                ("hardwareiomode".into(), Value::Number(0.)),
                ("softwareiomode".into(), Value::Number(0.)),
                ("dosysstart".into(), Value::Bool(false)),
                ("allowjobreset".into(), Value::Bool(true)),
                ("defaultpaperfamily".into(), Value::Number(0.)),
                ("defaultpapertray".into(), Value::Number(0.)),
                ("defaulttrayswitch".into(), Value::Bool(false)),
                ("paperfamily".into(), Value::Number(0.)),
                ("papertray".into(), Value::Number(1.)),
                ("trayswitch".into(), Value::Bool(false)),
                ("appletalktype".into(), Value::String(b"LaserWriter".to_vec().into())),
                ("dostartpage".into(), Value::Bool(true)),
                ("jobname".into(), Value::String(Vec::new().into())),
                ("jobtimeout".into(), Value::Number(0.)),
                ("manualfeed".into(), Value::Bool(false)),
                ("manualfeedtimeout".into(), Value::Number(60.)),
                ("pagetype".into(), Value::Number(0.)),
                ("prefeed".into(), Value::Bool(false)),
                ("waittimeout".into(), Value::Number(300.)),
                ("buildtime".into(), Value::Number(0.)),
                ("byteorder".into(), Value::Bool(false)),
                ("realformat".into(), Value::String(b"IEEE".to_vec().into())),
                (".password".into(), Value::Number(0.)),
                (".topmargin".into(), Value::Number(0.)),
                (".leftmargin".into(), Value::Number(0.)),
                (".printername".into(), Value::String(PRODUCT.to_vec().into())),
                (".timeouts".into(), Value::Array(vec![Value::Number(0.), Value::Number(60.), Value::Number(30.)].into())),
                (".idlefonts".into(), Value::Array(Vec::new().into())),
            ]);
            for &paper in operators::STATUS_TRAYS {
                status.insert(format!("{paper}tray").into(), Value::Proc(vec![Value::Word(paper.into())].into()));
            }
            for (name, program) in [
                // width height shift orientation; dvips asks for its paper with it. In
                // Ghostscript 1 is the orientation of the page as it comes.
                ("setpageparams", &b"exch pop 3 1 roll 2 index 2 mod 1 ne {exch} if 2 array astore exch 1 xor \
                    << 3 1 roll /Orientation exch /PageSize 4 -1 roll >> setpagedevice"[..]),
                ("setpage", b"1 ne {exch} if 2 array astore << /PageSize 3 -1 roll >> setpagedevice"),
                ("setpagetype", b"dup 0 eq 1 index 1 eq or { statusdict exch /pagetype exch put letter } { pop } ifelse"),
                ("pageparams", b"currentpagedevice /PageSize get aload pop 0 1"),
                ("pagemargin", b"0"),
                ("setpagemargin", b"pop"),
                ("setresolution", b"dup 2 array astore << /HWResolution 3 -1 roll >> setpagedevice"),
                ("setduplexmode", b"<< /Duplex 3 -1 roll >> setpagedevice"),
                ("settumble", b"pop"),
                ("sethardwareiomode", b"pop"),
                ("setsoftwareiomode", b"pop"),
                ("setdosysstart", b"pop"),
                ("setallowjobreset", b"pop"),
                ("setdefaultpaperfamily", b"pop"),
                ("setdefaultpapertray", b"pop"),
                ("setdefaulttrayswitch", b"pop"),
                ("setpapertray", b"statusdict exch /papertray exch put"),
                ("setdostartpage", b"statusdict exch /dostartpage exch put"),
                ("setjobtimeout", b"statusdict exch /jobtimeout exch put"),
                ("setmargins", b"statusdict exch /.leftmargin exch put statusdict exch /.topmargin exch put"),
                ("margins", b"statusdict /.topmargin get statusdict /.leftmargin get"),
                ("setdefaulttimeouts", b"statusdict /.timeouts get astore pop"),
                ("defaulttimeouts", b"statusdict /.timeouts get aload pop"),
                ("checkpassword", b"statusdict /.password get eq"),
                ("setpassword", b"exch statusdict /checkpassword get exec { statusdict exch /.password exch put true } { pop false } ifelse"),
                ("diskonline", b"false"),
                ("diskstatus", b"10240 2097152"),
                ("eescratch", b"pop 0"),
                ("seteescratch", b"pop pop"),
                ("idlefonts", b"mark statusdict /.idlefonts get aload pop"),
                ("setidlefonts", b"] statusdict exch /.idlefonts exch put"),
                ("pagecount", b"4711"),
                ("pagestackorder", b"false"),
                ("printererror", b"pop pop"),
                ("printername", b"statusdict /.printername get exch copy"),
                ("setprintername", b"dup length string copy statusdict exch /.printername exch put"),
                ("sccbatch", b"pop 9600 0"),
                ("sccinteractive", b"pop 9600 0"),
                ("setsccbatch", b"pop pop pop"),
                ("setsccinteractive", b"pop pop pop"),
            ] {
                status.insert(name.into(), proc_from(program));
            }
        }
        if let Some(Value::Dict(error)) = s.system.borrow().get("$error") {
            error.borrow_mut().insert("newerror".into(), Value::Bool(false));
        }
        s.errors.borrow_mut().extend(
            operators::ERRORS.split_whitespace().map(|e| (e.into(), Value::Proc(vec![Value::Op("stop")].into()))),
        );
        let font_dir = Rc::new(RefCell::new(Entries::default()));
        s.system.borrow_mut().insert("FontDirectory".into(), Value::Dict(font_dir.clone()));
        s.system.borrow_mut().insert("GlobalFontDirectory".into(), Value::Dict(font_dir.clone()));
        s.system.borrow_mut().insert("SharedFontDirectory".into(), Value::Dict(font_dir));
        let std_enc = Value::Array(standard_encoding());
        let iso_enc = Value::Array(iso_latin1_encoding());
        s.system.borrow_mut().insert("StandardEncoding".into(), std_enc.clone());
        s.system.borrow_mut().insert("ISOLatin1Encoding".into(), iso_enc.clone());
        let sd = Rc::new(RefCell::new(Entries::default()));
        sd.borrow_mut()
            .insert("normalscale".into(), Value::Proc(vec![].into()));
        s.user.borrow_mut().insert("SDict".into(), Value::Dict(sd));
        s.user.borrow_mut().insert(
            "TeXDict".into(),
            Value::Dict(Rc::new(RefCell::new(Entries::default()))),
        );
        s.vm.set_space(&Value::Dict(s.system.clone()),true);
        s.vm.set_space(&std_enc, true);
        s.vm.set_space(&iso_enc, true);
        s.vm.set_space(&Value::Dict(s.global.clone()),true);
        s.vm.set_space(&Value::Dict(s.user.clone()),false);
        s.vm.restrict(&mut Value::Dict(s.system.clone()),Access::ReadOnly).unwrap();
        s
    }
    pub fn opacity_resources(&self) -> Vec<(String, f64, f64)> {
        self.alphas.clone()
    }
    /// Where a special left the coordinates, in points of the page.
    pub fn text_matrix(&self) -> [f64; 6] {
        self.graphics.matrix.map(|v| v * UNIT)
    }
    /// The colour operators that a special left; empty for a pattern.
    pub fn text_color(&self) -> &str {
        &self.graphics.color
    }
    /// A box that TeX clips or turns keeps to itself what specials in it do to the
    /// graphics. Returns what `end_box` needs, or None before the first of them.
    pub fn begin_box(&mut self) -> Option<usize> {
        let saved = self.saved.len();
        (!self.only_figures && self.special("PST: gsave", 0., 0., |_| None).is_ok()).then_some(saved)
    }
    pub fn end_box(&mut self, saved: usize) {
        self.state = hash((self.state, saved));
        self.saved.truncate(saved + 1);
        if self.saved.len() > saved {
            self.graphics = self.saved.pop().unwrap();
        }
    }
    pub fn transform(&mut self, m: [f64; 6]) {
        self.state = hash((self.state, m.map(f64::to_bits)));
        self.graphics.matrix = multiply(self.graphics.matrix, m);
    }
    pub fn clips(&self) -> usize {
        self.graphics.clips.len()
    }
    /// The clips after the first `known` ones as page content.
    pub fn clips_behind(&self, known: usize, m: [f64; 6]) -> String {
        let m = multiply(m, [UNIT, 0., 0., UNIT, 0., 0.]);
        let mut content = String::new();
        for (path, even) in self.graphics.clips.iter().skip(known) {
            let path = path.iter().map(|segment| segment.transformed(m)).collect::<Vec<_>>();
            content += &format_path(&path, 1.);
            content += if *even { "W* n\n" } else { "W n\n" };
        }
        content
    }
    pub fn begin_page(&mut self) {
        if let Some((save, state)) = self.page_save.take() {
            let _ = self.vm.restore(save, &[]);
            self.state = state;
        }
        self.graphics = Graphics::default();
        self.random = 1;
        self.empty_clip = false;
        self.page_save = Some((self.vm.save(&self.graphics, &[], true), self.state));
        self.saved = vec![self.graphics.clone()];
        self.stack.clear();
        self.dicts.clone_from(&self.open_dicts);
    }
    pub fn recognizes(s: &str) -> bool {
        s.starts_with("header=")
            || s.starts_with("PST:")
            || s.starts_with("pst:")
            || s.starts_with("ps:")
            || s.starts_with('!')
            || s.starts_with('"')
            || s.starts_with("PSfile=")
            || s.starts_with("psfile=")
    }
    pub fn special(
        &mut self,
        s: &str,
        x: f64,
        y: f64,
        mut load: impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<Option<String>, String> {
        let s = s.trim();
        if !Self::recognizes(s) {
            return Ok(None);
        }
        self.output.clear();
        self.budget = MAX_STEPS;
        self.deadline = Some(std::time::Instant::now() + MAX_TIME);
        self.fatal = false;
        self.catching = 0;
        self.prior_shadings = self.shadings.len();
        self.spaces.clear();
        self.x = x;
        self.y = y;
        self.exit = false;
        self.tex_axes = false;
        self.only_figures &= s.starts_with("PSfile=") || s.starts_with("psfile=");
        if let Some(file) = s.strip_prefix("header=") {
            let file = file.trim_matches('"');
            if self.headers.contains(file) {
                return Ok(Some(String::new()));
            }
            let data = load(file).ok_or_else(|| format!("PostScript header not found: {file}"))?;
            // Once is enough for a header that fails, too: every page names it again.
            self.headers.insert(file.into());
            // Only xdvipdfmx has headers, and it runs Ghostscript without -dALLOWPSTRANSPARENCY.
            // pstricks.pro then ignores opacity.
            for name in [".setopacityalpha", ".setshapealpha", ".setfillconstantalpha", ".setstrokeconstantalpha", ".setalphaisshape"] {
                self.system.borrow_mut().remove(name);
            }
            let (dicts, stack) = (self.dicts.len(), self.stack.len());
            let result = self.execute_loaded(&data, &mut load);
            // xdvipdfmx clears `tx@Dict /STV` after loading headers; xdvipdfmx.cfg
            // supplies the 72/72.27 factor via `\pstnodescale` and `NodeScale`.
            if result.is_ok() {
                if let Some(Value::Dict(tx)) = self.lookup("tx@Dict") {
                    let mut tx = tx.borrow_mut();
                    if tx.contains_key("STV") {
                        tx.insert("STV".into(), Value::Proc(vec![].into()));
                    }
                }
            }
            // The pages behind this one have its definitions, too.
            self.vm.forget_saves(0);
            self.state = hash((self.state, file, data));
            self.page_save = self.page_save.map(|_| (self.vm.save(&self.graphics, &[], true), self.state));
            if let Err(e) = result {
                self.output.clear();
                self.stack.truncate(stack);
                self.dicts.truncate(dicts);
                return Err(e);
            }
            self.open_dicts.extend(self.dicts.iter().skip(dicts).cloned());
            return Ok(Some(std::mem::take(&mut self.output)));
        }
        let prior_graphics = self.graphics.clone();
        let prior_saved = self.saved.len();
        let prior_saves = self.vm.saves();
        let prior_dicts = self.dicts.clone();
        let prior_stack = self.stack.len();
        let prior_random = self.random;
        let prior_clips = self.graphics.clips.len();
        let isolated = s.starts_with("pst:")
            || s.starts_with('"')
            || s.starts_with("PSfile=")
            || s.starts_with("psfile=");
        self.dvi_global = s.starts_with("PST:");
        self.tex_axes = s.strip_prefix("ps:").is_some_and(|code| {
            let mut words = code.split_whitespace();
            let starts = ["gsave", "currentpoint", "currentpoint", "translate"]
                .into_iter()
                .all(|expected| words.next() == Some(expected));
            starts && words.collect::<Vec<_>>().windows(2).any(|pair| pair == ["neg", "rotate"])
        });
        // For xdvipdfmx, a drawing has the definitions of headers and `PST:`, not of other drawings.
        let job = isolated.then(|| self.vm.save(&self.graphics, &self.saved, true));
        if isolated {
            if s.starts_with("pst:") {
                // Only the place and the clip of other specials reach the job.
                let Graphics { clips, clip_stack, .. } = prior_graphics.clone();
                self.graphics = Graphics { clips, clip_stack, ..Graphics::default() };
            }
            self.graphics.matrix = multiply(prior_graphics.matrix, [1., 0., 0., 1., x, y]);
            self.graphics.path.clear();
            // DVI PostScript literals enter with a moveto at TeX's current
            // point. rectfill preserves it; a later arc connects to it.
            let origin = transform(prior_graphics.matrix, x, y);
            self.graphics.path.push(Segment::Move(origin.0, origin.1));
            self.graphics.point = Some(origin);
            self.graphics.start = Some(origin);
            self.saved.push(self.graphics.clone());
        } else {
            self.graphics.point = Some(transform(self.graphics.matrix, x, y));
        }
        let result = if s.starts_with("PSfile=") || s.starts_with("psfile=") {
            // The page content moves and cuts a figure like the text around it.
            self.graphics.clips.clear();
            self.random = 1;
            self.eps(s, x, y, &mut load)
        } else {
            let code = if s.starts_with('!') || s.starts_with('"') {
                &s[1..]
            } else {
                s.split_once(':').unwrap().1
            };
            let state = hash((self.state, x.to_bits(), y.to_bits()));
            if isolated {
                if self.commands == self.drawing.0 + 1 {
                    self.random = self.drawing.1;
                }
                let result = self.remembered(s, hash((state, self.random)), x, y, &mut load, |i, load| {
                    i.execute_loaded(code.as_bytes(), &mut |p| load(p))?;
                    i.report_missing_fonts()
                });
                self.drawing = (self.commands, self.random);
                result
            } else {
                self.state = hash((state, s));
                self.execute_loaded(code.as_bytes(), &mut load)
            }
        };
        if let Some((_, saved)) = job.and_then(|job| self.vm.restore(job, &[]).ok()) {
            self.saved = saved;
        }
        if isolated {
            // Each is a job of its own that begins with the `PST:` specials of the page.
            self.random = prior_random;
        }
        if isolated || result.is_err() {
            // TeX's text is placed by the coordinates that a special leaves.
            self.graphics = prior_graphics;
            self.saved.truncate(prior_saved);
            self.vm.forget_saves(prior_saves);
            self.dicts = prior_dicts;
            self.stack.truncate(prior_stack);
        } else if self.dvi_global && !MOVES_TEXT.iter().any(|name| s.contains(name)) {
            self.graphics.matrix = prior_graphics.matrix;
        }
        if self.dvi_global {
            let has_area = |path: &[Segment]| path.iter().any(|segment| matches!(segment, Segment::Line(..) | Segment::Curve(_)));
            if let Some((path, _)) = self.graphics.clips.get(prior_clips) {
                // It takes the next clip along, or hides the next drawing.
                let empty = !has_area(path);
                if empty || self.empty_clip {
                    self.graphics.clips.truncate(prior_clips);
                }
                self.empty_clip = empty;
            }
        } else if s.starts_with("pst:") && (self.empty_clip || self.hidden > 0 && self.hidden + 1 == self.commands) {
            self.output.clear();
            (self.empty_clip, self.hidden) = (false, self.commands);
        }
        self.new_page = None;
        if let Err(e) = result {
            if self.stopped_for_form() {
                self.output.clear();
                self.shadings.truncate(self.prior_shadings);
            }
            // What was drawn so far stays in `output`; see `take_partial`.
            return Err(format!("embedded PostScript: {e}"));
        }
        Ok(Some(std::mem::take(&mut self.output)))
    }
    /// The finished part of the drawing after `special` returned an error.
    /// Every operator writes a balanced `q ... Q`, so it can be used as it is.
    pub fn take_partial(&mut self) -> String {
        std::mem::take(&mut self.output)
    }
    /// Whether an error may come from giving way to the form of the figure.
    pub fn stopped_for_form(&self) -> bool {
        self.form_ready.as_ref().is_some_and(|ready| ready())
    }
    /// The file of a PSfile special and the options behind it.
    pub fn figure_file(s: &str) -> Result<(&str, &str), String> {
        let rest = s.split_once('=').unwrap().1;
        Ok(if let Some(rest) = rest.strip_prefix('"') {
            let i = rest.find('"').ok_or("syntaxerror: EPS filename")?;
            (&rest[..i], &rest[i + 1..])
        } else {
            let i = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..i], &rest[i..])
        })
    }
    fn eps(
        &mut self,
        s: &str,
        x: f64,
        y: f64,
        load: &mut impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<(), String> {
        let (file, args) = Self::figure_file(s)?;
        if self.form.is_some() {
            return self.draw_eps(&[], args, x, y, load);
        }
        let bytes = load(file).ok_or_else(|| format!("EPS file not found: {file}"))?;
        if !self.only_figures {
            return self.draw_eps(&bytes, args, x, y, load);
        }
        self.remembered(s, hash(&bytes), x, y, load, |i, load| {
            i.draw_eps(&bytes, args, x, y, &mut |p| load(p))
        })
    }
    /// Draw, or take what the same drawing came to the last time.
    fn remembered(
        &mut self,
        s: &str,
        content_hash: u64,
        x: f64,
        y: f64,
        load: &mut impl FnMut(&str) -> Option<Vec<u8>>,
        draw: impl FnOnce(&mut Self, &mut dyn FnMut(&str) -> Option<Vec<u8>>) -> Result<(), String>,
    ) -> Result<(), String> {
        let key = (s.to_string(), content_hash, self.shadings.len(), self.alphas.clone());
        let drawn = || DRAWN.lock().unwrap_or_else(|e| e.into_inner());
        let mut probed = BTreeMap::<String, Option<u64>>::new();
        if let Some(known) = drawn().iter().find(|known| {
            known.key == key
                && known.reads.iter().all(|(path, expected)| {
                    let actual = *probed
                        .entry(path.clone())
                        .or_insert_with(|| load(path).map(|bytes| hash(&bytes)));
                    actual == *expected
                })
        }) {
            self.output += &format!("q\n1 0 0 1 {:.6} {:.6} cm\n", x - known.at.0, y - known.at.1);
            self.output += &known.output;
            self.output += "Q\n";
            self.shadings.extend(known.shadings.iter().cloned());
            self.alphas.clone_from(&known.alphas);
            self.random = known.random;
            return known.result.clone();
        }
        let mut reads = BTreeMap::new();
        let mut recording_load = |path: &str| {
            let bytes = load(path);
            reads
                .entry(path.to_string())
                .or_insert_with(|| bytes.as_ref().map(|b| hash(b)));
            bytes
        };
        let start = std::time::Instant::now();
        let result = draw(self, &mut recording_load);
        if start.elapsed() > SLOW && !self.stopped_for_form() {
            let mut drawn = drawn();
            // The memory of one special is enough for all that are kept.
            while drawn.iter().map(|known| known.output.len()).sum::<usize>() + self.output.len() > MAX_MEMORY && !drawn.is_empty() {
                drawn.remove(0);
            }
            drawn.push(Drawn {
                at: (x, y),
                output: self.output.clone(),
                result: result.clone(),
                shadings: self.shadings[key.2..].to_vec(),
                alphas: self.alphas.clone(),
                random: self.random,
                reads,
                key,
            });
        }
        result
    }
    fn draw_eps(
        &mut self,
        bytes: &[u8],
        args: &str,
        x: f64,
        y: f64,
        load: &mut impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<(), String> {
        let mut opts = BTreeMap::new();
        for word in args.split_whitespace() {
            if let Some((k, v)) = word.split_once('=') {
                if let Ok(v) = v.parse::<f64>() {
                    opts.insert(k, v);
                }
            }
        }
        let epstopdf = args.split_whitespace().any(|w| w == "epstopdf");
        let bytes = postscript_part(bytes);
        let program = without_job_commands(bytes);
        let (first, (width, height)) = match &self.form {
            Some((_, width, height)) => ([0., 0., *width, *height], (*width, *height)),
            None => {
                let first = first_page(if epstopdf { program } else { bytes }, epstopdf);
                (first, page_size(program, first, epstopdf))
            }
        };
        // The box that the special gives is relative to the lower left of the page.
        let l = opts.get("llx").copied().unwrap_or(0.);
        let b = opts.get("lly").copied().unwrap_or(0.);
        let r = opts.get("urx").copied().unwrap_or(width);
        let t = opts.get("ury").copied().unwrap_or(height);
        if r <= l || t <= b {
            return Err("rangecheck: EPS bounding box".into());
        }
        // Either of rwi and rhi alone scales both directions.
        let rw = opts.get("rwi").map(|v| v / 10. / (r - l));
        let rh = opts.get("rhi").map(|v| v / 10. / (t - b));
        let sx = rw
            .or(rh)
            .or_else(|| opts.get("hscale").map(|v| v / 100.))
            .unwrap_or(1.);
        let sy = rh
            .or(rw)
            .or_else(|| opts.get("vscale").map(|v| v / 100.))
            .unwrap_or(sx);
        let angle = opts.get("angle").copied().unwrap_or(0.).to_radians();
        let rot = [
            angle.cos(),
            angle.sin(),
            -angle.sin(),
            angle.cos(),
            x + opts.get("hoffset").copied().unwrap_or(0.),
            y + opts.get("voffset").copied().unwrap_or(0.),
        ];
        let m = multiply(rot, [sx, 0., 0., sy, -l * sx, -b * sy]);
        // Many programs round positions and line widths to device pixels, so
        // the figure sees a device with the 720 dpi of Ghostscript's PDF output.
        let m = m.map(|v| v * EPS_PIXELS);
        self.graphics.matrix = multiply(m, [1., 0., 0., 1., -first[0], -first[1]]);
        self.graphics.path.clear();
        self.graphics.point = None;
        // Nothing outside of its page gets into the PDF that TeX includes.
        let clip = args.split_whitespace().any(|w| w == "clip");
        let (left, bottom) = if clip { (l.max(0.), b.max(0.)) } else { (0., 0.) };
        let (right, top) = if clip { (r.min(width), t.min(height)) } else { (width, height) };
        let corner = |x: f64, y: f64| transform(m, x.max(left), y.max(bottom));
        let corners = [corner(left, bottom), corner(right, bottom), corner(right, top), corner(left, top)];
        let mut path = vec![Segment::Move(corners[0].0, corners[0].1)];
        path.extend(corners[1..].iter().map(|p| Segment::Line(p.0, p.1)));
        path.push(Segment::Close);
        self.graphics.clips.push((path, false));
        self.page = Page {
            matrix: self.graphics.matrix,
            clips: self.graphics.clips.clone(),
            corners,
            figure: true,
            done: false,
            patterns: false,
        };
        if let Some((name, ..)) = self.form.take() {
            self.image_begin(m);
            self.output += &format!("/{name} Do\nQ\n");
            return Ok(());
        }
        // A new page has its origin where the first one has its lower left corner.
        let page = Graphics { matrix: m, start: None, ..self.graphics.clone() };
        self.new_page = Some((page, (first[2] - first[0], first[3] - first[1])));
        // Each figure is a job of its own: neither its definitions nor an
        // unmatched save or grestore reaches the text and the next figure.
        let job = self.vm.save(&self.graphics, &self.saved, true);
        self.saved.push(self.graphics.clone());
        let result = self.execute_loaded(program, load);
        if self.fatal && self.output.len() > MAX_PARTIAL {
            // Up to the end of an operator's `q ... Q`.
            let kept = &self.output.as_bytes()[..MAX_PARTIAL];
            let end = kept.windows(3).rposition(|w| w == b"\nQ\n").map_or(0, |at| at + 3);
            self.output.truncate(end);
        }
        let page = std::mem::take(&mut self.page);
        if let Ok((graphics, saved)) = self.vm.restore(job, &[]) {
            self.graphics = graphics;
            self.saved = saved;
        }
        if !page.done {
            result?;
        }
        if page.patterns {
            return Err("pattern fills are left out".into());
        }
        self.report_missing_fonts()
    }
    fn execute_loaded(
        &mut self,
        bytes: &[u8],
        load: &mut impl FnMut(&str) -> Option<Vec<u8>>,
    ) -> Result<(), String> {
        let bytes = &*fonts::strip_pfb(bytes);
        let file:File = Rc::new(RefCell::new((bytes.to_vec(), 0))).into();
        self.vm.set_space(&Value::File(file.clone()),false);
        let dyn_load: &mut dyn FnMut(&str) -> Option<Vec<u8>> = load;
        // Erase the stack-local closure lifetime strictly for the duration of
        // this synchronous call; `ExecGuard` restores `loader` and `current_file` on drop.
        let erased: *mut (dyn FnMut(&str) -> Option<Vec<u8>> + 'static) =
            unsafe { std::mem::transmute(dyn_load as *mut dyn FnMut(&str) -> Option<Vec<u8>>) };
        struct ExecGuard<'a> {
            interp: &'a mut Interpreter,
            previous_file: Option<File>,
            previous_loader: Option<*mut dyn FnMut(&str) -> Option<Vec<u8>>>,
        }
        impl Drop for ExecGuard<'_> {
            fn drop(&mut self) {
                self.interp.loader = self.previous_loader;
                self.interp.current_file = self.previous_file.take();
            }
        }
        let previous_file = self.current_file.replace(file.clone());
        let previous_loader = self.loader.replace(erased);
        (self.raised, self.handling) = (false, false);
        let mut guard = ExecGuard {
            interp: self,
            previous_file,
            previous_loader,
        };
        guard.interp.run_file(&file)
    }
    /// Execute the current file from where it stands to its end.
    fn run_file(&mut self, file: &File) -> Result<(), String> {
        loop {
            let (tokens, position) = {
                let data = file.borrow();
                let mut reader = Reader { bytes: &data.0, pos: data.1, one: true };
                (self.immediate(reader.values_delim(None)?), reader.pos)
            };
            file.borrow_mut().1 = position;
            if tokens.is_empty() { break; }
            self.exec_procedure(&tokens.into())?;
            if std::mem::take(&mut self.exit) {
                return Err("invalidexit".into());
            }
        }
        Ok(())
    }
    /// Names written `//name` stand for their value at the time they are read.
    fn immediate(&self, mut tokens: Vec<Value>) -> Vec<Value> {
        for token in &mut tokens {
            match token {
                Value::Word(name) if name.starts_with("//") => {
                    // An unknown name stays, and is reported when it is executed.
                    if let Some(value) = self.lookup(&name[2..]) {
                        *token = value;
                    }
                }
                Value::Proc(p) => {
                    let inner = p.borrow().to_vec();
                    *token = Value::Proc(self.immediate(inner).into());
                }
                _ => {}
            }
        }
        tokens
    }
    fn load_font_by_name(&mut self, name: &str) -> Result<bool, String> {
        if self.fonts.contains_key(name) {
            return Ok(true);
        }
        let Some(loader_ptr) = self.loader else {
            return Ok(false);
        };
        let load = |candidate: &str| unsafe { (*loader_ptr)(candidate) };
        let standard = fonts::STANDARD.iter().find(|font| font.name == name);
        let mut data = load(name);
        if let Some(font) = standard {
            data = data.or_else(|| load(&format!("{}.pfb", font.texlive))).or_else(|| load(&format!("{}.otf", font.urw)));
        }
        for ext in ["pfb", "pfa", "otf", "ttf"] {
            if data.is_none() {
                data = load(&format!("{name}.{ext}"));
            }
        }
        if let (None, Some(font)) = (&data, standard) {
            // Ghostscript always has the standard fonts, TeX does not: look where
            // Linux and macOS keep theirs, then take the clones and the Latin
            // Modern of a small TeX Live. All but the last have the same widths.
            let mut files = ["opentype/urw-base35", "urw-base35", "gsfonts"].map(|folder| format!("/usr/share/fonts/{folder}/{}.otf", font.urw)).to_vec();
            if !font.gyre.is_empty() {
                let base = name.split('-').next().unwrap_or(name);
                // The Helvetica of macOS has no narrow faces.
                if !name.contains("Narrow") {
                    files.push(format!("/System/Library/Fonts/{base}.ttc"));
                }
                files.extend([format!("{}.pfb", font.gyre), format!("{}.otf", font.modern)]);
            }
            data = files.iter().find_map(|file| load(file));
        }
        if let Some(data) = data {
            self.fonts.insert(name.into(), Rc::new(fonts::Font::named(data, name)?));
            Ok(true)
        } else {
            Ok(false)
        }
    }
    /// The font that stands for this name, and whether it is one like it.
    fn resolve_font(&mut self, name: &str) -> Result<(String, bool), String> {
        // Text ends a probe, and no font is needed until then.
        if self.probing || !self.missing_fonts.contains(name) && self.load_font_by_name(name)? {
            return Ok((name.into(), true));
        }
        if name.len() <= MAX_FONT_NAME {
            self.missing_fonts.insert(name.into());
        }
        if let Some(alike) = fonts::substitute(name) {
            if self.load_font_by_name(alike)? {
                return Ok((alike.into(), true));
            }
        }
        // Per Adobe PLRM §5.1 / Ghostscript, substitute Courier when an unknown font is requested.
        if name != "Courier" && self.load_font_by_name("Courier")? {
            return Ok(("Courier".into(), false));
        }
        Err(format!("invalidfont: installed font {name} is unavailable"))
    }
    /// Once for each font that nothing like it stands for.
    fn report_missing_fonts(&mut self) -> Result<(), String> {
        let missing = self.unlike_fonts.iter_mut().filter(|(_, reported)| !**reported);
        let names = missing.map(|(name, reported)| { *reported = true; name.as_str() }).collect::<Vec<_>>();
        if names.is_empty() { Ok(()) } else { Err(format!("font not found, Courier stands for it: {}", names.join(", "))) }
    }
    fn execute_bytes(&mut self, b: &[u8]) -> Result<(), String> {
        let mut reader = Reader { bytes: b, pos: 0, one: true };
        loop {
            let tokens = self.immediate(reader.values(None)?);
            if tokens.is_empty() || self.exit {
                return Ok(());
            }
            self.exec_procedure(&tokens.into())?;
        }
    }
    fn fatal<T>(&mut self, message: &str) -> Result<T, String> {
        self.fatal = true;
        Err(format!("limitcheck: {message}"))
    }
    /// Count one step of the program and hold it to its limits.
    fn tick(&mut self) -> Result<(), String> {
        if self.budget == 0 {
            return self.fatal("execution budget");
        }
        if self.probing && !self.output.is_empty() {
            return self.fatal("page size found");
        }
        self.budget -= 1;
        if self.stack.len() > MAX_STACK {
            return Err("stackoverflow".into());
        }
        if self.output.len() > MAX_OUTPUT {
            return self.fatal("size of the drawing");
        }
        let path = self.graphics.path.len() + self.glyph_path.as_ref().map_or(0, Vec::len);
        if path > MAX_MEMORY / std::mem::size_of::<Segment>() {
            return self.fatal("path length");
        }
        if self.vm.full() {
            self.collect()?;
        }
        if self.budget % 64 == 0 {
            self.check_time()?;
        }
        Ok(())
    }
    fn check_time(&mut self) -> Result<(), String> {
        if self.deadline.is_some_and(|end| std::time::Instant::now() > end) {
            return self.fatal("execution time");
        }
        if self.stopped_for_form() {
            return self.fatal("the converted figure is ready");
        }
        Ok(())
    }
    /// Forget dead objects and see how much memory the living ones take.
    fn collect(&mut self) -> Result<(), String> {
        self.pending_filters.retain(|_, filter| filter.target.strong_count() > 0);
        self.embedded.retain(|_, font| font.alive());
        let other = self.held
            + self.stack.iter().map(vm::long_name).sum::<usize>()
            + self.graphics.weight()
            + self.embedded.values().map(fonts::Embedded::weight).sum::<usize>()
            + self.saved.iter().map(Graphics::weight).sum::<usize>()
            + self.shadings[self.prior_shadings.min(self.shadings.len())..]
                .iter()
                .map(shading::Shading::weight)
                .sum::<usize>();
        if self.vm.collect(other) > MAX_MEMORY {
            return self.fatal("memory");
        }
        Ok(())
    }
    /// Execute an object as `exec` does: a procedure runs.
    fn execute(&mut self, v: Value) -> Result<(), String> {
        self.tick()?;
        self.nested(|s| match v {
            Value::Word(name) => match s.resolve(&name) {
                Ok(found) => s.execute(found),
                Err(error) => s.handle(error, Value::Word(name)),
            },
            Value::Op(op) => s.run_operator(op),
            Value::Proc(p) => s.exec_procedure(&p),
            Value::String(Sequence { executable: true, .. }) | Value::File(File { executable: true, .. }) => s.run_text(&v),
            _ => {
                s.vm.track(&v);
                s.stack.push(v);
                Ok(())
            }
        })
    }
    /// All that can run itself again goes through here: the native stack is not endless.
    fn nested(&mut self, run: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        self.depth += 1;
        let result = if self.depth > 256 || stack_is_low() { Err("limitcheck: recursion".into()) } else { run(self) };
        self.depth -= 1;
        result
    }
    /// Run code while so many bytes are in use that no PostScript object holds.
    fn holding<T>(&mut self, bytes: usize, run: impl FnOnce(&mut Self) -> T) -> T {
        self.held += bytes;
        self.vm.allocated += bytes;
        let result = run(self);
        self.held -= bytes;
        result
    }
    fn exec_procedure(&mut self, procedure: &Array) -> Result<(), String> {
        if !procedure.access.executable() {
            return Err("invalidaccess: executable object".into());
        }
        self.executing.push(procedure.clone());
        let length = procedure.borrow().len();
        let mut result = Ok(());
        for i in 0..length {
            // No borrow lasts while a token runs: the procedure may change itself.
            let tokens = procedure.borrow();
            result = match &tokens[i] {
                n @ (Value::Number(_) | Value::Real(_)) => {
                    let n = n.clone();
                    drop(tokens);
                    self.tick().map(|()| self.stack.push(n))
                }
                Value::Op(op) => {
                    let op = *op;
                    drop(tokens);
                    self.tick().and_then(|()| self.run_operator(op))
                }
                Value::Proc(p) => {
                    let p = Value::Proc(p.clone());
                    drop(tokens);
                    self.push_procedure(p)
                }
                Value::Word(name) => {
                    let found = self.resolve(name).map_err(|error| (error, name.clone()));
                    drop(tokens);
                    match found {
                        Ok(found) => self.execute(found),
                        Err((error, name)) => self.handle(error, Value::Word(name)),
                    }
                }
                other => {
                    let other = other.clone();
                    drop(tokens);
                    self.execute(other)
                }
            };
            if result.is_err() || self.exit {
                break;
            }
        }
        self.executing.pop();
        result
    }
    /// A procedure inside another one is data until something executes it.
    fn push_procedure(&mut self, mut v: Value) -> Result<(), String> {
        if self.vm.packing && !self.vm.contains(&v) {
            if let Value::Proc(a) = &mut v {a.packed=true;a.access=Access::ReadOnly;}
        }
        self.vm.track(&v);
        self.stack.push(v);
        Ok(())
    }
    /// Execute what an executable string or file contains.
    fn run_text(&mut self, v: &Value) -> Result<(), String> {
        self.vm.execute(v)?;
        match v {
            Value::String(s) => {
                let program = s.borrow().to_vec();
                self.execute_bytes(&program)
            }
            Value::File(file) => {
                self.materialize_file(file)?;
                let previous = self.current_file.replace(file.clone());
                let result = self.run_file(file);
                self.current_file = previous;
                result
            }
            _ => unreachable!(),
        }
    }
    /// The value of an executable name.
    fn resolve(&self, name: &str) -> Result<Value, String> {
        if self.vm.unreadable_dicts {for dict in &self.dicts {self.vm.read(&Value::Dict(dict.clone()))?;}}
        self.lookup(name).ok_or_else(|| format!("undefined operator {name}"))
    }
    fn lookup(&self, n: &str) -> Option<Value> {
        self.dicts
            .iter()
            .rev()
            .find_map(|d| d.borrow().get(n).cloned())
    }
    fn bind_procedure(&self, value: Value) -> Result<Value, String> {
        self.bind_procedure_depth(value, &mut Vec::new(), &mut Default::default())
    }
    /// `outer` are the procedures around this one, `seen` all that were visited.
    fn bind_procedure_depth(
        &self,
        value: Value,
        outer: &mut Vec<usize>,
        seen: &mut std::collections::BTreeSet<usize>,
    ) -> Result<Value, String> {
        Ok(match value {
            Value::Proc(values) => {
                let address = Rc::as_ptr(&values.data) as usize;
                if outer.len() > MAX_PS_DEPTH || outer.first() == Some(&address) {
                    return Err("limitcheck: bind recursion".into());
                }
                // Procedures inside may well contain each other.
                if values.write().is_ok() && seen.insert(address) {
                    outer.push(address);
                    let source = values.borrow().to_vec();
                    let bound = source
                        .into_iter()
                        .map(|v| {
                            // PLRM: a procedure inside is bound once, then read-only.
                            let mut v = self.bind_procedure_depth(v, outer, seen)?;
                            if let Value::Proc(inner) = &mut v {
                                if inner.access == Access::Unlimited {
                                    inner.access = Access::ReadOnly;
                                }
                            }
                            Ok::<_, String>(v)
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    outer.pop();
                    values.borrow_mut().clone_from_slice(&bound);
                }
                Value::Proc(values)
            }
            Value::Word(name) => match self.lookup(&name) {
                Some(Value::Op(operator)) => Value::Op(operator),
                _ => Value::Word(name),
            },
            other => other,
        })
    }
    /// An operator that the program calls, not one that another operator is made of.
    fn run_operator(&mut self, op: &'static str) -> Result<(), String> {
        self.operator(op).or_else(|error| self.handle(error, Value::Op(op)))
    }
    /// Run the procedure that the program has put into errordict for an error; when
    /// that returns, the program goes on. Without one the error is for `stopped`.
    fn handle(&mut self, error: String, command: Value) -> Result<(), String> {
        if std::mem::replace(&mut self.raised, true) || self.handling || self.fatal {
            return Err(error);
        }
        let handler = self.errors.borrow().get(operators::error_name(&error)).cloned();
        match handler {
            None => return Err(error),
            Some(Value::Proc(p)) if matches!(&p.borrow()[..], [Value::Op("stop")]) => return Err(error),
            Some(handler) => {
                self.stack.push(command);
                (self.raised, self.handling) = (false, true);
                let result = self.execute(handler);
                (self.raised, self.handling) = (result.is_err(), false);
                result
            }
        }
    }
    /// Where the topmost mark is.
    fn mark(&self) -> Result<usize, String> {
        self.stack.iter().rposition(|v| matches!(v, Value::Mark)).ok_or_else(|| "unmatchedmark".into())
    }
    fn pop(&mut self) -> Result<Value, String> {
        self.stack.pop().ok_or_else(|| "stackunderflow".into())
    }
    fn num(&mut self) -> Result<f64, String> {
        self.pop()?.number()
    }
    fn pair(&mut self) -> Result<[f64; 2], String> {
        let b = self.num()?;
        Ok([self.num()?, b])
    }
    fn nums(&mut self, n: usize) -> Result<Vec<f64>, String> {
        let mut v = (0..n).map(|_| self.num()).collect::<Result<Vec<_>, _>>()?;
        v.reverse();
        Ok(v)
    }
    fn pushnum(&mut self, n: f64) -> Result<(), String> {
        self.pushreal(n)?;
        if n.fract() == 0. {
            *self.stack.last_mut().unwrap() = Value::Number(n);
        }
        Ok(())
    }
    fn pushreal(&mut self, n: f64) -> Result<(), String> {
        if !n.is_finite() {
            return Err("undefinedresult: non-finite arithmetic".into());
        }
        self.stack.push(Value::real(n));
        Ok(())
    }
    fn array(&mut self) -> Result<Array, String> {
        if let Value::Array(a) | Value::Proc(a) = self.pop()? {
            a.read()?;Ok(a)
        } else {
            Err("typecheck: array".into())
        }
    }
    fn matrix_value(v: &Value) -> Result<[f64; 6], String> {
        if let Value::Array(a) | Value::Proc(a) = v {
            a.read()?;let a = a.borrow();
            if a.len() == 6 {
                return Ok([
                    a[0].number()?,
                    a[1].number()?,
                    a[2].number()?,
                    a[3].number()?,
                    a[4].number()?,
                    a[5].number()?,
                ]);
            }
        }
        Err("typecheck: matrix".into())
    }
    fn set_array_matrix(&mut self, a: &Array, m: [f64; 6])->Result<(),String> {
        self.vm.touch(&Value::Array(a.clone()));a.write()?;if a.borrow().len()<6{return Err("rangecheck: matrix destination".into());}
        a.borrow_mut()[..6].clone_from_slice(&m.map(Value::exact));Ok(())
    }
    /// Text moves the current point away from the end of the path: a line behind it
    /// starts a new part.
    fn continue_path(&mut self) {
        let end = match self.graphics.path.last() {
            Some(Segment::Move(x, y) | Segment::Line(x, y)) => Some((*x, *y)),
            Some(Segment::Curve(a)) => Some((a[4], a[5])),
            Some(Segment::Close) => self.graphics.start,
            None => return,
        };
        if let Some(point) = self.graphics.point.filter(|_| end != self.graphics.point) {
            self.graphics.path.push(Segment::Move(point.0, point.1));
            self.graphics.start = Some(point);
        }
    }
    fn move_to(&mut self, x: f64, y: f64, line: bool) {
        let (x, y) = transform(self.graphics.matrix, x, y);
        if line {
            self.continue_path();
            self.graphics.path.push(Segment::Line(x, y))
        } else {
            // It takes the place of one that nothing followed: some programs move ten
            // thousand times between `gsave` and `grestore`, which would copy them all.
            if matches!(self.graphics.path.last(), Some(Segment::Move(..))) {
                self.graphics.path.pop();
            }
            self.graphics.path.push(Segment::Move(x, y));
            self.graphics.start = Some((x, y));
        }
        self.graphics.point = Some((x, y));
    }
    fn current(&self) -> Result<(f64, f64), String> {
        let (x, y) = self.graphics.point.ok_or("nocurrentpoint")?;
        Ok(transform(inverse(self.graphics.matrix)?, x, y))
    }
    fn curve(&mut self, a: [f64; 6]) {
        let p = transform(self.graphics.matrix, a[0], a[1]);
        let q = transform(self.graphics.matrix, a[2], a[3]);
        let r = transform(self.graphics.matrix, a[4], a[5]);
        self.continue_path();
        self.graphics
            .path
            .push(Segment::Curve([p.0, p.1, q.0, q.1, r.0, r.1]));
        self.graphics.point = Some(r);
    }
    /// Is there no place to draw on? A clip path without an area lets nothing through.
    fn hidden(&self) -> bool {
        self.graphics.null
            || self.graphics.clips.iter().any(|(path, _)| {
                let b = operators::bounds(operators::points(path));
                b[0] >= b[2] || b[1] >= b[3]
            })
    }
    fn paint(&mut self, op: &str) {
        if let Some(shape) = &mut self.glyph_path {
            if op != "S" {
                shape.append(&mut self.graphics.path);
            }
            self.graphics.path.clear();
            self.graphics.point = None;
            self.graphics.start = None;
            return;
        }
        if self.hidden() {
            self.graphics.path.clear();
            self.graphics.point = None;
            self.graphics.start = None;
            return;
        }
        if self.graphics.color.is_empty() {
            if op == "S" || self.pattern_fill(op == "f*").is_err() {
                self.page.patterns = true;
                self.raised = false;
            }
            self.graphics.path.clear();
            self.graphics.point = None;
            self.graphics.start = None;
            return;
        }
        let scale = (self.graphics.matrix[0] * self.graphics.matrix[3]
            - self.graphics.matrix[1] * self.graphics.matrix[2])
            .abs()
            .sqrt()
            * UNIT;
        self.output += "q\n";
        for (p, even) in &self.graphics.clips {
            self.output += &format_path(p, UNIT);
            self.output += if *even { "W* n\n" } else { "W n\n" };
        }
        self.output += &format!(
            "{}\n{:.6} w\n{} J {} j {:.6} M\n[{}] {:.6} d\n",
            self.graphics.color,
            self.graphics.width * scale,
            self.graphics.cap,
            self.graphics.join,
            self.graphics.miter,
            self.graphics
                .dash
                .iter()
                .map(|d| format!("{:.6}", d * scale))
                .collect::<Vec<_>>()
                .join(" "),
            self.graphics.phase * scale
        );
        self.write_states();
        // A pen under a matrix that stretches one direction more than the other is no circle.
        let m = self.graphics.matrix.map(|v| v / scale * UNIT);
        let round = |a: f64, b: f64| (a - b).abs() < 1e-6;
        let even = round(m[0], m[3]) && round(m[1], -m[2]) || round(m[0], -m[3]) && round(m[1], m[2]);
        match inverse([m[0], m[1], m[2], m[3], 0., 0.]) {
            Ok(back) if op == "S" && scale > 0. && !even => {
                self.output += &format!("{:.9} {:.9} {:.9} {:.9} 0 0 cm\n", m[0], m[1], m[2], m[3]);
                let path = self.graphics.path.iter().map(|s| s.transformed(back)).collect::<Vec<_>>();
                self.output += &format_path(&path, UNIT);
            }
            _ => self.output += &format_path(&self.graphics.path, UNIT),
        }
        self.output += op;
        self.output += "\nQ\n";
        self.graphics.path.clear();
        self.graphics.point = None;
        self.graphics.start = None;
    }
    /// What the graphics state has beside the operators of `paint`: opacity,
    /// blend mode and transfer functions.
    fn write_states(&mut self) {
        if self.graphics.fill_alpha != 1. || self.graphics.stroke_alpha != 1. {
            let key = self
                .alphas
                .iter()
                .find(|(_, f, s)| {
                    *f == self.graphics.fill_alpha && *s == self.graphics.stroke_alpha
                })
                .map(|(n, _, _)| n.clone())
                .unwrap_or_else(|| {
                    let n = format!("PSTalpha{}", self.alphas.len());
                    self.alphas.push((
                        n.clone(),
                        self.graphics.fill_alpha,
                        self.graphics.stroke_alpha,
                    ));
                    n
                });
            self.output += &format!("/{key} gs\n");
        }
        self.output += &self.graphics.states[0];
        self.output += &self.graphics.states[1];
    }
    /// Fill the current path with a shading pattern.
    fn pattern_fill(&mut self, even: bool) -> Result<(), String> {
        let pattern = self.graphics.pattern.clone().ok_or("undefined: pattern")?;
        // The shading may run procedures that change the pattern: no borrow lasts.
        let get = |key: &str| pattern.borrow().get(key).cloned().ok_or_else(|| format!("undefined: {key}"));
        let (shading, matrix) = (get("Shading")?, Self::matrix_value(&get("Implementation")?)?);
        let prior = self.graphics.clone();
        self.graphics.clips.push((prior.path.clone(), even));
        self.graphics.matrix = matrix;
        self.stack.push(shading);
        let result = self.shade();
        self.graphics = prior;
        result
    }
    fn arc(
        &mut self,
        x: f64,
        y: f64,
        r: f64,
        start: f64,
        end: f64,
        clockwise: bool,
    ) -> Result<(), String> {
        if !x.is_finite()
            || !y.is_finite()
            || !r.is_finite()
            || !start.is_finite()
            || !end.is_finite()
        {
            return Err("rangecheck: non-finite arc parameter".into());
        }
        let raw = end - start;
        if !raw.is_finite() {
            return Err("rangecheck: non-finite arc sweep".into());
        }
        let sweep = if clockwise {
            if raw > 0. {
                let rem = raw.rem_euclid(360.);
                if rem == 0. { 0. } else { rem - 360. }
            } else {
                raw.max(-360.)
            }
        } else if raw < 0. {
            raw.rem_euclid(360.)
        } else {
            raw.min(360.)
        };
        let n = (sweep.abs() / 90.).ceil().max(1.) as usize;
        let step = sweep.to_radians() / n as f64;
        let mut a = start.to_radians();
        let (px, py) = (x + r * a.cos(), y + r * a.sin());
        self.move_to(px, py, self.graphics.point.is_some());
        for _ in 0..n {
            let b = a + step;
            let k = 4. / 3. * (step / 4.).tan();
            self.curve([
                x + r * (a.cos() - k * a.sin()),
                y + r * (a.sin() + k * a.cos()),
                x + r * (b.cos() + k * b.sin()),
                y + r * (b.sin() - k * b.cos()),
                x + r * b.cos(),
                y + r * b.sin(),
            ]);
            a = b;
        }
        Ok(())
    }
    /// `Rot` of pstricks.pro and `dvips.def` rotations turn TeX's text in axes
    /// that point down. The page here points up, as PostScript drawings expect.
    fn in_tex_axes(&self) -> bool {
        self.tex_axes
            || self.dvi_global
                && self.executing.last().is_some_and(|procedure| {
                    procedure.borrow().windows(3).any(|tokens| {
                        tokens.iter().zip(["neg", "rotate", "NET"]).all(|(token, name)| match token {
                            Value::Word(word) => word == name,
                            Value::Op(op) => *op == name,
                            _ => false,
                        })
                    })
                })
    }
    fn guard_operator(&self,op:&str)->Result<(),String>{
        let get=|depth:usize|self.stack.get(self.stack.len().checked_sub(depth+1).unwrap_or(usize::MAX)).ok_or_else(||"stackunderflow".to_string());
        match op {
            "get"|"known"=>self.vm.read(get(1)?)?,
            "length"|"aload"|"begin"|"stringwidth"|"show"|"ashow"|"charpath"|"setdash"|"setmatrix"|"concat"|"shfill"|"token"=>self.vm.read(get(0)?)?,
            "getinterval"=>self.vm.read(get(2)?)?,
            "putinterval"=>{self.vm.write(get(2)?)?;self.vm.read(get(0)?)?;},
            "forall"=>self.vm.read(get(1)?)?,
            "copy" if get(0)?.number().is_err()=>{self.vm.read(get(1)?)?;self.vm.write(get(0)?)?;},
            "astore"|"currentmatrix"|"defaultmatrix"|"concatmatrix"|"invertmatrix"=>self.vm.write(get(0)?)?,
            _=>{}
        }
        Ok(())
    }
    fn operator(&mut self, op: &str) -> Result<(), String> {
        // An operator that fails puts its operands back, which programs
        // that catch the error or have a handler for it rely on.
        let kept = (self.catching > 0 || self.handlers).then(|| {
            let at = self.stack.len().saturating_sub(12);
            (at, self.stack[at..].to_vec())
        });
        let result = self.dispatch(op);
        if let (Err(_), Some((at, operands))) = (&result, kept) {
            // The error of a procedure that the operator ran is not its own.
            if self.stack.len() >= at && !self.raised {
                self.stack.truncate(at);
                self.stack.extend(operands);
            }
        }
        // New objects are at the top; what lies below was seen before.
        let top = self.stack.len().saturating_sub(4);
        for value in &self.stack[top..] {self.vm.track(value);}
        result
    }
    fn dispatch(&mut self, op: &str) -> Result<(), String> {
        self.guard_operator(op)?;
        match op {
            "findfont" => {
                let name = self.pop()?.key()?;
                if let Some(Value::Dict(directory)) = self.lookup("FontDirectory") {
                    if let Some(font) = directory.borrow().get(&*name).cloned() {
                        self.stack.push(font);
                        return Ok(());
                    }
                }
                let (resolved, alike) = self.resolve_font(&name)?;
                // A probe for the page size has no fonts.
                let font = self.fonts.get(&resolved).cloned();
                let units = font.as_ref().map_or(1000., |font| font.units);
                let mut dict = font.map_or_else(Entries::default, |font| font.entries());
                dict.insert(fonts::INSTALLED.into(), Value::Name(resolved.as_str().into()));
                // Programs see by the name whether they got another font.
                dict.insert("FontName".into(), if alike { Value::Name(name.clone()) } else { Value::Name(resolved.as_str().into()) });
                if !alike && name.len() <= MAX_FONT_NAME {
                    dict.insert(fonts::UNLIKE.into(), Value::Name(name));
                }
                dict.insert("FontType".into(), Value::Number(1.));
                dict.insert(
                    "FontMatrix".into(),
                    Value::Array(Rc::new(RefCell::new(
                        [1. / units, 0., 0., 1. / units, 0., 0.]
                            .into_iter()
                            .map(Value::Number)
                            .collect(),
                    )).into()),
                );
                if !matches!(resolved.as_str(), "Symbol" | "ZapfDingbats") {
                    if let Some(enc) = self.system.borrow().get("StandardEncoding").cloned() {
                        dict.insert("Encoding".into(), enc);
                    }
                }
                self.stack.push(Value::Dict(Rc::new(RefCell::new(dict))));
            }
            "selectfont" => {
                let scale = self.pop()?;
                let key = self.pop()?;
                self.stack.push(key);
                self.operator("findfont")?;
                let is_matrix = matches!(scale, Value::Array(_) | Value::Proc(_));
                self.stack.push(scale);
                self.operator(if is_matrix { "makefont" } else { "scalefont" })?;
                self.operator("setfont")?;
            }
            "scalefont" | "makefont" => {
                let scale = if op == "scalefont" {
                    let size = self.num()?;
                    [size, 0., 0., size, 0., 0.]
                } else {
                    Self::matrix_value(&self.pop()?)?
                };
                let Value::Dict(dict) = self.pop()? else {
                    return Err("typecheck: font".into());
                };
                let mut dict = dict.borrow().clone();
                let m = Self::matrix_value(dict.get("FontMatrix").ok_or("invalidfont: matrix")?)?;
                dict.insert(
                    "FontMatrix".into(),
                    Value::Array(Rc::new(RefCell::new(
                        multiply(scale, m).into_iter().map(Value::Number).collect(),
                    )).into()),
                );
                self.stack.push(Value::Dict(Rc::new(RefCell::new(dict))));
            }
            "setfont" => {
                let Value::Dict(font) = self.pop()? else {
                    return Err("typecheck: setfont".into());
                };
                self.graphics.font = Some(font);
            }
            "currentfont" => {
                self.stack.push(Value::Dict(
                    self.graphics
                        .font
                        .as_ref()
                        .ok_or("invalidfont: currentfont")?
                        .clone(),
                ));
            }
            "definefont" => {
                let Value::Dict(font) = self.pop()? else {
                    return Err("typecheck: definefont".into());
                };
                let name = self.pop()?.key()?;
                self.vm.read(&Value::Dict(font.clone()))?;
                let Value::Dict(directory) = self
                    .lookup("FontDirectory")
                    .ok_or("invalidfont: FontDirectory")?
                else {
                    return Err("invalidfont: FontDirectory".into());
                };
                self.vm.touch(&Value::Dict(directory.clone()));
                directory
                    .borrow_mut()
                    .insert(name.to_string(), Value::Dict(font.clone()));
                self.stack.push(Value::Dict(font));
            }
            "undefinefont" => {
                let name = self.pop()?.name()?;
                if let Some(Value::Dict(directory)) = self.lookup("FontDirectory") {
                    self.vm.touch(&Value::Dict(directory.clone()));
                    directory.borrow_mut().remove(&name);
                }
            }
            "stringwidth" => {
                let Value::String(bytes) = self.pop()? else {
                    return Err("typecheck: stringwidth".into());
                };
                bytes.read()?;
                let codes = bytes.borrow().to_vec();
                let characters = self.characters(&codes)?;
                let mut width = (0., 0.);
                for w in self.widths(&characters)? {
                    width.0 += w.0;
                    width.1 += w.1;
                }
                self.pushreal(width.0)?;
                self.pushreal(width.1)?;
            }
            "show" | "ashow" | "widthshow" | "awidthshow" | "charpath" => {
                let path_only = op == "charpath";
                if path_only {
                    self.pop()?.boolean()?;
                }
                let Value::String(bytes) = self.pop()? else {
                    return Err("typecheck: show".into());
                };
                bytes.read()?;
                let extra = if op == "ashow" || op == "awidthshow" {
                    let a = self.pair()?;
                    (a[0], a[1])
                } else {
                    (0., 0.)
                };
                let space = if op == "widthshow" || op == "awidthshow" {
                    let code = self.num()? as u32;
                    let a = self.pair()?;
                    Some((code, a[0], a[1]))
                } else {
                    None
                };
                let codes = bytes.borrow().to_vec();
                let characters = self.characters(&codes)?;
                self.text(&characters, path_only, &|i, width| {
                    let space = space.filter(|s| s.0 == characters[i].code).map_or((0., 0.), |s| (s.1, s.2));
                    (width.0 + extra.0 + space.0, width.1 + extra.1 + space.1)
                })?;
            }
            "arcsin" | "arccos" => {
                let x = single(self.num()?);
                if x.abs() > 1. {
                    return Err(format!("rangecheck: {op}"));
                }
                self.pushreal(if op == "arcsin" { x.asin() } else { x.acos() }.to_degrees())?
            }
            "max" | "min" => {
                let (b, a) = (self.pop()?, self.pop()?);
                let more = a.number()? > b.number()?;
                self.stack.push(if more == (op == "max") { a } else { b })
            }
            "add" | "sub" | "mul" | "div" | "idiv" | "mod" | "exp" | "atan" => {
                let real = self.stack[self.stack.len().saturating_sub(2)..].iter().any(Value::is_real);
                let a = self.pair()?.map(|n| if real { single(n) } else { n });
                let n = match op {
                    "add" => a[0] + a[1],
                    "sub" => a[0] - a[1],
                    "mul" => a[0] * a[1],
                    "div" => a[0] / a[1],
                    "idiv" => (a[0] / a[1]).trunc(),
                    "mod" => a[0] % a[1],
                    "exp" => a[0].powf(a[1]),
                    _ if a == [0., 0.] => return Err("undefinedresult: atan".into()),
                    _ => (a[0].atan2(a[1]).to_degrees() + 360.) % 360.,
                };
                // Sums and products of integers are integers as long as they fit.
                let whole = match op {
                    "idiv" | "mod" => true,
                    "add" | "sub" | "mul" => !real && n.abs() < i64::MAX as f64,
                    _ => false,
                };
                if whole { self.pushnum(n)? } else { self.pushreal(n)? }
            }
            "neg" | "abs" | "sqrt" | "ln" | "log" | "sin" | "cos" | "floor" | "ceiling"
            | "round" | "truncate" | "cvi" | "cvr" => {
                let mut x = self.pop()?;
                if let (Value::String(s), true) = (&x, op.starts_with("cv")) {
                    s.read()?;
                    let token = Reader { bytes: &s.borrow(), pos: 0, one: true }.values(None)?;
                    x = token.into_iter().next().ok_or("syntaxerror: number")?;
                }
                let whole = match op {
                    "neg" | "abs" | "floor" | "ceiling" | "round" | "truncate" => !x.is_real(),
                    _ => op == "cvi",
                };
                let x = if x.is_real() { single(x.number()?) } else { x.number()? };
                let n = match op {
                    "neg" => -x,
                    "abs" => x.abs(),
                    "sqrt" => x.sqrt(),
                    "ln" => x.ln(),
                    "log" => x.log10(),
                    "sin" => sin_cos(x).0,
                    "cos" => sin_cos(x).1,
                    "floor" => x.floor(),
                    "ceiling" => x.ceil(),
                    "round" => (x + 0.5).floor(),
                    "truncate" | "cvi" => x.trunc(),
                    _ => x,
                };
                if whole { self.pushnum(n)? } else { self.pushreal(n)? }
            }
            "dup" => {
                let v = self.stack.last().ok_or("stackunderflow")?.clone();
                self.stack.push(v)
            }
            "exch" => {
                let a = self.pop()?;
                let b = self.pop()?;
                self.stack.push(a);
                self.stack.push(b)
            }
            "pop" => {
                self.pop()?;
            }
            "clear" => self.stack.clear(),
            "count" => self.pushnum(self.stack.len() as f64)?,
            "index" => {
                let n = self.num()? as usize;
                if n >= self.stack.len() {
                    return Err("rangecheck: index".into());
                }
                self.stack
                    .push(self.stack[self.stack.len() - n - 1].clone())
            }
            "roll" => {
                let j = self.num()? as i64;
                let n = self.num()? as usize;
                if n > self.stack.len() {
                    return Err("rangecheck: roll".into());
                }
                if n != 0 {
                    let len = self.stack.len();
                    self.stack[len - n..].rotate_right(j.rem_euclid(n as i64) as usize);
                }
            }
            "copy" => {
                let dest = self.pop()?;
                if let Ok(n) = dest.number() {
                    let n = n as usize;
                    if n > self.stack.len() {
                        return Err("rangecheck: copy".into());
                    }
                    self.stack
                        .extend(self.stack[self.stack.len() - n..].to_vec());
                } else {
                    let src = self.pop()?;
                    match &src {Value::Array(a)|Value::Proc(a)=>for item in a.borrow().iter(){self.vm.store(&dest,item)?;},Value::Dict(d)=>for item in d.borrow().values(){self.vm.store(&dest,item)?;},_=>{}}
                    // An array or a string comes back as the part that was filled.
                    let filled = match (&src, &dest) {
                        (Value::Dict(a), Value::Dict(b)) => {
                            let values=a.borrow().clone();b.borrow_mut().extend(values);dest
                        }
                        (Value::Array(a) | Value::Proc(a), Value::Array(b) | Value::Proc(b)) => {
                            let a = a.borrow().to_vec();
                            if a.len() > b.borrow().len() {
                                return Err("rangecheck: array copy".into());
                            }
                            b.borrow_mut()[..a.len()].clone_from_slice(&a);
                            let part = b.interval(0, a.len())?;
                            if matches!(dest, Value::Proc(_)) { Value::Proc(part) } else { Value::Array(part) }
                        }
                        (Value::String(a),Value::String(b))=>{let values=a.borrow().to_vec();if values.len()>b.borrow().len(){return Err("rangecheck: string copy".into());}b.borrow_mut()[..values.len()].copy_from_slice(&values);Value::String(b.interval(0,values.len())?)},
                        (Value::State(a), Value::State(b)) => {
                            let state = a.borrow().clone();
                            self.vm.allocated += state.weight();
                            *b.borrow_mut() = state;
                            dest
                        }
                        _ => return Err("typecheck: copy".into()),
                    };
                    self.stack.push(filled)
                }
            }
            "mark" | "[" | "<<" => self.stack.push(Value::Mark),
            "cleartomark" => self.stack.truncate(self.mark()?),
            "counttomark" => self.pushnum((self.stack.len() - self.mark()? - 1) as f64)?,
            "]" | ">>" => {
                let a = self.stack.split_off(self.mark()? + 1);
                self.stack.pop();
                if op == "]" {
                    let value=Value::Array(a.clone().into());for item in a {self.vm.store(&value,&item)?;}self.stack.push(value)
                } else {
                    if a.len() % 2 != 0 {
                        return Err("rangecheck: dictionary pairs".into());
                    }
                    let mut d = Entries::default();
                    for pair in a.chunks(2) {
                        d.entry(pair[0].key()?.to_string()).or_insert_with(||pair[1].clone());
                    }
                    let value=Value::Dict(Rc::new(RefCell::new(d)));if let Value::Dict(dict)=&value{for item in dict.borrow().values(){self.vm.store(&value,item)?;}}self.stack.push(value)
                }
            }
            "dict" => {
                self.num()?;
                self.stack
                    .push(Value::Dict(Rc::new(RefCell::new(Entries::default()))))
            }
            "begin" => {
                if let Value::Dict(d) = self.pop()? {
                    self.dicts.push(d)
                } else {
                    return Err("typecheck: begin".into());
                }
            }
            "end" => {
                if self.dicts.len() <= 3 {
                    return Err("dictstackunderflow".into());
                }
                self.dicts.pop();
            }
            "def" | "store" => {
                let v = self.pop()?;
                let key = self.pop()?.key()?;
                let d = if op == "store" {
                    self.dicts
                        .iter()
                        .rev()
                        .find(|d| d.borrow().contains_key(&*key))
                        .unwrap_or(self.dicts.last().unwrap())
                } else {
                    self.dicts.last().unwrap()
                };
                self.handlers |= Rc::ptr_eq(d, &self.errors);
                self.vm.store(&Value::Dict(d.clone()),&v)?;
                put(d, &key, v);
            }
            "load" => {
                let k = self.pop()?.key()?;
                let v = self.lookup(&k).ok_or_else(|| format!("undefined: {k}"))?;
                self.stack.push(v)
            }
            "where" => {
                let k = self.pop()?.key()?;
                let d = self
                    .dicts
                    .iter()
                    .rev()
                    .find(|d| d.borrow().contains_key(&*k))
                    .cloned();
                if let Some(d) = d {
                    self.stack.push(Value::Dict(d));
                    self.stack.push(Value::Bool(true))
                } else {
                    self.stack.push(Value::Bool(false))
                }
            }
            "known" => {
                let k = self.pop()?.key()?;
                let d = self.pop()?;
                if let Value::Dict(d) = d {
                    let b = d.borrow().contains_key(&*k);
                    self.stack.push(Value::Bool(b))
                } else {
                    return Err("typecheck: known".into());
                }
            }
            "currentdict" => self
                .stack
                .push(Value::Dict(self.dicts.last().unwrap().clone())),
            "get" => {
                let k = self.pop()?;
                let a = self.pop()?;
                let v = match a {
                    Value::Dict(d) => d
                        .borrow()
                        .get(&*k.key()?)
                        .cloned()
                        .ok_or("undefined: dictionary key")?,
                    Value::Array(a) | Value::Proc(a) => a
                        .borrow()
                        .get(k.number()? as usize)
                        .cloned()
                        .ok_or("rangecheck: array get")?,
                    Value::String(s) => Value::Number(
                        *s.borrow()
                            .get(k.number()? as usize)
                            .ok_or("rangecheck: string get")? as f64,
                    ),
                    _ => return Err("typecheck: get".into()),
                };
                self.stack.push(v)
            }
            "put" => {
                let v = self.pop()?;
                let k = self.pop()?;
                let destination=self.pop()?;self.vm.store(&destination,&v)?;
                match destination {
                    Value::Dict(d) => {
                        self.handlers |= Rc::ptr_eq(&d, &self.errors);
                        put(&d, &k.key()?, v);
                    }
                    Value::Array(a) | Value::Proc(a) => {
                        *a.borrow_mut()
                            .get_mut(k.number()? as usize)
                            .ok_or("rangecheck: array put")? = v;
                    }
                    Value::String(s) => {
                        *s.borrow_mut()
                            .get_mut(k.number()? as usize)
                            .ok_or("rangecheck: string put")? = v.number()? as u8;
                    }
                    _ => return Err("typecheck: put".into()),
                }
            }
            "length" => {
                let n = match self.pop()? {
                    Value::Array(a) => a.borrow().len(),
                    Value::Proc(p) => p.borrow().len(),
                    Value::String(s) => s.borrow().len(),
                    Value::Dict(d) => d.borrow().len(),
                    Value::Name(n) | Value::Word(n) => n.len(),
                    _ => return Err("typecheck: length".into()),
                };
                self.pushnum(n as f64)?
            }
            "array" | "string" => {
                let n = self.num()? as usize;
                if n > 1_000_000 {
                    return Err("limitcheck: allocation".into());
                }
                self.stack.push(if op == "array" {
                    Value::Array(Rc::new(RefCell::new(vec![Value::Null; n])).into())
                } else {
                    Value::String(Rc::new(RefCell::new(vec![0; n])).into())
                })
            }
            "aload" => {
                let a = self.array()?;
                self.stack.extend(a.borrow().to_vec());
                self.stack.push(Value::Array(a))
            }
            "astore" => {
                let a = self.array()?;a.write()?;
                let n = a.borrow().len();
                if n > self.stack.len() {
                    return Err("stackunderflow".into());
                }
                let values=self.stack.split_off(self.stack.len()-n);for item in &values{self.vm.store(&Value::Array(a.clone()),item)?;}a.borrow_mut().clone_from_slice(&values);
                self.stack.push(Value::Array(a))
            }
            "getinterval" => {
                let n=self.num()? as usize;let i=self.num()? as usize;
                let value=match self.pop()?{Value::Array(a)=>Value::Array(a.interval(i,n)?),Value::Proc(a)=>Value::Proc(a.interval(i,n)?),Value::String(s)=>Value::String(s.interval(i,n)?),_=>return Err("typecheck: getinterval".into())};
                self.stack.push(value);
            }
            "putinterval" => {
                let v = self.pop()?;
                let i = self.num()? as usize;
                let a = self.pop()?;
                if let Value::Array(values)|Value::Proc(values)=&v {for item in values.borrow().iter(){self.vm.store(&a,item)?;}}
                match (a, v) {
                    (Value::Array(a) | Value::Proc(a), Value::Array(b) | Value::Proc(b)) => {
                        let b = b.borrow().to_vec();
                        a.borrow_mut()
                            .get_mut(i..i.checked_add(b.len()).ok_or("rangecheck")?)
                            .ok_or("rangecheck: putinterval")?
                            .clone_from_slice(&b)
                    }
                    (Value::String(a), Value::String(b)) => {
                        // The two may be parts of one string.
                        let copy;
                        let borrowed;
                        let b: &[u8] = if Rc::ptr_eq(&a.data, &b.data) {
                            copy = b.borrow().to_vec();
                            &copy
                        } else {
                            borrowed = b.borrow();
                            &borrowed
                        };
                        a.borrow_mut()
                            .get_mut(i..i.checked_add(b.len()).ok_or("rangecheck")?)
                            .ok_or("rangecheck: putinterval")?
                            .copy_from_slice(b)
                    }
                    _ => return Err("typecheck: putinterval".into()),
                }
            }
            "exec" => {
                let p = self.pop()?;
                self.vm.execute(&p)?;
                self.execute(p)?
            }
            "bind" => {
                let procedure = self.pop()?;
                if !matches!(procedure, Value::Proc(_) | Value::Array(_)) {
                    return Err("typecheck: bind".into());
                }
                self.vm.execute(&procedure)?;let bound=self.bind_procedure(procedure)?;self.stack.push(bound);
            }
            "readonly" | "executeonly" | "noaccess" => {
                let mut value=self.pop()?;let access=match op {"readonly"=>Access::ReadOnly,"executeonly"=>Access::ExecuteOnly,_=>Access::None};
                self.vm.restrict(&mut value,access)?;self.stack.push(value);
            }
            "rcheck" | "wcheck" | "gcheck" => {let value=self.pop()?;if op!="gcheck"&&!matches!(value,Value::Array(_)|Value::Proc(_)|Value::String(_)|Value::Dict(_)|Value::File(_)){return Err("typecheck: access check".into());}let allowed=match op {"rcheck"=>self.vm.rcheck(&value),"wcheck"=>self.vm.wcheck(&value),_=>self.vm.global(&value)};self.stack.push(Value::Bool(allowed));}
            "cvx" => {
                let v = self.pop()?;
                self.stack.push(match v {
                    Value::Name(n) => Value::Word(n),
                    Value::Array(a) => Value::Proc(a),
                    Value::String(mut s) => {
                        s.executable = true;
                        Value::String(s)
                    }
                    Value::File(mut f) => {
                        f.executable = true;
                        Value::File(f)
                    }
                    v => v,
                })
            }
            "cvlit" => {
                let v = self.pop()?;
                self.stack.push(match v {
                    Value::Word(n) => Value::Name(n),
                    Value::Op(n) => Value::Name(n.into()),
                    Value::Proc(p) => Value::Array(p),
                    Value::String(mut s) => {
                        s.executable = false;
                        Value::String(s)
                    }
                    Value::File(mut f) => {
                        f.executable = false;
                        Value::File(f)
                    }
                    v => v,
                })
            }
            "xcheck" => {
                let v = self.pop()?;
                self.stack.push(Value::Bool(matches!(
                    v,
                    Value::Word(_)
                        | Value::Proc(_)
                        | Value::Op(_)
                        | Value::String(Sequence { executable: true, .. })
                        | Value::File(File { executable: true, .. })
                )))
            }
            "type" => {
                let v = self.pop()?;
                // An executable name: programs run it to choose by the kind.
                self.stack.push(Value::Word(
                    match v {
                        Value::Number(_) | Value::Real(_) => if v.is_real() {"realtype"} else {"integertype"},
                        Value::Bool(_) => "booleantype",
                        Value::Name(_) | Value::Word(_) => "nametype",
                        Value::Op(_) => "operatortype",
                        Value::Array(a) | Value::Proc(a) => if a.packed {"packedarraytype"} else {"arraytype"},
                        Value::String(_) => "stringtype",
                        Value::File(_) => "filetype",
                        Value::Dict(_) => "dicttype",
                        Value::Save(_) => "savetype",
                        Value::State(_) => "gstatetype",
                        Value::Mark => "marktype",
                        Value::Null => "nulltype",
                    }
                    .into(),
                ))
            }
            "true" | "false" => self.stack.push(Value::Bool(op == "true")),
            "null" => self.stack.push(Value::Null),
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => {
                let b = self.pop()?;
                let a = self.pop()?;
                if matches!(a,Value::String(_)){self.vm.read(&a)?;}if matches!(b,Value::String(_)){self.vm.read(&b)?;}
                let cmp = match (&a, &b) {
                    (Value::Number(x) | Value::Real(x), Value::Number(y) | Value::Real(y)) => {
                        if a.is_real() || b.is_real() { single(*x).partial_cmp(&single(*y)) } else { x.partial_cmp(y) }
                    }
                    (Value::Bool(a), Value::Bool(b)) => a.partial_cmp(b),
                    (Value::Name(a) | Value::Word(a), Value::Name(b) | Value::Word(b)) => {
                        a.partial_cmp(b)
                    }
                    (Value::String(a), Value::String(b)) => a.borrow().partial_cmp(&b.borrow()),
                    (Value::String(a), Value::Name(b) | Value::Word(b)) => (*a.borrow()).partial_cmp(b.as_bytes()),
                    (Value::Name(a) | Value::Word(a), Value::String(b)) => a.as_bytes().partial_cmp(&*b.borrow()),
                    (Value::Op(a), Value::Op(b)) => a.partial_cmp(b),
                    (Value::Mark, Value::Mark) => Some(std::cmp::Ordering::Equal),
                    (Value::Save(a),Value::Save(b))=>a.partial_cmp(b),
                    (Value::File(a),Value::File(b)) if Rc::ptr_eq(&a.data,&b.data)=>Some(std::cmp::Ordering::Equal),
                    (Value::Dict(a), Value::Dict(b)) if Rc::ptr_eq(a, b) => {
                        Some(std::cmp::Ordering::Equal)
                    }
                    (Value::Array(a)|Value::Proc(a), Value::Array(b)|Value::Proc(b)) if a.same(b) => {
                        Some(std::cmp::Ordering::Equal)
                    }
                    (Value::Null, Value::Null) => Some(std::cmp::Ordering::Equal),
                    _ => None,
                };
                let value = match op {
                    "eq" => cmp == Some(std::cmp::Ordering::Equal),
                    "ne" => cmp != Some(std::cmp::Ordering::Equal),
                    _ => {
                        let c = cmp.ok_or("typecheck: comparison")?;
                        match op {
                            "lt" => c.is_lt(),
                            "le" => !c.is_gt(),
                            "gt" => c.is_gt(),
                            _ => !c.is_lt(),
                        }
                    }
                };
                self.stack.push(Value::Bool(value))
            }
            "and" | "or" | "xor" => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.stack.push(match (a, b) {
                    (Value::Bool(a), Value::Bool(b)) => Value::Bool(match op {
                        "and" => a && b,
                        "or" => a || b,
                        _ => a ^ b,
                    }),
                    (Value::Number(a) | Value::Real(a), Value::Number(b) | Value::Real(b)) => Value::Number(match op {
                        "and" => (a as i64) & (b as i64),
                        "or" => (a as i64) | (b as i64),
                        _ => (a as i64) ^ (b as i64),
                    }
                        as f64),
                    _ => return Err("typecheck: logical".into()),
                })
            }
            "not" => {
                let v = self.pop()?;
                self.stack.push(match v {
                    Value::Bool(b) => Value::Bool(!b),
                    Value::Number(n) | Value::Real(n) => Value::Number(!(n as i64) as f64),
                    _ => return Err("typecheck: not".into()),
                })
            }
            "bitshift" => {
                let n = self.num()? as i32;
                let v = self.num()? as i64;
                self.pushnum(if n >= 0 {
                    v.checked_shl(n as u32).unwrap_or(0)
                } else {
                    ((v as u64).checked_shr(n.unsigned_abs()).unwrap_or(0)) as i64
                } as f64)?
            }
            "if" => {
                let p = self.pop()?;
                if self.pop()?.boolean()? {
                    self.execute(p)?
                }
            }
            "ifelse" => {
                let b = self.pop()?;
                let a = self.pop()?;
                let condition = self.pop()?.boolean()?;
                self.execute(if condition { a } else { b })?
            }
            "repeat" => {
                let p = self.pop()?;
                let n = self.num()? as usize;
                for _ in 0..n {
                    self.execute(p.clone())?;
                    if self.exit {
                        self.exit = false;
                        break;
                    }
                }
            }
            "for" => {
                let p = self.pop()?;
                let limit = self.num()?;
                let step = self.pop()?;
                let first = self.pop()?;
                let real = step.is_real() || first.is_real();
                let next = |n: f64| if real { Value::real(n) } else { Value::Number(n) };
                let (step, mut x) = (step.number()?, next(first.number()?));
                let (step, limit) = if real { (single(step), single(limit)) } else { (step, limit) };
                if step == 0. {
                    return Err("rangecheck: zero loop increment".into());
                }
                while if step > 0. { x.number()? <= limit } else { x.number()? >= limit } {
                    self.stack.push(x.clone());
                    self.execute(p.clone())?;
                    if self.exit {
                        self.exit = false;
                        break;
                    }
                    x = next(x.number()? + step);
                }
            }
            "loop" => {
                let p = self.pop()?;
                loop {
                    self.execute(p.clone())?;
                    if self.exit {
                        self.exit = false;
                        break;
                    }
                }
            }
            "exit" => self.exit = true,
            "forall" => {
                let p = self.pop()?;
                let a = self.pop()?;
                let items: Vec<Vec<Value>> = match a {
                    Value::Array(a) | Value::Proc(a) => a.borrow().iter().cloned().map(|v| vec![v]).collect(),
                    Value::String(s) => s
                        .borrow()
                        .iter()
                        .map(|b| vec![Value::Number(*b as f64)])
                        .collect(),
                    Value::Dict(d) => {
                        // Drawn in the same order each time.
                        let entries = d.borrow();
                        let mut entries = entries.iter().collect::<Vec<_>>();
                        entries.sort_unstable_by_key(|(name, _)| *name);
                        entries.into_iter().map(|(k, v)| vec![Value::from_key(k), v.clone()]).collect()
                    }
                    _ => return Err("typecheck: forall".into()),
                };
                // Each has a list of its own for one or two values.
                self.holding(items.len() * 3 * std::mem::size_of::<Value>(), |s| {
                    for v in items {
                        s.stack.extend(v);
                        s.execute(p.clone())?;
                        if s.exit {
                            s.exit = false;
                            break;
                        }
                    }
                    Ok::<_, String>(())
                })?;
            }
            "stopped" => {
                let p = self.pop()?;
                self.catching += 1;
                let result = self.vm.execute(&p).and_then(|()| self.execute(p));
                self.catching -= 1;
                if self.fatal || self.page.done {
                    return result;
                }
                self.raised = false;
                if let Err(error) = &result {
                    self.record_error(error);
                }
                self.stack.push(Value::Bool(result.is_err()))
            }
            "stop" => return Err("stop".into()),
            "matrix" => self.stack.push(Value::Array(Rc::new(RefCell::new(
                [1., 0., 0., 1., 0., 0.]
                    .into_iter()
                    .map(Value::exact)
                    .collect(),
            )).into())),
            "currentmatrix" | "defaultmatrix" => {
                let a = self.array()?;
                self.set_array_matrix(
                    &a,
                    if op == "currentmatrix" {
                        self.graphics.matrix
                    } else {
                        self.page.matrix
                    },
                )?;
                self.stack.push(Value::Array(a))
            }
            "setmatrix" => {
                let v = self.pop()?;
                self.graphics.matrix = Self::matrix_value(&v)?
            }
            "concat" => {
                let v = self.pop()?;
                self.graphics.matrix = multiply(self.graphics.matrix, Self::matrix_value(&v)?)
            }
            "translate" | "scale" | "rotate" => {
                let array = if matches!(self.stack.last(), Some(Value::Array(_))) {
                    Some(self.array()?)
                } else {
                    None
                };
                let m = if op == "rotate" {
                    let angle = self.num()?;
                    let (sin, cos) = sin_cos(if self.in_tex_axes() { -angle } else { angle });
                    [cos, sin, -sin, cos, 0., 0.]
                } else {
                    let a = self.pair()?;
                    if op == "scale" {
                        [a[0], 0., 0., a[1], 0., 0.]
                    } else {
                        [1., 0., 0., 1., a[0], a[1]]
                    }
                };
                if let Some(a) = array {
                    self.set_array_matrix(&a, m)?;
                    self.stack.push(Value::Array(a))
                } else {
                    self.graphics.matrix = multiply(self.graphics.matrix, m)
                }
            }
            "transform" | "dtransform" | "itransform" | "idtransform" => {
                let mut m = if matches!(self.stack.last(), Some(Value::Array(_))) {
                    Self::matrix_value(&self.pop()?)?
                } else {
                    self.graphics.matrix
                };
                if op.starts_with('i') {
                    m = inverse(m)?
                }
                if op.contains("dtransform") {
                    m[4] = 0.;
                    m[5] = 0.;
                }
                let a = self.pair()?;
                let p = transform(m, a[0], a[1]);
                self.pushreal(p.0)?;
                self.pushreal(p.1)?
            }
            "concatmatrix" => {
                let dest = self.array()?;
                let b = Self::matrix_value(&self.pop()?)?;
                let a = Self::matrix_value(&self.pop()?)?;
                self.set_array_matrix(&dest, multiply(b, a))?;
                self.stack.push(Value::Array(dest))
            }
            "invertmatrix" => {
                let dest = self.array()?;
                let a = Self::matrix_value(&self.pop()?)?;
                self.set_array_matrix(&dest, inverse(a)?)?;
                self.stack.push(Value::Array(dest))
            }
            "newpath" => {
                self.graphics.path.clear();
                self.graphics.point = None;
                self.graphics.start = None;
            }
            "moveto" | "lineto" => {
                let a = self.pair()?;
                if op == "lineto" && self.graphics.point.is_none() {
                    return Err("nocurrentpoint".into());
                }
                self.move_to(a[0], a[1], op == "lineto")
            }
            "rmoveto" | "rlineto" => {
                let a = self.pair()?;
                let p = self.current()?;
                self.move_to(p.0 + a[0], p.1 + a[1], op == "rlineto")
            }
            "curveto" | "rcurveto" => {
                let a = self.nums(6)?;
                let p = if op == "rcurveto" {
                    self.current()?
                } else {
                    (0., 0.)
                };
                self.curve([
                    a[0] + p.0,
                    a[1] + p.1,
                    a[2] + p.0,
                    a[3] + p.1,
                    a[4] + p.0,
                    a[5] + p.1,
                ])
            }
            "closepath" => {
                self.graphics.path.push(Segment::Close);
                self.graphics.point = self.graphics.start
            }
            "currentpoint" => {
                let p = self.current()?;
                self.pushreal(p.0)?;
                self.pushreal(p.1)?
            }
            "arc" | "arcn" => {
                let a = self.nums(5)?;
                self.arc(a[0], a[1], a[2], a[3], a[4], op == "arcn")?
            }
            "arct" | "arcto" => {
                let a = self.nums(5)?;
                let p = self.current()?;
                let v1 = (p.0 - a[0], p.1 - a[1]);
                let v2 = (a[2] - a[0], a[3] - a[1]);
                let n1 = v1.0.hypot(v1.1);
                let n2 = v2.0.hypot(v2.1);
                // Two points that differ by rounding only have no direction.
                let same = 1e-6 * a[0].abs().max(a[1].abs()).max(1.);
                if n1 < same || n2 < same {
                    return Err("undefinedresult: arc tangent".into());
                }
                let u = (v1.0 / n1, v1.1 / n1);
                let v = (v2.0 / n2, v2.1 / n2);
                let theta = (u.0 * v.0 + u.1 * v.1).clamp(-1., 1.).acos();
                let dist = a[4] / (theta / 2.).tan();
                let t1 = (a[0] + u.0 * dist, a[1] + u.1 * dist);
                let t2 = (a[0] + v.0 * dist, a[1] + v.1 * dist);
                let bis = (u.0 + v.0, u.1 + v.1);
                let norm = bis.0.hypot(bis.1);
                if norm < 1e-12 || a[4] == 0. {
                    self.move_to(a[0], a[1], true)
                } else {
                    let cdist = a[4] / (theta / 2.).sin();
                    let center = (a[0] + bis.0 / norm * cdist, a[1] + bis.1 / norm * cdist);
                    let s = (t1.1 - center.1).atan2(t1.0 - center.0).to_degrees();
                    let e = (t2.1 - center.1).atan2(t2.0 - center.0).to_degrees();
                    self.arc(center.0, center.1, a[4].abs(), s, e, u.0 * v.1 - u.1 * v.0 > 0.)?;
                }
                if op == "arcto" {
                    for n in [t1.0, t1.1, t2.0, t2.1] {
                        self.pushreal(n)?;
                    }
                }
            }
            "gsave" => {
                self.vm.allocated += self.graphics.weight();
                self.saved.push(self.graphics.clone());
            }
            "grestore" => {
                let floor=self.vm.graphics_floor();
                if self.saved.len()>floor {self.graphics=self.saved.pop().unwrap();}
                else if let Some(saved)=self.saved.last(){self.graphics=saved.clone();}
                else{self.graphics=Graphics::default();}
            },
            "save" => {
                let id=self.vm.save(&self.graphics,&self.saved,false);self.saved.push(self.graphics.clone());self.stack.push(Value::Save(id));
            },
            "restore" => {
                let Value::Save(id)=self.pop()?else{return Err("typecheck: restore expects save object".into());};
                let mut roots=self.stack.clone();roots.extend(self.dicts.iter().cloned().map(Value::Dict));
                // The procedure that calls restore may itself be newer than the save, as in many Type 1 fonts.
                let (graphics,saved)=self.vm.restore(id,&roots)?;self.graphics=graphics;self.saved=saved;
            }
            "grestoreall" => {
                let floor=self.vm.graphics_floor();
                self.graphics=if floor>0 {self.saved.get(floor-1).cloned().unwrap_or_default()}else{Graphics::default()};
                self.saved.truncate(floor);
            }
            "stroke" | "fill" | "eofill" => self.paint(match op {
                "stroke" => "S",
                "eofill" => "f*",
                _ => "f",
            }),
            "clip" | "eoclip" => {
                self.vm.allocated += self.graphics.path.len() * std::mem::size_of::<Segment>();
                self.graphics.clips.push((self.graphics.path.clone(), op == "eoclip"))
            }
            "initclip" => self.graphics.clips = self.page.clips.clone(),
            "rectfill" | "rectstroke" | "rectclip" => {
                let matrix = if op == "rectstroke" { self.matrix_operand() } else { None };
                // One rectangle as four numbers, or any number of them in an array.
                let rectangles = if self.stack.last().is_some_and(|v| v.number().is_ok()) {
                    self.nums(4)?
                } else {
                    color::numbers(&self.pop()?)?
                };
                if rectangles.len() % 4 != 0 {
                    return Err(format!("typecheck: {op}"));
                }
                let old = std::mem::take(&mut self.graphics.path);
                let point = self.graphics.point;
                let start = self.graphics.start;
                for a in rectangles.chunks(4) {
                    self.move_to(a[0], a[1], false);
                    self.move_to(a[0] + a[2], a[1], true);
                    self.move_to(a[0] + a[2], a[1] + a[3], true);
                    self.move_to(a[0], a[1] + a[3], true);
                    self.graphics.path.push(Segment::Close);
                }
                if op == "rectclip" {
                    self.vm.allocated += self.graphics.path.len() * std::mem::size_of::<Segment>();
                    self.graphics
                        .clips
                        .push((self.graphics.path.clone(), false))
                } else {
                    let outer = self.graphics.matrix;
                    self.graphics.matrix = matrix.map_or(outer, |m| multiply(outer, m));
                    self.paint(if op == "rectfill" { "f" } else { "S" });
                    self.graphics.matrix = outer;
                }
                if op == "rectclip" {
                    return self.operator("newpath");
                }
                self.graphics.path = old;
                self.graphics.point = point;
                self.graphics.start = start;
            }
            "pathbbox" => {
                let inv = inverse(self.graphics.matrix)?;
                let mut points = Vec::new();
                let path = &self.graphics.path;
                for (i, s) in path.iter().enumerate() {
                    match s {
                        // A moveto that nothing follows is no part of the box.
                        Segment::Move(..) if path.get(i + 1).map_or(i > 0, |next| matches!(next, Segment::Move(..))) => {}
                        Segment::Move(x, y) | Segment::Line(x, y) => {
                            points.push((*x, *y))
                        }
                        Segment::Curve(a) => points.extend(a.chunks(2).map(|p| (p[0], p[1]))),
                        _ => {}
                    }
                }
                if points.is_empty() {
                    return Err("nocurrentpoint".into());
                }
                // The box on the page, and around it the one in the coordinates of the program.
                let [l, b, r, t] = operators::bounds(points.into_iter());
                let corners = [(l, b), (r, b), (r, t), (l, t)].into_iter();
                for n in operators::bounds(corners.map(|(x, y)| transform(inv, x, y))) {
                    self.pushreal(n)?;
                }
            }
            "pathforall" => {
                let close = self.pop()?;
                let curve = self.pop()?;
                let line = self.pop()?;
                let mv = self.pop()?;
                let inv = inverse(self.graphics.matrix)?;
                let path = self.graphics.path.clone();
                self.holding(path.len() * std::mem::size_of::<Segment>(), |s| {
                    for segment in path {
                        let (a, p) = match segment {
                            Segment::Move(x, y) => (vec![x, y], mv.clone()),
                            Segment::Line(x, y) => (vec![x, y], line.clone()),
                            Segment::Curve(a) => (a.to_vec(), curve.clone()),
                            Segment::Close => (vec![], close.clone()),
                        };
                        for a in a.chunks(2) {
                            let p = transform(inv, a[0], a[1]);
                            s.pushreal(p.0)?;
                            s.pushreal(p.1)?
                        }
                        s.execute(p)?;
                        if std::mem::take(&mut s.exit) { break; }
                    }
                    Ok::<_, String>(())
                })?;
            }
            "flattenpath" => self.graphics.path = operators::flattened(&self.graphics.path)?,
            "setgray" => {
                self.select_space(Value::Name("DeviceGray".into()))?;
                let a = self.num()?.clamp(0., 1.);self.graphics.color_values=vec![a];
                self.graphics.color = format!("{a:.6} g {a:.6} G")
            }
            "setrgbcolor" | "setcmykcolor" => {
                let n = if op == "setrgbcolor" { 3 } else { 4 };
                self.select_space(Value::Name(if n==3{"DeviceRGB"}else{"DeviceCMYK"}.into()))?;
                let values=self.nums(n)?.into_iter().map(|x|x.clamp(0.,1.)).collect::<Vec<_>>();self.graphics.color_values=values.clone();
                let a = values
                    .into_iter()
                    .map(|x| format!("{:.6}", x.clamp(0., 1.)))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.graphics.color = format!(
                    "{a} {} {a} {}",
                    if n == 3 { "rg" } else { "k" },
                    if n == 3 { "RG" } else { "K" }
                );
            }
            "sethsbcolor" => {
                self.select_space(Value::Name("DeviceRGB".into()))?;
                let a = self.nums(3)?;
                let h = a[0].rem_euclid(1.) * 6.;
                let s = a[1].clamp(0., 1.);
                let v = a[2].clamp(0., 1.);
                let p = v * (1. - s);
                let q = v * (1. - s * (h - h.floor()));
                let t = v * (1. - s * (1. - (h - h.floor())));
                let (r, g, b) = match h as usize {
                    0 => (v, t, p),
                    1 => (q, v, p),
                    2 => (p, v, t),
                    3 => (p, q, v),
                    4 => (t, p, v),
                    _ => (v, p, q),
                };
                self.graphics.color_values=vec![r,g,b];self.graphics.color = format!("{r:.6} {g:.6} {b:.6} rg {r:.6} {g:.6} {b:.6} RG");
            }
            "currentgray" | "currentrgbcolor" | "currentcmykcolor" => {
                let rgb=self.current_color_rgb()?;
                if op == "currentgray" {
                    self.pushreal(0.3 * rgb[0] + 0.59 * rgb[1] + 0.11 * rgb[2])?
                } else if op == "currentrgbcolor" {
                    for n in rgb {
                        self.pushreal(n)?
                    }
                } else {
                    for n in [1. - rgb[0], 1. - rgb[1], 1. - rgb[2], 0.] {
                        self.pushreal(n)?
                    }
                }
            }
            // Ghostscript takes the absolute value of a negative width.
            "setlinewidth" => self.graphics.width = self.num()?.abs(),
            "currentlinewidth" => self.pushreal(self.graphics.width)?,
            "setlinecap" => self.graphics.cap = self.num()? as i32,
            "currentlinecap" => self.pushnum(self.graphics.cap as f64)?,
            "setlinejoin" => self.graphics.join = self.num()? as i32,
            "currentlinejoin" => self.pushnum(self.graphics.join as f64)?,
            "setmiterlimit" => self.graphics.miter = self.num()?,
            "currentmiterlimit" => self.pushreal(self.graphics.miter)?,
            "setdash" => {
                self.graphics.phase = self.num()?;
                let a = self.array()?;
                self.graphics.dash = a
                    .borrow()
                    .iter()
                    .map(Value::number)
                    .collect::<Result<_, _>>()?;
            }
            "currentdash" => {
                self.stack.push(Value::Array(Rc::new(RefCell::new(
                    self.graphics
                        .dash
                        .iter()
                        .copied()
                        .map(Value::Number)
                        .collect(),
                )).into()));
                self.pushreal(self.graphics.phase)?
            }
            "setflat" => {
                self.num()?;
            }
            "currentflat" => self.pushreal(1.)?,
            ".setopacityalpha" | ".setshapealpha" => {
                let a = self.num()?.clamp(0., 1.);
                self.graphics.fill_alpha = a;
                self.graphics.stroke_alpha = a
            }
            ".setfillconstantalpha" => self.graphics.fill_alpha = self.num()?.clamp(0., 1.),
            ".setstrokeconstantalpha" => self.graphics.stroke_alpha = self.num()?.clamp(0., 1.),
            ".setalphaisshape" => {
                self.pop()?.boolean()?;
            }
            "setglobal" => self.vm.global=self.pop()?.boolean()?,
            "setpacking" => self.vm.packing=self.pop()?.boolean()?,
            "currentglobal" => self.stack.push(Value::Bool(self.vm.global)),
            "currentpacking" => self.stack.push(Value::Bool(self.vm.packing)),
            "packedarray" => {let n=self.num()? as usize;if n>self.stack.len(){return Err("stackunderflow".into());}let mut array:Array=self.stack.split_off(self.stack.len()-n).into();array.packed=true;array.access=Access::ReadOnly;self.stack.push(Value::Array(array));},
            "rand" => {
                // The numbers of Ghostscript.
                self.random = self.random * 16807 % 0x7fffffff;
                self.pushnum(self.random as f64)?
            }
            "srand" => {
                let seed = self.num()? as i32 as i64;
                self.random = if seed < 1 { 1 - seed % 0x7ffffffe } else { seed.min(0x7ffffffe) } as u64;
            }
            "rrand" => self.pushnum(self.random as f64)?,
            "realtime" | "usertime" => self.pushnum(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u32 as f64,
            )?,
            "print" => {
                self.pop()?;
            }
            "showpage" | "copypage" if self.probing => self.output.push('\n'),
            // TeX includes the first page only, and what follows is on the next one.
            "showpage" | "copypage" if self.page.figure => {
                self.page.done = true;
                return Err("end of the page".into());
            }
            "flush" | "flushpage" | "showpage" | "copypage" => {}
            "erasepage" => self.output.clear(),
            "setpagedevice" => {
                let request = self.pop()?;
                if let Some((page, first)) = &self.new_page {
                    let Value::Dict(request) = request else {
                        return Err("typecheck: setpagedevice".into());
                    };
                    let mut page_size = self.graphics.page_size;
                    if let Some(size) = request.borrow().get("PageSize") {
                        let (Value::Array(size) | Value::Proc(size)) = size else {
                            return Err("typecheck: PageSize".into());
                        };
                        page_size = match &size.borrow()[..] {
                            [Value::Number(w) | Value::Real(w), Value::Number(h) | Value::Real(h)]
                                if [w, h].iter().all(|side| PAGE_SIDES.contains(side)) =>
                            {
                                Some((*w, *h))
                            }
                            _ => return Err("rangecheck: PageSize".into()),
                        };
                    }
                    let orientation = match request.borrow().get("Orientation") {
                        None => self.graphics.orientation,
                        Some(Value::Null) => 0,
                        Some(Value::Number(n)) => [0., 1., 2., 3.].iter().position(|turn| turn == n).ok_or("rangecheck: Orientation")?,
                        _ => return Err("typecheck: Orientation".into()),
                    };
                    let (width, height) = page_size.unwrap_or(*first);
                    let turned = match orientation {
                        0 => [1., 0., 0., 1., 0., 0.],
                        1 => [0., 1., -1., 0., height, 0.],
                        2 => [-1., 0., 0., -1., width, height],
                        _ => [0., -1., 1., 0., 0., width],
                    };
                    self.graphics = Graphics {
                        matrix: multiply(page.matrix, turned),
                        page_size,
                        orientation,
                        font: self.graphics.font.take(),
                        ..page.clone()
                    };
                    self.page.matrix = self.graphics.matrix;
                }
            }
            "currentpagedevice" => {
                let pair = |(a, b): (f64, f64)| Value::Array(vec![Value::Number(a), Value::Number(b)].into());
                let size = self.new_page.as_ref().map_or((612., 792.), |(_, size)| *size);
                self.stack.push(Value::Dict(Rc::new(RefCell::new(Entries::from_iter([
                    ("PageSize".into(), pair(self.graphics.page_size.unwrap_or(size))),
                    ("HWResolution".into(), pair((720., 720.))),
                    ("ImagingBBox".into(), Value::Null),
                ])))));
            }
            "token" => {
                match self.pop()? {
                    Value::String(s) => {
                        s.read()?;
                        let (pos, len, found) = {
                            let bytes = s.borrow();
                            let mut reader = Reader { bytes: &bytes, pos: 0, one: true };
                            let mut values = self.immediate(reader.values(None)?);
                            (reader.pos, bytes.len(), values.pop())
                        };
                        if let Some(tok) = found {
                            self.stack.push(Value::String(s.interval(pos, len - pos)?));
                            self.stack.push(tok);
                            self.stack.push(Value::Bool(true));
                        } else {
                            self.stack.push(Value::Bool(false));
                        }
                    }
                    Value::File(file) => {
                        self.materialize_file(&file)?;
                        let found = {
                            let mut f = file.borrow_mut();
                            let pos = f.1;
                            let mut reader = Reader { bytes: &f.0, pos, one: true };
                            let mut values = self.immediate(reader.values_delim(None)?);
                            f.1 = reader.pos;
                            values.pop()
                        };
                        if let Some(tok) = found {
                            self.stack.push(tok);
                            self.stack.push(Value::Bool(true));
                        } else {
                            self.stack.push(Value::Bool(false));
                        }
                    }
                    _ => return Err("typecheck: token".into()),
                }
            }
            "makepattern" => {
                let matrix = multiply(self.graphics.matrix, Self::matrix_value(&self.pop()?)?);
                let Value::Dict(dict) = self.pop()? else {
                    return Err("typecheck: makepattern".into());
                };
                let mut cloned = dict.borrow().clone();
                // Where the pattern lies on the page, whatever the matrix is later.
                cloned.insert("Implementation".into(), Value::Array(matrix.map(Value::Number).to_vec().into()));
                self.stack.push(Value::Dict(Rc::new(RefCell::new(cloned))));
            }
            "setpattern" => {
                let Value::Dict(pattern) = self.pop()? else {
                    return Err("typecheck: setpattern".into());
                };
                let paint_type = pattern
                    .borrow()
                    .get("PaintType")
                    .and_then(|v| v.number().ok())
                    .unwrap_or(1.) as i32;
                if paint_type == 2 {
                    let values = self.nums(self.graphics.image_components)?;
                    self.set_selected_color(values)?;
                }
                // shortcut: a figure's tiles are left out, which shows more than one
                // solid colour over everything; run PaintProc when real figures need it.
                if self.page.figure {
                    self.graphics.color.clear();
                    self.graphics.pattern = Some(pattern);
                }
            }
            "filter" if matches!(self.stack.last(), Some(Value::Name(n) | Value::Word(n)) if n.ends_with("Encode")) => {
                self.encode_filter()?
            }
            _ if op == "shfill" || images::recognizes(op) => {
                // An image reads its data even where nothing of it shows.
                let drawn = self.output.len();
                let result = if op == "shfill" { self.shade() } else { self.image_operator(op) };
                if self.hidden() {
                    self.output.truncate(drawn);
                }
                result?
            }
            _ => self.other_operator(op)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn procedures_are_literal_and_dynamic() {
        let mut i = Interpreter::new();
        i.budget = 10000;
        i.execute_bytes(b"/square {dup mul} def 5 square /x exch def x 25 eq")
            .unwrap();
        assert!(i.pop().unwrap().boolean().unwrap());
    }
    #[test]
    fn a_program_runs_the_name_of_a_type() {
        let mut i = Interpreter::new();
        i.budget = 10000;
        i.execute_bytes(b"/realtype {integertype} def /integertype {8} def 5 type exec 5.5 type exec add 16 eq 5 type xcheck and 5 type /integertype eq and << /integertype 4 >> 5 type get 4 eq and")
            .unwrap();
        assert!(i.pop().unwrap().boolean().unwrap());
        assert!(i.stack.is_empty());
    }
    #[test]
    fn native_shapes_and_transparency() {
        let mut i = Interpreter::new();
        let p=i.special("pst: 1 0 0 setrgbcolor 0.5 .setopacityalpha 0 0 40 20 rectfill 20 10 5 0 360 arc stroke",10.,20.,|_|None).unwrap().unwrap();
        assert!(p.contains("10.000000 20.000000 m"));
        assert!(p.contains("PSTalpha0 gs"));
        assert_eq!(i.opacity_resources().len(), 1);
        assert!(p.contains(" c\n"));
    }
    #[test]
    fn dictionary_alias_and_loops() {
        let mut i = Interpreter::new();
        i.budget = 10000;
        i.execute_bytes(b"/d 4 dict def /a d def d /x 4 put a /x get 0 1 4 {add} for")
            .unwrap();
        assert_eq!(i.num().unwrap(), 14.);
    }
    #[test]
    fn an_error_keeps_the_finished_part_of_the_drawing() {
        let mut i = Interpreter::new();
        let result = i.special("pst: 0 0 20 20 rectfill mystery 0 0 30 30 rectfill", 0., 0., |_| None);
        assert!(result.unwrap_err().contains("mystery"));
        let kept = i.take_partial();
        assert!(kept.contains("20.000000 20.000000 l") && !kept.contains("30.000000"), "{kept}");
        assert!(i.output.is_empty());
        // The page after it is as if the special had not been there.
        assert!(i.stack.is_empty() && i.saved.is_empty() && i.dicts.len() == 3);
    }
    fn drawn(i: &mut Interpreter, special: &str) -> String {
        i.special(special, 0., 0., |_| None).unwrap().unwrap()
    }
    #[test]
    fn a_drawing_sees_headers_and_its_page_but_no_other_drawing() {
        let mut i = Interpreter::new();
        i.begin_page();
        i.special("header=a.pro", 0., 0., |_| Some(b"/one 1 def /table 9 dict def table begin /two 2 def".to_vec())).unwrap();
        i.special("header=b.pro", 0., 0., |_| Some(b"/three 0 def".to_vec())).unwrap();
        for page in 0..2 {
            drawn(&mut i, "PST: /Darken .setblendmode 1 0 0 setrgbcolor");
            let content = drawn(&mut i, "pst: 0 0 9 9 rectfill");
            assert!(!content.contains(" gs\n") && !content.contains("1.000000 0.000000 0.000000 rg"), "page {page}: {content}");
            let content = drawn(&mut i, "pst: 0 three moveto 9 9 lineto stroke");
            assert!(content.contains("0.000000 0.000000 m\n"), "page {page}: {content}");
            drawn(&mut i, "PST: /three 3 def globaldict /three 3 put");
            drawn(&mut i, "pst: /own 4 def /three 5 def globaldict /shared 6 put 7 dict begin");
            let content = drawn(&mut i, "pst: one two moveto three /own where {pop 1}{0} ifelse lineto \
                /shared where {pop 1}{0} ifelse currentdict /two known {7}{0} ifelse lineto stroke");
            assert!(content.contains("1.000000 2.000000 m\n3.000000 0.000000 l\n0.000000 7.000000 l\n"), "page {page}: {content}");
            // Without its `end`, which the next page makes good.
            drawn(&mut i, "PST: 7 dict begin");
            i.begin_page();
        }
    }
    #[test]
    fn pstricks_ignores_opacity_as_in_xdvipdfmx() {
        let mut i = Interpreter::new();
        let header = b"systemdict /.setopacityalpha known not {/.setopacityalpha {pop} def} if";
        i.special("header=a.pro", 0., 0., |_| Some(header.to_vec())).unwrap();
        let content = drawn(&mut i, "pst: .5 .setopacityalpha 0 0 9 9 rectfill");
        assert!(content.contains("9.000000 9.000000 l") && !content.contains(" gs\n"), "{content}");
    }
    #[test]
    fn node_connections_turn_as_postscript_does_and_text_as_tex_does() {
        let mut i = Interpreter::new();
        let content = drawn(&mut i, "PST: gsave 90 rotate 0 0 moveto 10 0 lineto stroke grestore");
        assert!(content.contains("0.000000 10.000000 l"), "{content}");
        drawn(&mut i, "PST: /NET {neg exch neg exch translate} def /Rot {0 0 translate 0 0 3 -1 roll neg rotate NET} bind def");
        drawn(&mut i, "PST: 90 Rot /RotBegin {} def");
        let [a, b, ..] = i.text_matrix();
        assert!(a.abs() < 1e-9 && (b - 1.).abs() < 1e-9);
    }
    #[test]
    fn only_put_and_rot_move_the_text() {
        let mut i = Interpreter::new();
        let page = i.text_matrix();
        // What xdvipdfmx does not follow, and what fails half way.
        drawn(&mut i, "PST: [1 0 .5 1 9 9] concat");
        assert_eq!(i.text_matrix(), page);
        i.special("PST: gsave 5 5 translate 0 0 moveto 1 1 lineto stroke /PutBegin undefinedname", 0., 0., |_| None).unwrap_err();
        assert_eq!(i.text_matrix(), page);
        assert!(i.take_partial().contains("6.000000 6.000000 l"));
        drawn(&mut i, "PST: 5 7 translate /PutBegin {} def");
        assert_eq!(i.text_matrix(), [1., 0., 0., 1., 5., 7.]);
    }
    #[test]
    fn a_drawing_on_the_page_rounds_to_fine_device_pixels() {
        let content = drawn(&mut Interpreter::new(), "pst: 1.26 0 dtransform exch round exch idtransform moveto 9 9 lineto stroke");
        assert!(content.contains("1.300000 0.000000 m"), "{content}");
    }
    #[test]
    fn a_corner_is_not_rounded_towards_its_own_end() {
        // The corners of pspolygonbox: PSTricks goes on without the arc then.
        for x in ["100", "100.00000000001"] {
            let mut i = Interpreter::new();
            let content = drawn(&mut i, &format!("pst: newpath 100 100 moveto {{{x} 100 150 150 5 arcto}} stopped {{9 9 lineto}} if stroke"));
            assert!(content.contains("100.000000 100.000000 m\n9.000000 9.000000 l\nS"), "{content}");
        }
    }
    #[test]
    fn random_numbers_are_those_of_ghostscript() {
        let mut i = Interpreter::new();
        i.budget = 1000;
        i.execute_bytes(b"rand rand 5 srand rand 0 srand rand -3 srand rrand -2147483648 srand rrand").unwrap();
        let numbers = i.stack.iter().map(|v| v.number().unwrap()).collect::<Vec<_>>();
        assert_eq!(numbers, [16807., 282475249., 84035., 16807., 4., 3.]);
        // Each drawing is a job of its own that begins with the `PST:` specials of its page.
        i.begin_page();
        let random = |i: &mut Interpreter| drawn(i, "pst: rand 1000 mod 0 moveto 9 9 lineto stroke");
        let first = random(&mut i);
        assert!(first.contains("807.000000 0.000000 m") && random(&mut i) == first, "{first}");
        i.commands = 5;
        assert_eq!(random(&mut i), first);
        i.commands = 6;
        assert!(random(&mut i).contains("249.000000 0.000000 m"), "nothing between them: one job");
        drawn(&mut i, "PST: rand pop");
        i.commands = 9;
        assert!(random(&mut i).contains("249.000000 0.000000 m"));
    }
    /// How a program ends that has all the steps and time of a special.
    fn error(program: &str) -> String {
        Interpreter::new().special(&format!("pst: {program}"), 0., 0., |_| None).err().unwrap_or_default()
    }
    #[test]
    fn programs_that_run_themselves_reach_the_recursion_limit() {
        for program in [
            "/s (s //exec) cvx def s exec",
            "/f {{f} //ufill} def f",
            "currentfile 200000 {/ASCIIHexDecode filter} repeat 1 string readstring",
            // The encrypted program is `s //eexec`.
            "/s <D9D66F632CF8B8292A6A885B5145> def s eexec",
            "/d << /Filter /ReusableStreamDecode >> def d /DecodeParms d put (abc) d /ReusableStreamDecode filter",
        ] {
            // The stack of a main thread, and that of another one.
            for size in [8 << 20, 2 << 20] {
                let thread = std::thread::Builder::new().stack_size(size);
                let error = thread.spawn(|| error(program)).unwrap().join().unwrap();
                assert!(error.contains("limitcheck: recursion"), "{program}: {error}");
            }
        }
    }
    #[test]
    fn arrays_that_hold_one_array_many_times_reach_a_limit() {
        let function = "/f << /FunctionType 2 /Domain [0 1] /N 1 >> def";
        let twice = "60 {/a [a a] def} repeat";
        let shading = |space: &str, rest: &str| format!("<< /ShadingType 2 /ColorSpace {space} /Coords [0 0 1 1] {rest} >> shfill");
        let cie = "[/CIEBasedABC << /WhitePoint [.9 1 1] /RangeABC [0 2 0 2 0 2] >>]";
        for program in [
            format!("{function} /a [f f] def {twice} {}", shading("/DeviceRGB", "/Function a")),
            format!("{function} /a [f f] def {twice} {}", shading(cie, "/Function a")),
            format!("{function} f /C0 500000 array 0 1 499999 {{1 index exch 0 put}} for put f /C1 f /C0 get put /a [f f] def {twice} {}", shading(cie, "/Function a")),
            format!("{function} /a [0 1] def {twice} {}", shading("/DeviceRGB", "/BBox a /Function f")),
            format!("/a [(ab) (cd)] def {twice} [/CIEBasedDEF << /WhitePoint [.9 1 1] /Table [2 2 2 a] >>] setcolorspace"),
        ] {
            let error = error(&program);
            assert!(error.contains("limitcheck: size of a color or shading object"), "{program}: {error}");
        }
    }
    #[test]
    fn one_long_operator_after_another_ends_in_time() {
        for program in [
            // Nothing of the images shows, so their size does not end the program.
            "newpath clip 30000 1400 8 [1 0 0 1 0 0] (a) (b) (c) true 3 colorimage",
            "currentfile << /EODCount 0 /EODString () >> /SubFileDecode filter 9 string readstring ",
        ] {
            let mut i = Interpreter::new();
            // Too few steps for a look at the clock between them.
            i.budget = 1000;
            i.deadline = Some(std::time::Instant::now());
            let error = i.execute_loaded(program.as_bytes(), &mut |_| None).unwrap_err();
            assert!(error.contains("execution time"), "{program}: {error}");
        }
    }
    /// The work that recurses by itself must fit behind the last level, too.
    #[test]
    fn deep_work_at_the_recursion_limit_fits_the_stack() {
        let (open, close) = ("{".repeat(255), "}".repeat(255));
        for program in [
            format!("/s {{({open}{close}) cvx exec pop s}} def s"),
            format!("/s (({open}{close}) token pop bind pop pop s //exec) cvx def s exec"),
        ] {
            for size in [8 << 20, 2 << 20] {
                let program = program.clone();
                let thread = std::thread::Builder::new().stack_size(size);
                let error = thread.spawn(move || error(&program)).unwrap().join().unwrap();
                assert!(error.contains("limitcheck: recursion"), "{error}");
            }
        }
    }
    #[test]
    fn long_chains_are_dropped_without_recursion() {
        let chain = "/t [0] def /cur t def 100000 {/n [0] def cur 0 n put /cur n def} repeat";
        assert_eq!(error(&format!("{chain} /t 0 def /cur 0 def /n 0 def 9 {{1000000 array pop}} repeat")), "");
        assert!(error(&format!("{chain} /x t def")).contains("limitcheck: container nesting"));
    }
    #[test]
    fn memory_counts_wherever_it_is() {
        for program in [
            "/r 100000 array 0 1 99999 {1 index exch 1 put} for def {r rectclip} loop",
            "/f {1000000 array {pop f} forall} def f",
            "/s 1000000 string def {s cvn} loop",
            "/s 1000000 string def 0 {s 1 index 1 put s cvn 1 def 1 add} loop",
            "/s 1000000 string def {<< /ShadingType 4 /ColorSpace /DeviceGray /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 1 0 1 0 1] /DataSource s >> shfill} loop",
        ] {
            let error = error(program);
            assert!(error.contains("limitcheck: memory"), "{program}: {error}");
        }
        // The operands wait while a procedure for a colour runs. That takes the stack of a main thread.
        let program = "/p {pop 340000 {1} repeat [/Indexed /DeviceGray 1 /p load] setcolorspace 0} def [/Indexed /DeviceGray 1 /p load] setcolorspace";
        let error = std::thread::Builder::new().stack_size(8 << 20).spawn(|| error(program)).unwrap().join().unwrap();
        assert!(error.contains("limitcheck: memory"), "{error}");
    }
    #[test]
    fn a_slow_figure_is_drawn_once() {
        let draw = |before: &str, at: (f64, f64), program: &str| {
            let mut i = Interpreter::new();
            i.special(before, 0., 0., |_| None).unwrap();
            let start = std::time::Instant::now();
            let result = i.special("PSfile=\"slow\"", at.0, at.1, |_| Some(program.as_bytes().to_vec()));
            (result.err(), i.take_partial(), start.elapsed())
        };
        // Longer than SLOW and much shorter than MAX_TIME, also without optimization.
        let turns = if cfg!(debug_assertions) { 900_000 } else { 9_000_000 };
        let program = &format!("1 1 {turns} {{pop}} for 0 0 5 5 rectfill mystery");
        let (error, first, time) = draw("", (1., 2.), program);
        assert!(error.unwrap().contains("mystery") && first.contains("1.000000 2.000000 m"), "{first}");
        // The next conversion has it at another place.
        let (error, second, again) = draw("", (4., 1.), program);
        assert!(error.unwrap().contains("mystery"));
        assert_eq!(second, format!("q\n1 0 0 1 3.000000 -1.000000 cm\n{first}Q\n"));
        assert!(again < time / 2, "{time:?} {again:?}");
        // Another file, or a program outside the figure that may change what it draws.
        assert!(draw("", (1., 2.), &program.replace("5 5", "6 6")).1.contains("7.000000 8.000000 l"));
        assert!(!draw("pst: 1 pop", (4., 1.), program).1.contains(" cm\n"));
    }
    #[test]
    fn a_slow_drawing_is_drawn_once_for_the_same_page() {
        let turns = if cfg!(debug_assertions) { 900_000 } else { 9_000_000 };
        let slow = format!("pst: 1 1 {turns} {{pop}} for 0 0 size 5 rectfill");
        let draw = |before: &str| {
            let mut i = Interpreter::new();
            i.begin_page();
            drawn(&mut i, before);
            let start = std::time::Instant::now();
            (drawn(&mut i, &slow), start.elapsed())
        };
        let (first, time) = draw("PST: /size 5 def");
        let (second, again) = draw("PST: /size 5 def");
        assert_eq!(second, format!("q\n1 0 0 1 0.000000 0.000000 cm\n{first}Q\n"));
        assert!(again < time / 2, "{time:?} {again:?}");
        assert!(draw("PST: /size 6 def").0.contains("6.000000 5.000000 l"));
        assert!(!draw("PST: /size 5 def 2 0 0 2 0 0 6 array astore concat").0.contains(" cm\n"));
    }
    #[test]
    fn little_is_kept_of_an_endless_drawing() {
        let mut i = Interpreter::new();
        let program = b"/r 200000 array 0 1 199999 {1 index exch 1 put} for def {r rectfill} loop";
        assert!(i.special("PSfile=\"endless\"", 0., 0., |_| Some(program.to_vec())).is_err());
        let kept = i.take_partial();
        assert!(kept.len() < MAX_PARTIAL && kept.len() > MAX_PARTIAL / 2, "{}", kept.len());
        assert!(kept.ends_with("\nQ\n") && kept.matches("q\n").count() == kept.matches("Q\n").count());
    }
    #[test]
    fn slow_steps_do_not_hold_up_the_search_for_the_page_size() {
        let start = std::time::Instant::now();
        let slow = b"%!\n/s 1000000 string def 1000000 {s 1000000 string copy pop} repeat << /PageSize [50 50] >> setpagedevice showpage";
        assert_ne!(eps_page_size(slow), Some((50., 50.)));
        assert!(start.elapsed() < MAX_TIME);
    }
    #[test]
    fn eps_box_is_relative_to_bounding_box_origin() {
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 50 40 410 302\n%%EndComments\n50 40 180 262 rectfill\n";
        for (special, corner) in [
            ("PSfile=\"g.eps\" llx=0 lly=0 urx=360 ury=262", "10.000000 20.000000 m"),
            ("PSfile=\"g.eps\" urx=360 ury=262", "10.000000 20.000000 m"),
            ("PSfile=\"g.eps\" llx=30 lly=10 urx=200 ury=200 clip", "-20.000000 10.000000 m"),
            ("PSfile=\"g.eps\" llx=0 lly=0 urx=360 ury=262 rhi=5240", "370.000000 544.000000 l"),
        ] {
            let mut i = Interpreter::new();
            let p = i.special(special, 10., 20., |_| Some(eps.to_vec())).unwrap().unwrap();
            assert!(p.contains(corner), "{special}: {p}");
        }
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: (atend)\n50 40 180 262 rectfill\n%%BoundingBox: 50 40 410 302\n";
        let mut i = Interpreter::new();
        let p = i.special("PSfile=\"g.eps\" llx=0 lly=0 urx=360 ury=262", 10., 20., |_| Some(eps.to_vec())).unwrap().unwrap();
        assert!(p.contains("60.000000 60.000000 m"), "{p}");
        let p = i.special("PSfile=\"g.eps\" clip epstopdf", 10., 20., |_| Some(eps.to_vec())).unwrap().unwrap();
        assert!(p.contains("10.000000 20.000000 m"), "{p}");
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\r%%BoundingBox: 50 40 410 302\r%%EndComments\r50 40 180 262 rectfill\r";
        let p = i.special("PSfile=\"g.eps\"", 10., 20., |_| Some(eps.to_vec())).unwrap().unwrap();
        assert!(p.contains("10.000000 20.000000 m"), "{p}");
    }
    #[test]
    fn a_converted_figure_lies_where_the_interpreter_draws() {
        let eps = "%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 10 20 110 100\n10 20 100 80 rectfill";
        let numbers = |text: &str| -> Vec<f64> { text.split_whitespace().filter_map(|word| word.parse().ok()).collect() };
        for options in [" clip epstopdf", "", " llx=5 lly=10 urx=95 ury=70 rwi=450 clip", " angle=30 rhi=1600", " hscale=50 vscale=-70 hoffset=3"] {
            let special = format!("PSfile=\"figure\"{options}");
            let mut i = Interpreter::new();
            let drawn = i.special(&special, 7., 9., |_| Some(eps.into())).unwrap().unwrap();
            let clip = drawn.split_once("W n\n").map(|(clip, _)| clip.to_string());
            let first = drawn.split("d\n").nth(1).unwrap().lines().next().unwrap();
            let corner = numbers(first);
            i.form = Some(("Im1".into(), 100., 80.));
            let placed = i.special(&special, 7., 9., |_| panic!("the file is not needed")).unwrap().unwrap();
            assert!(placed.ends_with(" cm\n/Im1 Do\nQ\n") && i.form.is_none(), "{placed}");
            let matrix = numbers(placed.lines().find(|line| line.ends_with(" cm")).unwrap());
            assert!((matrix[4] - corner[0]).abs() < 1e-4 && (matrix[5] - corner[1]).abs() < 1e-4, "{options}: {drawn} {placed}");
            assert_eq!(placed.split_once("W n\n").map(|(clip, _)| clip.to_string()), clip, "{options}");
        }
    }
    #[test]
    fn a_figure_in_work_gives_way_to_its_form() {
        let mut i = Interpreter::new();
        let start = std::time::Instant::now();
        i.form_ready = Some(Box::new(move || start.elapsed().as_millis() > 200));
        let program = b"0 0 5 5 rectfill {1 pop} loop";
        assert!(i.special("PSfile=\"in work\"", 0., 0., |_| Some(program.to_vec())).is_err());
        assert!(i.stopped_for_form() && start.elapsed() < MAX_TIME / 2);
        assert!(i.take_partial().is_empty() && i.shading_resources().is_empty());
        // What was cut short is not taken for the whole drawing later.
        assert!(DRAWN.lock().unwrap().iter().all(|drawn| !drawn.key.0.contains("in work")));
    }
    #[test]
    fn repstopdf_stands_in_where_the_result_is_that_of_tex() {
        let head = "%!PS-Adobe-3.0 EPSF-3.0\n";
        let cropped = |text: &str| cropped_as_repstopdf(text.as_bytes());
        assert_eq!(cropped(&format!("{head}%%BoundingBox: 1 2 3 4\n%%EndComments\n")), Some(false));
        assert_eq!(cropped(&format!("{head}%%BoundingBox: 1 2 3 4 1 2 3 4\n").replace('\n', "\r")), Some(false));
        assert_eq!(cropped(&format!("{head}%%HiResBoundingBox: 1.5 2 3 4\n%%BoundingBox: 1 2 3 4\n")), Some(true));
        for text in [
            "%!PS-Adobe-3.0\n%%BoundingBox: 1 2 3 4\n".into(),
            format!("{head}%%BoundingBox: (atend)\n%%EndComments\n%%BoundingBox: 1 2 3 4\n"),
            format!("{head}%%EndComments\n%%BoundingBox: 1 2 3 4\n"),
            format!("{head}%%BoundingBox: 1 2 3 4\n<< /PageSize [50 60] >> setpagedevice showpage"),
        ] {
            assert_eq!(cropped(&text), None, "{text}");
        }
    }
    #[test]
    fn image_data_does_not_hold_up_the_search_for_the_page_size() {
        // An image is a mark, whatever comes behind it.
        let image = "%!\n%%BoundingBox: 0 0 9 9\n1 1 8 [1 0 0 1 0 0] {(\0)} image << /PageSize [50 50] >> setpagedevice showpage";
        assert_eq!(eps_page_size(image.as_bytes()), Some((9., 9.)));
    }
    /// The sizes are those of the PDF that epstopdf (Ghostscript 10.02) writes.
    #[test]
    fn epstopdf_page_size_is_the_one_the_program_sets_before_it_draws() {
        let page = "<< /PageSize [400 200] /ImagingBBox null >> setpagedevice";
        let changed = "<< /PageSize [400 200] >> { /v exch def /k exch def \
            currentpagedevice k known { currentpagedevice k get 0 get v 0 get ne \
            { << k v >> setpagedevice } if } if } forall";
        let set = Some((400., 200.));
        let turned = Some((200., 400.));
        let size_of_box = Some((360., 262.));
        for (program, size) in [
            (page.into(), set),
            (format!("/s {{ {page} }} def s"), set),
            (format!("10 20 translate 2 2 scale {page}"), set),
            (format!("{{ {page} }} stopped pop"), set),
            ("letter".into(), Some((612., 792.))),
            ("/a4 where {pop a4} if".into(), Some((595., 842.))),
            ("/f {letter} bind def f".into(), Some((612., 792.))),
            ("/f {letter} bind def /setpagedevice {pop} def f".into(), size_of_box),
            ("statusdict /setpageparams known {statusdict begin 400 200 0 1 setpageparams end} if".into(), set),
            ("statusdict begin 400 200 0 0 setpageparams end".into(), set),
            ("% letter".into(), size_of_box),
            ("/letter {} def letter".into(), size_of_box),
            // ps2eps switches setpagedevice off.
            ("userdict /setpagedevice /pop load put letter statusdict begin 400 200 0 1 setpageparams end".into(), size_of_box),
            (format!("<< /PageSize [30 40] >> setpagedevice {page}"), set),
            (format!("/F /Helvetica findfont 9 scalefont def {page}"), set),
            (changed.into(), set),
            (changed.replace("400 200", "360 262"), size_of_box),
            (format!("/s {{ {page} }} def"), size_of_box),
            (format!("false {{ {page} }} if"), size_of_box),
            (format!("% {page}"), size_of_box),
            (format!("save {page} restore"), size_of_box),
            ("<< /Policies << /PageSize 3 >> >> setpagedevice".into(), size_of_box),
            ("<< /PageSize [0 200] >> setpagedevice".into(), size_of_box),
            ("<< /PageSize [1e300 200] >> setpagedevice".into(), size_of_box),
            ("<< /PageSize [400] >> setpagedevice".into(), size_of_box),
            ("<< /PageSize null >> setpagedevice".into(), size_of_box),
            ("setpagedevice".into(), size_of_box),
            (format!("{{}} loop {page}"), size_of_box),
            (format!("{page} << /Orientation 0 >> setpagedevice"), set),
            (format!("{page} << /Orientation 1 >> setpagedevice"), turned),
            (format!("{page} << /Orientation 2 >> setpagedevice"), set),
            (format!("<< /Orientation 3 >> setpagedevice {page}"), turned),
            (format!("{page} << /Orientation 1 >> setpagedevice initgraphics"), turned),
            (format!("{page} << /Orientation 1 >> setpagedevice << /Orientation null >> setpagedevice"), set),
            ("<< /Orientation 1 >> setpagedevice".into(), Some((262., 360.))),
            (format!("{page} << /Orientation 4 >> setpagedevice"), set),
        ] {
            let eps = format!("%!PS-Adobe-3.0\n%%BoundingBox: 50 40 410 302\n{program}\n0 0 5 5 rectfill showpage\n");
            assert_eq!(eps_page_size(eps.as_bytes()), size, "{program}");
        }
        // Only the first page is included, and only showpage ends a page in time.
        for program in [format!("showpage {page}"), format!("{page} 0 0 5 5 rectfill")] {
            let eps = format!("%!PS\n%%BoundingBox: 0 0 9 9\n{program}\n");
            assert_eq!(eps_page_size(eps.as_bytes()), Some((9., 9.)), "{program}");
        }
    }
    /// The pages are those of the PDF files that epstopdf and xdvipdfmx (Ghostscript
    /// 10.02) make.
    #[test]
    fn the_first_page_of_a_figure_follows_the_rules_of_the_converter() {
        let sheet = |[width, height]: [f64; 2]| [0., 0., width, height];
        let (paper, a0) = (sheet(default_paper()), [0., 0., 2384., 3370.]);
        let (eps, end) = ("%!PS-Adobe-3.0 EPSF-3.0\n", "%%EndComments\nshowpage\n");
        let (one, two) = ([10., 20., 210., 80.], [1., 2., 3., 4.]);
        let (first, second) = ("%%BoundingBox: 10 20 210 80", "%%BoundingBox: 1 2 3 4");
        let exact = "%%HiResBoundingBox: 1 2 3 4";
        for (file, epstopdf, xdvipdfmx) in [
            (format!("{eps}{first}\n{end}"), one, one),
            (format!("{eps}{first}\n{end}").replace('\n', "\r"), one, one),
            (format!("{eps}{first}\r\n{end}"), one, one),
            // Acrobat writes a second box into the same line.
            (format!("{eps}{first} 0 0 612 792\n{end}"), one, one),
            (format!("{eps}{first}pt\n{end}"), one, one),
            (format!("{eps}%%BoundingBox: 1 2 3\n{first}\n{end}"), one, one),
            (format!("{eps}\n{first}\n{second}\n{end}"), one, one),
            (format!("{eps}{end}{first}\n"), paper, a0),
            (format!("{eps}/a 1 def\n{first}\n{end}"), paper, one),
            (format!("{eps}{end}"), paper, a0),
            (format!("{eps}{exact}\n{first}\n{end}"), one, two),
            (format!("{eps}{first}\n{exact}\n{end}"), one, two),
            (format!("{eps}{first}\n{end}{exact}\n"), one, one),
            (format!("{eps}%%BoundingBox: (atend)\n{end}{first}\n{second}\n"), one, a0),
            (format!("{eps}%%BoundingBox: (atend)\nshowpage\n{first}\n"), one, a0),
            (format!("{eps}%%BoundingBox: (atend)\n{end}"), paper, a0),
            (format!("{eps}{end}%%BoundingBox: (atend)\n{first}\n"), paper, a0),
            (format!("%!PS-Adobe-2.0\n{first}\n{end}"), one, a0),
            (format!("save\n{first}\n{end}"), paper, a0),
        ] {
            assert_eq!(first_page(file.as_bytes(), true), epstopdf, "{file}");
            assert_eq!(first_page(file.as_bytes(), false), xdvipdfmx, "{file}");
        }
        // Without a page there is no PDF.
        for file in ["%%BoundingBox: 0 0 0 0", "%%BoundingBox: 9 9 1 1", "%%BoundingBox: 0 0 20000 20000"] {
            assert_eq!(eps_page_size(format!("{eps}{file}\n{end}").as_bytes()), None, "{file}");
        }
    }
    #[test]
    fn what_a_printer_driver_puts_before_a_figure_is_left_out() {
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 90 50\n%%EndComments\n0 0 5 5 rectfill showpage\n".to_vec();
        let dos = [&[0xc5, 0xd0, 0xd3, 0xc6, 30, 0, 0, 0, eps.len() as u8, 0, 0, 0][..], &[0; 18], &eps, b"picture"].concat();
        for file in [eps.clone(), [b"\x04", &eps[..]].concat(), [b"\x1b%-12345X@PJL JOB\n@PJL ENTER LANGUAGE = POSTSCRIPT\n", &eps[..]].concat(), dos,
            eps.iter().map(|b| *b as char).collect::<String>().replace("Comments\n", "Comments\n\x1b%-12345X@PJL SET X\n@PJL SET (\n\x04%!PS\n").into_bytes()] {
            assert_eq!(eps_page_size(&file), Some((90., 50.)));
            let drawn = Interpreter::new().special("PSfile=\"f\" clip epstopdf", 0., 0., |_| Some(file.clone()));
            assert!(drawn.unwrap().unwrap().contains("5.000000 5.000000 l"));
        }
    }
    #[test]
    fn epstopdf_draws_on_the_page_that_the_program_sets() {
        let draw = |setup: &str, args: &str| {
            let eps = format!("%!PS-Adobe-3.0 EPSF-3.0\n%%HiResBoundingBox: 50.4 40.4 409.6 301.6\n%%BoundingBox: 50 40 410 302\n{setup}\n85 65 20 50 rectfill showpage\n");
            Interpreter::new()
                .special(&format!("PSfile=\"g.eps\" {args}"), 10., 20., |_| Some(eps.clone().into_bytes()))
                .unwrap()
                .unwrap()
        };
        let page = "3 setlinewidth 5 7 translate 2 2 scale 0 0 1 1 rectclip << /PageSize [400 200] >> setpagedevice";
        let clipped = |w: f64, h: f64| {
            format!("10.000000 20.000000 m\n{0:.6} 20.000000 l\n{0:.6} {1:.6} l\n10.000000 {1:.6} l\nh\nW n\n0 g 0 G\n1.000000 w\n", 10. + w, 20. + h)
        };
        // The clip is the whole page and the program's own set-up is gone.
        let drawn = draw(page, "clip epstopdf");
        assert_eq!(drawn.matches("W n").count(), 1, "{drawn}");
        assert!(drawn.contains(&clipped(400., 200.)), "{drawn}");
        assert!(drawn.contains("95.000000 85.000000 m"), "{drawn}");
        // Without a page size the box stays, but the origin moves all the same.
        let drawn = draw("<< /Policies << /PageSize 3 >> >> setpagedevice", "clip epstopdf");
        assert!(drawn.contains(&clipped(360., 262.)), "{drawn}");
        assert!(drawn.contains("95.000000 85.000000 m"), "{drawn}");
        let drawn = draw("", "clip epstopdf");
        assert!(drawn.contains(&clipped(360., 262.)), "{drawn}");
        assert!(drawn.contains("45.000000 45.000000 m"), "{drawn}");
        // What an earlier figure defines does not count.
        let mut i = Interpreter::new();
        let drawn = ["userdict /setpagedevice /pop load put", "<< /PageSize [400 200] >> setpagedevice"].map(|setup| {
            let eps = format!("%!PS-Adobe-3.0\n%%BoundingBox: 50 40 410 302\n{setup}\n85 65 20 50 rectfill showpage\n");
            i.special("PSfile=\"g.eps\" clip epstopdf", 10., 20., |_| Some(eps.clone().into_bytes())).unwrap().unwrap()
        });
        assert!(drawn[0].contains("45.000000 45.000000 m"), "{}", drawn[0]);
        assert!(drawn[1].contains("95.000000 85.000000 m"), "{}", drawn[1]);
        // The same with xdvipdfmx, whose special gives the size that TeX read.
        let drawn = draw("%%EndComments\n<< /PageSize [400 200] >> setpagedevice", "llx=0 lly=0 urx=360 ury=262");
        assert!(drawn.contains(&clipped(400., 200.)), "{drawn}");
        assert!(drawn.contains("95.000000 85.000000 m"), "{drawn}");
        // The rectangle 85 65 20 50 on the turned page, from Ghostscript's matrices.
        for (orientation, page, corner) in [(1, (200., 400.), "145.000000 105.000000 m"), (2, (400., 200.), "325.000000 155.000000 m"), (3, (200., 400.), "75.000000 335.000000 m")] {
            let drawn = draw(&format!("<< /PageSize [400 200] >> setpagedevice << /Orientation {orientation} >> setpagedevice"), "clip epstopdf");
            assert!(drawn.contains(&clipped(page.0, page.1)), "{drawn}");
            assert!(drawn.contains(corner), "{drawn}");
        }
    }
    /// The drawing of a figure with a box of 100 by 100, and the warning.
    fn figure(program: &str) -> (String, Option<String>) {
        let eps = format!("%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 100 100\n{program}\n");
        let mut i = Interpreter::new();
        let result = i.special("PSfile=\"f\"", 0., 0., |_| Some(eps.clone().into_bytes()));
        match result {
            Ok(out) => (out.unwrap(), None),
            Err(error) => (i.take_partial(), Some(error)),
        }
    }
    #[test]
    fn tokens_in_binary_form_mean_the_same_as_in_text() {
        let drawn = |program: &[u8]| {
            let eps = [b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 100 100\n", program].concat();
            Interpreter::new().special("PSfile=\"f\"", 0., 0., |_| Some(eps.clone()))
        };
        let text = drawn(b"/r{10 20 -5 1.5 rectfill} def r 3 2 9 2.5 rectfill").unwrap();
        assert_eq!(text.as_ref().unwrap().matches("f\n").count(), 2);
        // Names end where such a token begins.
        let numbers = b"/r{\x88\x0a\x86\0\x14\x88\xfb\x8a\x3f\xc0\0\0\x92\x80}\x92\x33r\x95\x20\0\x02\0\x03\0\x02\x92\x02\x92\x75\x89\x01\0\0\0\x12\x8b\0\0\x20\x40\x91\x80\x92\x64\x92\x3f";
        assert_eq!(drawn(numbers).unwrap(), text);
        let strings = b"\x8e\x02ab length 2 ne \x8f\0\x01c\x90\x01\0c ne or \x8d\0or {nosuch} if";
        assert!(drawn(strings).is_ok());
        for cut in [&b"\x84\0\0"[..], b"\x8e\x05ab", b"\x95\x20\xff\xff\0", b"\x92", b"\x92\xff", b"\x80\0\0\0\x9f"] {
            assert!(drawn(cut).is_err(), "{cut:?}");
        }
    }
    #[test]
    fn a_zero_byte_is_white_space() {
        let spaced = figure("/s 4 string def s 0 (12) putinterval 0 0 s cvi\09 rectfill\0");
        assert_eq!(spaced, figure("0 0 12 9 rectfill"));
    }
    #[test]
    fn a_figure_is_its_first_page() {
        let page = "0 0 30 30 rectfill showpage";
        let first = figure(page);
        assert!(first.0.contains("30.000000 30.000000 l") && first.1.is_none());
        assert_eq!(figure(&format!("{page} 50 50 9 9 rectfill nosuchoperator")), first);
        assert_eq!(figure(&format!("{{{page}}} stopped {{50 50 9 9 rectfill}} if")), first);
        assert_eq!(figure(&format!("/showpage {{}} def {page} 9 9 rectfill")).0.matches("Q\n").count(), 1);
    }
    #[test]
    fn an_empty_clip_hides_what_is_drawn_until_it_is_gone() {
        let mark = "0 0 9 9 rectfill";
        let shown = figure(mark);
        let image = "2 1 8 [2 0 0 1 0 0] currentfile /ASCIIHexDecode filter image\n4080>\n";
        let shade = "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 9 0] /Function << /FunctionType 2 /Domain [0 1] /N 1 >> >> shfill";
        for clip in ["newpath clip", "newpath eoclip", "newpath 5 5 moveto clip", "[] rectclip", "5 5 0 20 rectclip", "newpath clip 0 0 50 50 rectclip", "nulldevice", "nulldevice initclip"] {
            for drawing in ["0 0 30 30 rectfill", "0 0 moveto 9 9 lineto stroke", image, shade] {
                assert_eq!(figure(&format!("gsave {clip} {drawing} grestore {mark}")), shown, "{clip} {drawing}");
            }
        }
        assert_eq!(figure(&format!("newpath clip 0 0 30 30 rectfill initclip {mark}")), shown);
        assert_eq!(figure(&format!("clipsave newpath clip 0 0 30 30 rectfill cliprestore {mark}")), shown);
        assert_eq!(figure(&format!("save newpath clip 0 0 30 30 rectfill restore {mark}")), shown);
        assert!(figure("5 5 moveto 0 0 9 9 rectclip currentpoint").1.unwrap().contains("nocurrentpoint"));
        // Its outline is a point.
        assert_eq!(figure(&format!("gsave newpath clip clippath pathbbox 3 -1 roll eq 3 1 roll eq and grestore {{{mark}}} if")), shown);
    }
    #[test]
    fn transfer_functions_and_blend_modes_reach_the_pdf() {
        let run = |program: &str| {
            let mut i = Interpreter::new();
            let out = i.special("PSfile=\"f\"", 0., 0., |_| Some(program.as_bytes().to_vec())).unwrap().unwrap();
            (out, i.shading_resources())
        };
        let draw = "0 0 9 9 rectfill";
        let image = "2 1 8 [2 0 0 1 0 0] <4080> image";
        let shade = "<< /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 9 0] /Function << /FunctionType 2 /Domain [0 1] /N 1 >> >> shfill";
        for drawing in [draw, "0 0 moveto 9 9 lineto stroke", image, shade] {
            let (out, resources) = run(&format!("{{1 exch sub}} settransfer {drawing}"));
            assert_eq!(out.matches("/PSTstate0 gs").count(), 1, "{out}");
            assert_eq!(resources[0].objects[1].dictionary, "/Type /ExtGState /TR @@0@@");
            let samples = resources[0].objects[0].data.as_ref().unwrap();
            assert!(samples.len() == 256 && (0..256).all(|i| samples[i] as usize == 255 - i));
        }
        let (_, resources) = run(&format!("{{}} {{pop 1}} {{1 mul}} {{pop 0}} setcolortransfer {draw}"));
        assert_eq!(resources[0].objects[2].dictionary, "/Type /ExtGState /TR [/Identity @@0@@ /Identity @@1@@]");
        assert!(run(&format!("{{1 exch sub}} settransfer initgraphics {draw}")).0.contains("/PSTstate0 gs"));
        // What changes nothing leaves nothing behind.
        for program in ["{} settransfer", "{1 mul} settransfer", "{} {} {} {} setcolortransfer", "{1 exch sub} settransfer {} settransfer",
            "{0 max 1 min} bind settransfer",
            "gsave {1 exch sub} settransfer grestore", "/Multiply .setblendmode /Normal .setblendmode"] {
            assert_eq!(run(&format!("{program} {draw}")).0, run(draw).0, "{program}");
        }
        let (out, resources) = run(&format!("/Multiply .setblendmode {draw} initgraphics {draw} /Multiply .setblendmode {draw}"));
        assert!(out.matches("/PSTstate0 gs").count() == 2 && resources.len() == 1, "{out}");
        assert_eq!(resources[0].objects[0].dictionary, "/Type /ExtGState /BM /Multiply");
    }
    #[test]
    fn a_pen_is_stretched_like_the_drawing() {
        // A line across, twice as thick as the one along; both 100 long.
        let (out, error) = figure("gsave 2 .5 scale 3 setlinewidth 5 20 moveto 5 120 lineto stroke grestore 4 setlinewidth 0 0 moveto 9 9 lineto stroke");
        assert_eq!(error, None);
        assert!(out.contains("\n3.000000 w\n") && out.contains("2.000000000 0.000000000 0.000000000 0.500000000 0 0 cm\n5.000000 20.000000 m\n5.000000 120.000000 l\nS"), "{out}");
        assert!(out.contains("0.000000 0.000000 m\n9.000000 9.000000 l\nS"), "{out}");
        // The matrix of rectstroke and ustroke is for the pen alone.
        for program in ["3 setlinewidth 10 10 40 20 [2 0 0 .5 0 0] rectstroke", "3 setlinewidth {10 10 50 30 setbbox 10 10 moveto 50 10 lineto 50 30 lineto 10 30 lineto closepath} [2 0 0 .5 0 0] ustroke"] {
            let (out, _) = figure(&format!("{program} 0 0 5 5 rectfill"));
            assert!(out.contains("0.500000000 0 0 cm\n5.000000 20.000000 m\n25.000000 20.000000 l\n25.000000 60.000000 l"), "{out}");
            assert!(out.contains("5.000000 5.000000 l"), "{out}");
        }
        let (out, _) = figure("1 0 scale 0 0 moveto 9 9 lineto stroke 30 rotate 0 0 moveto 9 9 lineto stroke");
        assert!(!out.contains(" cm\n") && !out.contains("NaN"), "{out}");
    }
    #[test]
    fn positions_do_not_show_the_end_of_single_precision() {
        let (out, _) = figure("248.55 1 mul 205.6149 1 mul moveto 0.3 0 rlineto stroke");
        assert!(out.contains("248.550000 205.614900 m\n248.850000 205.614900 l"), "{out}");
    }
    #[test]
    fn a_negative_line_width_counts_without_its_sign() {
        let out = figure("-7 setlinewidth currentlinewidth 7 eq {0 0 moveto 9 0 lineto stroke} if");
        assert!(out.0.contains("\n7.000000 w\n") && out.1.is_none(), "{out:?}");
    }
    #[test]
    fn pattern_fills_are_shaded_or_left_out() {
        let box_and = |pattern: &str| figure(&format!("0 0 30 30 rectfill {pattern} makepattern setpattern 50 50 9 9 rectfill 0 setgray 0 0 7 7 rectfill"));
        let (out, error) = box_and("<< /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /PaintProc {pop} >> matrix");
        // Black all over would be worse than nothing.
        assert!(!out.contains("50.000000 50.000000 m") && out.contains("30.000000 30.000000 l"), "{out}");
        assert!(out.contains("7.000000 7.000000 l"), "{out}");
        assert!(error.unwrap().contains("pattern"));
        let (out, error) = box_and("2 2 scale << /PatternType 2 /Shading << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 1 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >> [3 0 0 3 0 0]");
        assert_eq!(error, None);
        assert!(out.contains("W n\n6.0000000000 0.0000000000 0.0000000000 6.0000000000 0.0000000000 0.0000000000 cm\n/PSTshade0 sh"), "{out}");
    }
    #[test]
    fn a_shading_may_change_its_pattern_while_it_is_worked_out() {
        let (out, error) = figure("/P << /PatternType 2 /Shading << /ShadingType 2 /ColorSpace [/Separation /x /DeviceGray {P /Shading 1 put}]
            /Coords [0 0 9 0] /Function << /FunctionType 2 /Domain [0 1] /N 1 >> >> >> matrix makepattern def P setpattern 0 0 9 9 rectfill");
        assert!(out.contains("sh") && error.is_none(), "{out} {error:?}");
    }
    #[test]
    fn a_cie_based_space_is_worked_out_once() {
        let mut i = Interpreter::new();
        i.special("pst: /s [/CIEBasedABC << /WhitePoint [0.95 1 1.09] /DecodeABC [{dup mul} dup dup] >>] def s setcolorspace 0 setgray s setcolorspace", 0., 0., |_| None).unwrap();
        assert_eq!(i.shadings.len(), 1);
        assert_eq!(i.graphics.color_resource, "/DeviceGray");
    }
    /// One TrueType collection: a face per name, with no glyph names and with one
    /// glyph for "A", a square whose side is 100 times the number of the face.
    fn collection(names: &[&str]) -> Vec<u8> {
        let words = |v: &[i32]| v.iter().flat_map(|n| (*n as u16).to_be_bytes()).collect::<Vec<u8>>();
        let longs = |v: &[u32]| v.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
        let mut out = [b"ttcf".to_vec(), longs(&[0x10000, names.len() as u32]), vec![0; 4 * names.len()]].concat();
        for (face, name) in names.iter().enumerate() {
            let side = 100 * (face as i32 + 1);
            let glyph = [words(&[1, 0, 0, side, side, 3, 0]), vec![1; 4], words(&[0, side, 0, -side, 0, 0, side, 0])].concat();
            let tables = [
                (b"cmap", [words(&[0, 1, 3, 10]), longs(&[12]), words(&[12, 0]), longs(&[28, 0, 1, 65, 65, 1])].concat()),
                (b"glyf", glyph.clone()),
                (b"head", [longs(&[0x10000, 0x10000, 0, 0x5F0F3CF5]), words(&[0, 1000]), vec![0; 16], words(&[0, 0, side, side, 0, 8, 2, 1, 0])].concat()),
                (b"hhea", [longs(&[0x10000]), words(&[800, -200, 0, 500, 0, 0, 500, 1, 0, 0, 0, 0, 0, 0, 0, 2])].concat()),
                (b"hmtx", words(&[500, 0, 500, 0])),
                (b"loca", longs(&[0, 0, glyph.len() as u32])),
                (b"maxp", [longs(&[0x10000]), words(&[2, 4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0])].concat()),
                (b"name", [words(&[0, 1, 18, 1, 0, 0, 6, name.len() as i32, 0]), name.as_bytes().to_vec()].concat()),
                (b"post", [longs(&[0x30000]), vec![0; 28]].concat()),
            ];
            let start = out.len() as u32;
            out[12 + 4 * face..][..4].copy_from_slice(&start.to_be_bytes());
            out.extend([longs(&[0x10000]), words(&[tables.len() as i32, 0, 0, 0])].concat());
            let mut offset = out.len() + 16 * tables.len();
            for (tag, data) in &tables {
                out.extend_from_slice(*tag);
                out.extend(longs(&[0, offset as u32, data.len() as u32]));
                offset += data.len().next_multiple_of(4);
            }
            for (_, mut data) in tables {
                data.resize(data.len().next_multiple_of(4), 0);
                out.extend(data);
            }
        }
        out
    }
    #[test]
    fn standard_fonts_fall_back_to_the_system_collections() {
        let show = |font: &str, files: &[(&str, &[&str])]| {
            let program = format!("pst: 0 0 moveto /{font} findfont 1000 scalefont setfont (A) show currentpoint pop 0 0 5 5 rectfill 1 1 moveto 0 rlineto stroke");
            Interpreter::new().special(&program, 0., 0., |file| {
                files.iter().find(|(name, _)| *name == file).map(|(_, faces)| collection(faces))
            })
        };
        let helvetica = ("/System/Library/Fonts/Helvetica.ttc", &["Helvetica", "Helvetica-Bold", "Helvetica-Oblique"][..]);
        let courier = ("/System/Library/Fonts/Courier.ttc", &["Courier", "Courier-Bold"][..]);
        for (font, files, side, width) in [
            ("Helvetica", vec![helvetica], 100, 500),
            ("Helvetica-Bold", vec![helvetica], 200, 500),
            ("Helvetica-Oblique", vec![helvetica, courier], 300, 500),
            ("Helvetica-BoldOblique", vec![helvetica], 100, 500), // no such face: the first
            ("Courier-Bold", vec![helvetica, courier], 200, 600),
            ("Unknown-Bold", vec![helvetica, courier], 200, 500),
            // What TeX and Ghostscript have comes first.
            ("Helvetica", vec![helvetica, ("uhvr8a.pfb", &["x", "Helvetica"])], 200, 500),
            ("Helvetica", vec![helvetica, ("/usr/share/fonts/opentype/urw-base35/NimbusSans-Regular.otf", &["x", "Helvetica"])], 200, 500),
            // A small TeX Live only; Courier keeps its width.
            ("Helvetica-Bold", vec![("lmsans10-bold.otf", &["LMSans10-Bold"])], 100, 500),
            ("Courier-Oblique", vec![("lmmonolt10-oblique.otf", &["LMMonoLt10-Oblique"])], 100, 600),
            ("Times-Italic", vec![("qtmri.pfb", &["TeXGyreTermes-Italic"])], 100, 500),
        ] {
            let drawn = show(font, &files).unwrap().unwrap();
            assert!(drawn.contains(&format!("{side}.000000 {side}.000000 l")), "{font}: {drawn}");
            assert!(drawn.contains(&format!("{}.000000 1.000000 l", width + 1)), "{font}: {drawn}");
        }
        for font in ["Helvetica", "Symbol"] {
            assert!(show(font, &[]).unwrap_err().contains("invalidfont"), "{font}");
        }
    }
    #[test]
    fn a_font_that_is_only_named_is_set_in_the_standard_font_of_its_kind() {
        for (font, file) in [
            ("Palatino-Roman", "uplr8a.pfb"),
            ("Palatino-Roman", "P052-Roman.otf"),
            ("Palatino-Italic", "/System/Library/Fonts/Palatino.ttc"),
            ("NewCenturySchlbk-Bold", "/usr/share/fonts/opentype/urw-base35/C059-Bold.otf"),
            ("Bookman-Light", "ubkl8a.pfb"),
            ("AvantGarde-DemiOblique", "lmsans10-boldoblique.otf"),
            ("Helvetica-Narrow-Bold", "qhvcb.pfb"),
            ("ArialMT", "uhvr8a.pfb"),
            ("Arial,BoldItalic", "uhvbo8a.pfb"),
            ("ArialNarrow", "uhvr8ac.pfb"),
            ("TimesNewRomanPSMT", "utmr8a.pfb"),
            ("TimesNewRoman,Bold", "utmb8a.pfb"),
            ("CourierNewPS-ItalicMT", "ucrro8a.pfb"),
            ("Verdana-Bold", "uhvb8a.pfb"),
            ("SomeSerif", "utmr8a.pfb"),
            ("NimbusRomNo9L-MediItal", "utmbi8a.pfb"),
            ("Ownfont", "Ownfont.ttf"),
        ] {
            let program = format!("pst: 0 0 moveto /{font} findfont dup /FontName get /{font} ne {{fail}} if 1000 scalefont setfont (A) show");
            let load = |name: &str| (name == file).then(|| collection(&["Any"]));
            let drawn = Interpreter::new().special(&program, 0., 0., load);
            assert!(drawn.as_ref().is_ok_and(|out| out.as_ref().is_some_and(|out| out.contains("100.000000 100.000000 l"))), "{font}: {drawn:?}");
        }
    }
    #[test]
    fn courier_for_another_kind_of_font_is_reported_once() {
        let mut i = Interpreter::new();
        let mut show = |font: &str| {
            let eps = format!("%!PS\n%%BoundingBox: 0 0 100 100\n%%EndComments\n0 0 moveto /{font} findfont 1000 scalefont setfont (A) show showpage\n");
            let drawn = i.special("PSfile=\"f\" epstopdf", 0., 0., |name| match name {
                "f" => Some(eps.clone().into_bytes()),
                "ucrr8a.pfb" => Some(collection(&["Courier"])),
                _ => None,
            });
            drawn.map(|out| out.unwrap()).map_err(|error| (error, i.take_partial()))
        };
        // Naming a font is not using it: gnuplot names a Japanese one in every file.
        assert!(show("Ryumin-Light-H findfont pop /Courier").unwrap().contains("100.000000 100.000000 l"));
        let (warning, drawn) = show("Tahoma").unwrap_err();
        assert!(warning.contains("Tahoma") && drawn.contains("100.000000 100.000000 l"), "{warning}");
        assert!(show("Tahoma").is_ok());
        assert!(show("Wingdings").unwrap_err().0.contains(": Wingdings"));
        // A program can make names of a megabyte, a new one each time.
        assert!(show(&"x".repeat(1000)).unwrap().contains("100.000000 100.000000 l"));
        assert!(i.missing_fonts.iter().chain(i.unlike_fonts.keys()).all(|name| name.len() < 1000));
    }
    #[test]
    fn bounded_execution() {
        let mut i = Interpreter::new();
        assert!(i.special("pst: {} loop", 0., 0., |_| None).is_err());
    }
    #[test]
    fn deep_procedure_nesting_and_cyclic_bind_return_limitcheck() {
        let mut i = Interpreter::new();
        let deep = format!("pst: {}{}", "{".repeat(1000), "}".repeat(1000));
        let err = i.special(&deep, 0., 0., |_| None).unwrap_err();
        assert!(err.contains("limitcheck"), "{err}");

        let mut i = Interpreter::new();
        let err = i
            .special("pst: [0] cvx dup 0 1 index put bind", 0., 0., |_| None)
            .unwrap_err();
        assert!(err.contains("limitcheck"), "{err}");
    }
    #[test]
    fn arc_handles_huge_and_non_finite_angles_and_preserves_multiples_of_360() {
        let mut i = Interpreter::new();
        i.special("pst: 0 0 10 0 1e20 arcn", 0., 0., |_| None).unwrap();
        let mut i = Interpreter::new();
        i.special("pst: 0 0 10 0 -1e20 arc", 0., 0., |_| None).unwrap();

        let mut i = Interpreter::new();
        assert!(i.arc(0., 0., 10., 0., f64::NAN, true).is_err());
        assert!(i.arc(0., 0., 10., 0., f64::INFINITY, false).is_err());

        // Exact multiples of 360 keep the same sweep semantics as repeated +/-360.
        let mut i = Interpreter::new();
        i.arc(0., 0., 10., 0., 360., true).unwrap();
        assert_eq!(i.graphics.path.len(), 2); // Move + 1 zero-sweep curve
        let mut i = Interpreter::new();
        i.arc(0., 0., 10., 0., -360., true).unwrap();
        assert_eq!(i.graphics.path.len(), 5); // Move + 4 quarter-circle curves
        let mut i = Interpreter::new();
        i.arc(0., 0., 10., 0., -360., false).unwrap();
        assert_eq!(i.graphics.path.len(), 2); // Move + 1 zero-sweep curve
    }
    #[test]
    fn reader_rejects_invalid_radix_and_keeps_nan_inf_as_words() {
        for bad in ["pst: 1#0", "pst: 37#0", "pst: 0#0"] {
            let mut i = Interpreter::new();
            assert!(i.special(bad, 0., 0., |_| None).is_err(), "{bad}");
        }
        let tokens = Reader {
            bytes: b"NaN inf -inf infinity 16#FF",
            pos: 0,
            one: false,
        }
        .values(None)
        .unwrap();
        assert!(matches!(&tokens[0], Value::Word(w) if w == "NaN"));
        assert!(matches!(&tokens[1], Value::Word(w) if w == "inf"));
        assert!(matches!(&tokens[2], Value::Word(w) if w == "-inf"));
        assert!(matches!(&tokens[3], Value::Word(w) if w == "infinity"));
        assert!(matches!(&tokens[4], Value::Number(n) if (*n - 255.).abs() < 1e-12));
    }
    #[test]
    fn font_directory_encodings_and_patterns_are_available() {
        let mut i = Interpreter::new();
        i.budget = 10_000;
        i.execute_bytes(
            b"FontDirectory type /dicttype eq \
              StandardEncoding length 256 eq and \
              ISOLatin1Encoding 45 get /minus eq and \
              StandardEncoding 45 get /hyphen eq and \
              /Pattern setcolorspace \
              << /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /PaintProc {} >> \
              matrix makepattern setpattern",
        )
        .unwrap();
        assert!(i.pop().unwrap().boolean().unwrap());
        assert!(i.current_file.is_none());
        assert!(i.loader.is_none());
        assert!(i.execute_loaded(b"undefined_op_for_guard_test", &mut |_| None).is_err());
        assert!(i.current_file.is_none());
        assert!(i.loader.is_none());
    }
    #[test]
    fn limits_end_every_program_and_cannot_be_caught() {
        for program in ["{{} loop} stopped 0 0 9 9 rectfill", "{ { {} loop } stopped pop } loop"] {
            let mut i = Interpreter::new();
            i.budget = 200_000;
            let error = i.execute_bytes(program.as_bytes()).unwrap_err();
            assert!(error.contains("budget"), "{error}");
            assert!(i.output.is_empty());
        }
        let mut i = Interpreter::new();
        i.budget = MAX_STEPS;
        i.deadline = Some(std::time::Instant::now());
        let error = i.execute_bytes(b"{ { {} loop } stopped pop } loop").unwrap_err();
        assert!(error.contains("time"), "{error}");
        // An error of the program itself can be caught, over and over.
        i.fatal = false;
        i.deadline = None;
        i.execute_bytes(b"1 1 100 {pop {nosuch} stopped not {stop} if} for").unwrap();
    }
    #[test]
    fn a_program_cannot_take_all_memory() {
        for program in [
            "pst: 0 0 9 9 rectfill { 1000000 array } loop",
            "pst: 0 0 9 9 rectfill /d 9 dict def 0 { 1 add dup 1000000 string d 3 1 roll put } loop",
            "pst: 0 0 9 9 rectfill 0 0 moveto 1000000 {1 1 lineto} repeat {gsave} loop",
        ] {
            let mut i = Interpreter::new();
            let error = i.special(program, 0., 0., |_| None).unwrap_err();
            assert!(error.contains("limitcheck: memory"), "{program}: {error}");
            assert!(i.take_partial().contains("9.000000 9.000000 l"));
        }
        // What is thrown away does not count.
        let mut i = Interpreter::new();
        i.special("pst: 1000 { 1000000 string pop } repeat", 0., 0., |_| None).unwrap();
        assert!(i.vm.collect(0) < 1 << 20);
    }
    #[test]
    fn a_figure_leaves_nothing_behind_for_the_next_one() {
        let mut i = Interpreter::new();
        let clean = i.special("PSfile=\"next\"", 1., 2., |_| Some(b"0 0 9 9 rectfill".to_vec())).unwrap();
        for figure in [
            "/rectfill {} def true setglobal globaldict /moveto {} put currentdict (x) cvn 1 put",
            "save gsave gsave 5 5 scale 9 dict begin 1 2 3",
            "grestore grestore grestoreall 1 0 0 setrgbcolor 3 setlinewidth nosuchoperator",
            "userdict noaccess globaldict noaccess",
        ] {
            let _ = i.special("PSfile=\"f\" clip", 1., 2., |_| Some(figure.as_bytes().to_vec()));
            i.take_partial();
            assert_eq!(i.special("PSfile=\"next\"", 1., 2., |_| Some(b"0 0 9 9 rectfill".to_vec())).unwrap(), clean, "{figure}");
            assert!(i.stack.is_empty() && i.saved.is_empty() && i.dicts.len() == 3 && i.vm.saves() == 0, "{figure}");
        }
        // Definitions of the TeX page itself stay.
        i.special("ps: /kept 7 def", 0., 0., |_| None).unwrap();
        let _ = i.special("PSfile=\"f\"", 0., 0., |_| Some(b"/kept 1 def save".to_vec()));
        i.special("ps: kept 7 ne {nosuch} if", 0., 0., |_| None).unwrap();
    }
    #[test]
    fn a_figure_rounds_to_fine_device_pixels() {
        let mut i = Interpreter::new();
        // What MetaPost writes to make a line half a point wide.
        let eps = b"%%BoundingBox: 0 0 9 9\n0 0.5 dtransform truncate idtransform setlinewidth pop 0 0 moveto 9 0 lineto stroke".to_vec();
        let out = i.special("PSfile=\"f\"", 0., 0., |_| Some(eps.clone())).unwrap().unwrap();
        assert!(out.contains("\n0.500000 w\n") && out.contains("9.000000 0.000000 l"), "{out}");
    }
    #[test]
    fn immediate_names_and_shared_procedures_work() {
        let mut i = Interpreter::new();
        i.budget = 10_000;
        i.execute_bytes(b"/v 3 def /p {//v} def /v 4 def p 3 eq").unwrap();
        assert!(i.stack.pop().unwrap().boolean().unwrap());
        // As in the prolog of Ghostscript's ps2write: two procedures contain each other.
        i.execute_bytes(b"/a {1 pop} def /b {//a exec} def //a 0 //b put /c {//b exec} bind pop").unwrap();
        i.execute_bytes(b"/8#9 {5} def 8#9 8#17 add 20 eq (a) <~AH~> length 1 eq exch pop and").unwrap();
        assert!(i.stack.pop().unwrap().boolean().unwrap());
    }
    #[test]
    fn statusdict_trays_and_printer_commands_match_ghostscript() {
        let eps = |cmd: &str| {
            format!("%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 30 80 380 800\n%%EndComments\n{cmd}\n30 80 100 100 rectfill\nshowpage\n%%EOF\n")
        };
        assert_eq!(eps_page_size(eps("statusdict /a4tray get exec").as_bytes()), Some((595., 842.)));
        assert_eq!(eps_page_size(eps("statusdict begin lettertray end").as_bytes()), Some((612., 792.)));
        assert_eq!(eps_page_size(eps("statusdict begin 11x17tray end").as_bytes()), Some((792., 1224.)));
        assert_eq!(eps_page_size(eps("statusdict begin 400 200 1 setpage end").as_bytes()), Some((400., 200.)));
        assert_eq!(eps_page_size(eps("statusdict begin 400 200 0 setpage end").as_bytes()), Some((200., 400.)));
        assert_eq!(eps_page_size(eps("statusdict /a4tray known pop").as_bytes()), Some((350., 720.)));
        // Guardrail: an EPS without a tray keeps its bounding box and clip in xdvipdfmx mode,
        // while one with a tray still clips to the requested viewport.
        assert_eq!(cropped_as_repstopdf(eps("").as_bytes()), Some(false));
        assert_eq!(cropped_as_repstopdf(eps("statusdict /a4tray get exec").as_bytes()), None);
        let clipped = Interpreter::new()
            .special("PSfile=\"f.eps\" llx=50 lly=100 urx=200 ury=300 clip", 0., 0., |_| Some(eps("statusdict /a4tray get exec").into_bytes()))
            .unwrap()
            .unwrap();
        assert!(clipped.contains("150.000000 200.000000 l\n0.000000 200.000000 l\nh\nW n\n"), "{clipped}");
        // Printer commands pop operands and push defaults cleanly without failing.
        for cmd in [
            "statusdict begin 60 setjobtimeout jobtimeout 60 ne {stop} if end",
            "statusdict begin false setduplexmode true settumble end",
            "statusdict begin 10 20 setmargins margins 20 ne {stop} if 10 ne {stop} if end",
            "statusdict begin 1 2 3 setdefaulttimeouts defaulttimeouts 3 ne {stop} if 2 ne {stop} if 1 ne {stop} if end",
            "statusdict begin 2 setpapertray papertray 2 ne {stop} if end",
            "statusdict begin false setdostartpage dostartpage {stop} if end",
            "statusdict begin (Laser) setprintername 16 string printername (Laser) ne {stop} if end",
            "statusdict begin 0 42 setpassword not {stop} if 42 checkpassword not {stop} if end",
            "statusdict begin mark 1 2 setidlefonts idlefonts counttomark 2 ne {stop} if cleartomark end",
            "statusdict begin 0 sccbatch pop pop 0 sccinteractive pop pop 0 9600 0 setsccbatch 0 9600 0 setsccinteractive end",
            "statusdict begin 0 sethardwareiomode 0 setsoftwareiomode false setdosysstart true setallowjobreset end",
            "statusdict begin 0 setdefaultpaperfamily 0 setdefaultpapertray false setdefaulttrayswitch end",
            "statusdict begin 0 eescratch pop 0 1 seteescratch 0 0 printererror 300 setresolution end",
            "statusdict begin diskonline pop diskstatus pop pop pagecount pop pagestackorder pop pagemargin pop 0 setpagemargin end",
            "statusdict begin pageparams pop pop pop pop ramsize pop waittimeout pop manualfeed pop manualfeedtimeout pop end",
            "statusdict begin jobname pop revision pop appletalktype pop pagetype pop prefeed pop end",
        ] {
            let (out, err) = figure(cmd);
            assert!(err.is_none(), "{cmd}: {err:?} {out}");
        }
    }
    #[test]
    fn dvips_rotation_special_turns_in_tex_axes() {
        let mut i = Interpreter::new();
        i.special("ps: gsave currentpoint currentpoint translate 90 neg rotate neg exch neg exch translate", 10., 20., |_| None).unwrap();
        let [a, b, c, d, e, f] = i.text_matrix();
        assert!(a.abs() < 1e-9 && (b - 1.).abs() < 1e-9 && (c + 1.).abs() < 1e-9 && d.abs() < 1e-9, "{a} {b} {c} {d}");
        assert!((e - 30.).abs() < 1e-6 && (f - 10.).abs() < 1e-6, "{e} {f}");
        i.special("ps: currentpoint grestore moveto", 10., 20., |_| None).unwrap();
        let m = i.text_matrix();
        assert!((m[0] - 1.).abs() < 1e-9 && m[1].abs() < 1e-9 && m[4].abs() < 1e-6 && m[5].abs() < 1e-6, "{m:?}");
        // Plain ps: rotate without dvips.def's prefix stays in PostScript's y-up axes.
        i.special("ps: gsave 90 neg rotate", 0., 0., |_| None).unwrap();
        let [a, b, ..] = i.text_matrix();
        assert!(a.abs() < 1e-9 && (b + 1.).abs() < 1e-9, "{a} {b}");
    }
    #[test]
    fn pstricks_putbegin_clears_stv_to_avoid_double_nodescale() {
        let mut i = Interpreter::new();
        let header = br#"
            /tx@Dict 32 dict def
            tx@Dict begin
              /CM { matrix currentmatrix } def
              /CP /currentpoint load def
              /T /translate load def
              /TMatrix { } def
              /STP { .996264 dup scale } def
              /STV { SDict begin normalscale end STP } def
              /PutCoor { gsave CP T CM STV exch exec moveto setmatrix CP grestore } def
              /PutBegin { /TMatrix [ TMatrix CM ] cvx def CP 4 2 roll T moveto } def
              /PutEnd { CP /TMatrix [ TMatrix setmatrix ] cvx def moveto } def
            end
        "#;
        i.special("header=pstricks.pro", 0., 0., |_| Some(header.to_vec())).unwrap();
        // 14 cm = 398.33841 pt -> 396.85039 bp, 24.5 cm = 697.09221 pt -> 694.48819 bp.
        i.special("PST: tx@Dict begin { 398.33841 697.09221 72 72.27 div dup scale } PutCoor PutBegin end", 0., 0., |_| None).unwrap();
        let [a, b, c, d, e, f] = i.text_matrix();
        assert!((a - 1.).abs() < 1e-9 && b.abs() < 1e-9 && c.abs() < 1e-9 && (d - 1.).abs() < 1e-9);
        assert!((e - 398.33841 * 72. / 72.27).abs() < 1e-4, "e={e}");
        assert!((f - 697.09221 * 72. / 72.27).abs() < 1e-4, "f={f}");
        i.special("PST: tx@Dict begin PutEnd end", 0., 0., |_| None).unwrap();
        // STP for pst: drawings is unaffected.
        let drawn = i.special("pst: tx@Dict begin STP 0 0 100 100 rectfill end", 0., 0., |_| None).unwrap().unwrap();
        assert!(drawn.contains("99.626"), "{drawn}");
    }
    #[test]
    fn slow_threshold_caches_above_one_ms_and_invalidates_on_content_change() {
        assert_eq!(SLOW, std::time::Duration::from_millis(1));
        let special = "PSfile=\"r24i03-cache-invalidation.eps\"";
        let draw_calls = std::cell::Cell::new(0usize);
        let run = |bytes: &[u8], font_bytes: Option<&[u8]>| {
            let mut i = Interpreter::new();
            let mut loader = |path: &str| (path == "r24-font.ttf").then(|| font_bytes.map(|b| b.to_vec())).flatten();
            i.remembered(special, hash(bytes), 10., 20., &mut loader, |interp, load| {
                draw_calls.set(draw_calls.get() + 1);
                let font_len = load("r24-font.ttf").map_or(0, |b| b.len());
                std::thread::sleep(SLOW + std::time::Duration::from_millis(2));
                interp.output += &format!("% len={} font={font_len}\n", bytes.len());
                Ok(())
            })
            .unwrap();
            i.output
        };
        let v1 = b"eps-v1";
        let out1 = run(v1, Some(b"font-v1"));
        assert_eq!(draw_calls.get(), 1);
        assert!(out1.contains("% len=6 font=7"), "{out1}");

        // Same content hash and loaded files reuse the cached drawing without invoking draw again.
        let out2 = run(v1, Some(b"font-v1"));
        assert_eq!(draw_calls.get(), 1);
        assert!(out2.contains("% len=6 font=7"), "{out2}");

        // Changed content invalidates the content-hash key immediately.
        let v2 = b"eps-v2-updated";
        let out3 = run(v2, Some(b"font-v1"));
        assert_eq!(draw_calls.get(), 2);
        assert!(out3.contains("% len=14 font=7"), "{out3}");

        // Changed or removed loaded resource (e.g. font) invalidates immediately too.
        let out4 = run(v2, None);
        assert_eq!(draw_calls.get(), 3);
        assert!(out4.contains("% len=14 font=0"), "{out4}");
    }
}
