// Pitex-authored. Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
// Original FreeType client. Fonts are read from the user's TeX installation or from the
// PostScript program itself; no font programs, metrics, or third-party converter
// implementations are vendored.
use super::*;
use std::{
    ffi::{c_char, c_int, c_long, c_uint, c_void, CStr, CString},
    rc::Rc,
};
#[repr(C)]
#[derive(Clone, Copy)]
struct Vector {
    x: c_long,
    y: c_long,
}
#[repr(C)]
struct Generic {
    data: *mut c_void,
    finalizer: *mut c_void,
}
#[repr(C)]
struct BBox {
    x_min: c_long,
    y_min: c_long,
    x_max: c_long,
    y_max: c_long,
}
#[repr(C)]
struct FaceHeader {
    num_faces: c_long,
    face_index: c_long,
    face_flags: c_long,
    style_flags: c_long,
    num_glyphs: c_long,
    family_name: *mut c_char,
    style_name: *mut c_char,
    num_fixed_sizes: c_int,
    available_sizes: *mut c_void,
    num_charmaps: c_int,
    charmaps: *mut c_void,
    generic: Generic,
    bbox: BBox,
    units: u16,
    ascender: i16,
    descender: i16,
    height: i16,
    max_advance_width: i16,
    max_advance_height: i16,
    underline_position: i16,
    underline_thickness: i16,
    glyph: *mut c_void,
}
#[repr(C)]
struct GlyphHeader {
    library: *mut c_void,
    class: *mut c_void,
    format: c_uint,
    advance: Vector,
}
#[repr(C)]
struct Outline {
    contours: i16,
    points_count: i16,
    points: *mut Vector,
    tags: *mut u8,
    ends: *mut i16,
    flags: c_int,
}
#[repr(C)]
struct OutlineGlyph {
    root: GlyphHeader,
    outline: Outline,
}
#[repr(C)]
struct OutlineFuncs {
    move_to: unsafe extern "C" fn(*const Vector, *mut c_void) -> c_int,
    line_to: unsafe extern "C" fn(*const Vector, *mut c_void) -> c_int,
    conic_to: unsafe extern "C" fn(*const Vector, *const Vector, *mut c_void) -> c_int,
    cubic_to:
        unsafe extern "C" fn(*const Vector, *const Vector, *const Vector, *mut c_void) -> c_int,
    shift: c_int,
    delta: c_long,
}
#[link(name = "freetype")]
extern "C" {
    fn FT_Init_FreeType(library: *mut *mut c_void) -> c_int;
    fn FT_Done_FreeType(library: *mut c_void) -> c_int;
    fn FT_New_Memory_Face(
        library: *mut c_void,
        data: *const u8,
        len: c_long,
        index: c_long,
        face: *mut *mut FaceHeader,
    ) -> c_int;
    fn FT_Done_Face(face: *mut FaceHeader) -> c_int;
    fn FT_Get_Char_Index(face: *mut FaceHeader, code: usize) -> c_uint;
    fn FT_Get_Postscript_Name(face: *mut FaceHeader) -> *const c_char;
    fn FT_Get_Name_Index(face: *mut FaceHeader, name: *const c_char) -> c_uint;
    fn FT_Get_Glyph_Name(face: *mut FaceHeader, glyph: c_uint, name: *mut c_char, size: c_uint) -> c_int;
    fn FT_Select_Charmap(face: *mut FaceHeader, encoding: c_uint) -> c_int;
    fn FT_Load_Glyph(face: *mut FaceHeader, glyph: c_uint, flags: i32) -> c_int;
    fn FT_Get_Advance(
        face: *mut FaceHeader,
        glyph: c_uint,
        flags: i32,
        advance: *mut c_long,
    ) -> c_int;
    fn FT_Get_Glyph(slot: *mut c_void, glyph: *mut *mut OutlineGlyph) -> c_int;
    fn FT_Done_Glyph(glyph: *mut OutlineGlyph);
    fn FT_Get_SubGlyph_Info(
        slot: *mut c_void,
        part: c_uint,
        glyph: *mut c_int,
        flags: *mut c_uint,
        arg1: *mut c_int,
        arg2: *mut c_int,
        matrix: *mut [c_long; 4],
    ) -> c_int;
    fn FT_Outline_Decompose(
        outline: *const Outline,
        funcs: *const OutlineFuncs,
        user: *mut c_void,
    ) -> c_int;
}
#[derive(Clone, Debug)]
pub enum Command {
    Move(f64, f64),
    Line(f64, f64),
    Curve([f64; 6]),
    Close,
}
struct Collector {
    path: Vec<Command>,
    point: (f64, f64),
}
unsafe extern "C" fn mv(p: *const Vector, u: *mut c_void) -> c_int {
    let c = &mut *u.cast::<Collector>();
    if !c.path.is_empty() {
        c.path.push(Command::Close);
    }
    c.point = ((*p).x as f64, (*p).y as f64);
    c.path.push(Command::Move(c.point.0, c.point.1));
    0
}
unsafe extern "C" fn line(p: *const Vector, u: *mut c_void) -> c_int {
    let c = &mut *u.cast::<Collector>();
    c.point = ((*p).x as f64, (*p).y as f64);
    c.path.push(Command::Line(c.point.0, c.point.1));
    0
}
unsafe extern "C" fn conic(p: *const Vector, q: *const Vector, u: *mut c_void) -> c_int {
    let c = &mut *u.cast::<Collector>();
    let p = ((*p).x as f64, (*p).y as f64);
    let q = ((*q).x as f64, (*q).y as f64);
    c.path.push(Command::Curve([
        c.point.0 + 2. / 3. * (p.0 - c.point.0),
        c.point.1 + 2. / 3. * (p.1 - c.point.1),
        q.0 + 2. / 3. * (p.0 - q.0),
        q.1 + 2. / 3. * (p.1 - q.1),
        q.0,
        q.1,
    ]));
    c.point = q;
    0
}
unsafe extern "C" fn cubic(
    p: *const Vector,
    q: *const Vector,
    r: *const Vector,
    u: *mut c_void,
) -> c_int {
    let c = &mut *u.cast::<Collector>();
    c.path.push(Command::Curve([
        (*p).x as f64,
        (*p).y as f64,
        (*q).x as f64,
        (*q).y as f64,
        (*r).x as f64,
        (*r).y as f64,
    ]));
    c.point = ((*r).x as f64, (*r).y as f64);
    0
}
struct Library(*mut c_void);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FT_Done_FreeType(self.0);
        }
    }
}
/// The Unicode value of a glyph name, by the tables of the two standard encodings.
/// shortcut: ASCII and Latin-1 names only; use a glyph list when a figure needs more.
fn character(name: &str) -> Option<usize> {
    let find = |table: super::Array| {
        let position = table.borrow().iter().position(|v| v.name().is_ok_and(|n| n == name));
        position
    };
    find(super::standard_encoding())
        .filter(|c| *c < 127)
        .or_else(|| find(super::iso_latin1_encoding()).filter(|c| *c < 127 || *c > 160))
}
pub struct Font {
    face: *mut FaceHeader,
    _library: Rc<Library>,
    _data: Vec<u8>,
    /// Characters are Unicode, not the font's own encoding.
    unicode: bool,
    /// The one width of all characters, whatever font stands in for Courier.
    width: Option<f64>,
    pub units: f64,
}
impl Font {
    pub fn new(data: Vec<u8>) -> Result<Self, String> {
        Self::named(data, "")
    }
    /// The face of a collection (.ttc) that has this PostScript name, else the
    /// first one.
    pub fn named(data: Vec<u8>, name: &str) -> Result<Self, String> {
        unsafe {
            let mut library = std::ptr::null_mut();
            if FT_Init_FreeType(&mut library) != 0 {
                return Err("FreeType initialization failed".into());
            }
            let library = Rc::new(Library(library));
            let open = |index| {
                let mut face: *mut FaceHeader = std::ptr::null_mut();
                let length = data.len() as c_long;
                match FT_New_Memory_Face(library.0, data.as_ptr(), length, index, &mut face) {
                    0 => Ok(face),
                    error => Err(format!(
                        "PostScript font format unsupported (FreeType {error})"
                    )),
                }
            };
            let named = |face| {
                let found = FT_Get_Postscript_Name(face);
                !found.is_null() && CStr::from_ptr(found).to_bytes() == name.as_bytes()
            };
            let mut face = open(0)?;
            if (*face).num_faces > 1 && !named(face) {
                for other in (1..(*face).num_faces.min(64)).filter_map(|i| open(i).ok()) {
                    if named(other) {
                        FT_Done_Face(std::mem::replace(&mut face, other));
                        break;
                    }
                    FT_Done_Face(other);
                }
            }
            // Type 1 strings address the font's encoding, not Unicode.
            // Explicit PostScript Encoding arrays still select glyph names.
            // OpenType fallback fonts retain their Unicode charmap when the
            // installed face does not provide an Adobe standard charmap.
            // Symbol and other pi fonts have an encoding of their own.
            let unicode = [*b"ADOB", *b"ADBC"].iter().all(|map| FT_Select_Charmap(face, u32::from_be_bytes(*map)) != 0);
            Ok(Self {
                face,
                _library: library,
                _data: data,
                unicode,
                width: name.starts_with("Courier").then(|| (*face).units as f64 * 0.6),
                units: (*face).units.max(1) as f64,
            })
        }
    }
    /// What programs look up in the dictionary of an installed font.
    pub(super) fn entries(&self) -> BTreeMap<String, Value> {
        let name = |glyph: u32| {
            let mut name = [0u8; 128];
            let error = unsafe { FT_Get_Glyph_Name(self.face, glyph, name.as_mut_ptr().cast(), name.len() as c_uint) };
            let length = name.iter().position(|b| *b == 0).unwrap_or(0);
            (error == 0 && length > 0).then(|| String::from_utf8_lossy(&name[..length]).into_owned())
        };
        let face = unsafe { &*self.face };
        let glyphs = (0..face.num_glyphs.clamp(0, 65536) as u32)
            .filter_map(|i| Some((name(i)?, Value::Number(i as f64))))
            .collect::<BTreeMap<_, _>>();
        let encoding = (0..256)
            .map(|code| Value::Name(name(unsafe { FT_Get_Char_Index(self.face, code) }).unwrap_or(".notdef".into()).into()))
            .collect::<Vec<_>>();
        let info = BTreeMap::from([
            ("UnderlinePosition".into(), Value::Number(face.underline_position as f64)),
            ("UnderlineThickness".into(), Value::Number(face.underline_thickness as f64)),
        ]);
        let bbox = [face.bbox.x_min, face.bbox.y_min, face.bbox.x_max, face.bbox.y_max].map(|v| Value::Number(v as f64));
        BTreeMap::from([
            ("PaintType".into(), Value::Number(0.)),
            ("FontBBox".into(), Value::Proc(bbox.to_vec().into())),
            ("FontInfo".into(), Value::Dict(Rc::new(RefCell::new(info)))),
            ("Encoding".into(), Value::Array(encoding.into())),
            ("CharStrings".into(), Value::Dict(Rc::new(RefCell::new(glyphs)))),
        ])
    }
    /// About the memory it takes: the data, and FreeType's own tables.
    pub fn size(&self) -> usize {
        self._data.len() * 2 + 16 * 1024
    }
    pub fn glyph(&self, code: u8, name: Option<&str>) -> Result<(f64, Vec<Command>), String> {
        let index = unsafe {
            if let Some(name) = name {
                let c_name = CString::new(name).map_err(|_| "invalid glyph name")?;
                match FT_Get_Name_Index(self.face, c_name.as_ptr()) {
                    // A system font need not have glyph names.
                    0 if self.unicode => character(name).map_or(0, |c| FT_Get_Char_Index(self.face, c)),
                    index => index,
                }
            } else {
                FT_Get_Char_Index(self.face, code as usize)
            }
        };
        self.outline(index)
    }
    /// Is a TrueType glyph made of few enough others? FreeType loads them by
    /// recursion without a limit; `left` counts all there may be.
    fn is_shallow(&self, index: u32, depth: usize, left: &mut usize) -> bool {
        if depth == 32 || *left == 0 {
            return false;
        }
        *left -= 1;
        const NO_RECURSE: i32 = 1 << 10;
        let mut parts = Vec::new();
        unsafe {
            if FT_Load_Glyph(self.face, index, NO_RECURSE) != 0 {
                return true;
            }
            let (mut glyph, mut flags, mut arg1, mut arg2, mut matrix) = (0, 0, 0, 0, [0; 4]);
            while FT_Get_SubGlyph_Info((*self.face).glyph, parts.len() as c_uint, &mut glyph, &mut flags, &mut arg1, &mut arg2, &mut matrix) == 0 {
                parts.push(glyph as u32);
            }
        }
        parts.into_iter().all(|part| self.is_shallow(part, depth + 1, left))
    }
    fn outline(&self, index: u32) -> Result<(f64, Vec<Command>), String> {
        unsafe {
            let mut advance = 0;
            let flags = 1 | 2 | 8;
            // The number of a glyph of a CID-keyed font may be beyond their count.
            let known = FT_Get_Advance(self.face, index, flags, &mut advance) == 0;
            if FT_Load_Glyph(self.face, index, flags) != 0 {
                return Err("PostScript font glyph could not be loaded".into());
            }
            let mut glyph = std::ptr::null_mut();
            if FT_Get_Glyph((*self.face).glyph, &mut glyph) != 0 {
                return Err("PostScript glyph outline could not be loaded".into());
            }
            if !known {
                advance = (*glyph).root.advance.x / 1024;
            }
            if (*glyph).root.format != u32::from_be_bytes(*b"outl") {
                FT_Done_Glyph(glyph);
                return Err("PostScript bitmap glyph is unsupported".into());
            }
            let mut c = Collector {
                path: vec![],
                point: (0., 0.),
            };
            let funcs = OutlineFuncs {
                move_to: mv,
                line_to: line,
                conic_to: conic,
                cubic_to: cubic,
                shift: 0,
                delta: 0,
            };
            let error =
                FT_Outline_Decompose(&(*glyph).outline, &funcs, (&mut c as *mut Collector).cast());
            FT_Done_Glyph(glyph);
            if error != 0 {
                return Err("PostScript outline decomposition failed".into());
            }
            if !c.path.is_empty() {
                c.path.push(Command::Close)
            }
            Ok((self.width.unwrap_or(advance as f64), c.path))
        }
    }
}
impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            FT_Done_Face(self.face);
        }
    }
}

/// The files of a font that every PostScript interpreter has: the one of TeX Live,
/// of URW's newer release, of TeX Gyre, and of Latin Modern.
pub(super) struct Standard {
    pub name: &'static str,
    pub texlive: &'static str,
    pub urw: &'static str,
    pub gyre: &'static str,
    pub modern: &'static str,
}
const fn standard(name: &'static str, texlive: &'static str, urw: &'static str, gyre: &'static str, modern: &'static str) -> Standard {
    Standard { name, texlive, urw, gyre, modern }
}
/// In each family the plain face, the italic, the bold and the bold italic one; the
/// first face of Bookman is bold in Ghostscript, too.
pub(super) const STANDARD: [Standard; 35] = [
    standard("AvantGarde-Book", "uagk8a", "URWGothic-Book", "qagr", "lmsans10-regular"),
    standard("AvantGarde-BookOblique", "uagko8a", "URWGothic-BookOblique", "qagri", "lmsans10-oblique"),
    standard("AvantGarde-Demi", "uagd8a", "URWGothic-Demi", "qagb", "lmsans10-bold"),
    standard("AvantGarde-DemiOblique", "uagdo8a", "URWGothic-DemiOblique", "qagbi", "lmsans10-boldoblique"),
    standard("Bookman-Demi", "ubkd8a", "URWBookman-Demi", "qbkb", "lmroman10-bold"),
    standard("Bookman-DemiItalic", "ubkdi8a", "URWBookman-DemiItalic", "qbkbi", "lmroman10-bolditalic"),
    standard("Bookman-Light", "ubkl8a", "URWBookman-Light", "qbkr", "lmroman10-regular"),
    standard("Bookman-LightItalic", "ubkli8a", "URWBookman-LightItalic", "qbkri", "lmroman10-italic"),
    standard("Courier", "ucrr8a", "NimbusMonoPS-Regular", "qcrr", "lmmono10-regular"),
    standard("Courier-Oblique", "ucrro8a", "NimbusMonoPS-Italic", "qcrri", "lmmonolt10-oblique"),
    standard("Courier-Bold", "ucrb8a", "NimbusMonoPS-Bold", "qcrb", "lmmonolt10-bold"),
    standard("Courier-BoldOblique", "ucrbo8a", "NimbusMonoPS-BoldItalic", "qcrbi", "lmmonolt10-boldoblique"),
    standard("Helvetica", "uhvr8a", "NimbusSans-Regular", "qhvr", "lmsans10-regular"),
    standard("Helvetica-Oblique", "uhvro8a", "NimbusSans-Italic", "qhvri", "lmsans10-oblique"),
    standard("Helvetica-Bold", "uhvb8a", "NimbusSans-Bold", "qhvb", "lmsans10-bold"),
    standard("Helvetica-BoldOblique", "uhvbo8a", "NimbusSans-BoldItalic", "qhvbi", "lmsans10-boldoblique"),
    standard("Helvetica-Narrow", "uhvr8ac", "NimbusSansNarrow-Regular", "qhvcr", "lmsans10-regular"),
    standard("Helvetica-Narrow-Oblique", "uhvro8ac", "NimbusSansNarrow-Oblique", "qhvcri", "lmsans10-oblique"),
    standard("Helvetica-Narrow-Bold", "uhvb8ac", "NimbusSansNarrow-Bold", "qhvcb", "lmsans10-bold"),
    standard("Helvetica-Narrow-BoldOblique", "uhvbo8ac", "NimbusSansNarrow-BoldOblique", "qhvcbi", "lmsans10-boldoblique"),
    standard("NewCenturySchlbk-Roman", "uncr8a", "C059-Roman", "qcsr", "lmroman10-regular"),
    standard("NewCenturySchlbk-Italic", "uncri8a", "C059-Italic", "qcsri", "lmroman10-italic"),
    standard("NewCenturySchlbk-Bold", "uncb8a", "C059-Bold", "qcsb", "lmroman10-bold"),
    standard("NewCenturySchlbk-BoldItalic", "uncbi8a", "C059-BdIta", "qcsbi", "lmroman10-bolditalic"),
    standard("Palatino-Roman", "uplr8a", "P052-Roman", "qplr", "lmroman10-regular"),
    standard("Palatino-Italic", "uplri8a", "P052-Italic", "qplri", "lmroman10-italic"),
    standard("Palatino-Bold", "uplb8a", "P052-Bold", "qplb", "lmroman10-bold"),
    standard("Palatino-BoldItalic", "uplbi8a", "P052-BoldItalic", "qplbi", "lmroman10-bolditalic"),
    standard("Times-Roman", "utmr8a", "NimbusRoman-Regular", "qtmr", "lmroman10-regular"),
    standard("Times-Italic", "utmri8a", "NimbusRoman-Italic", "qtmri", "lmroman10-italic"),
    standard("Times-Bold", "utmb8a", "NimbusRoman-Bold", "qtmb", "lmroman10-bold"),
    standard("Times-BoldItalic", "utmbi8a", "NimbusRoman-BoldItalic", "qtmbi", "lmroman10-bolditalic"),
    standard("ZapfChancery-MediumItalic", "uzcmi8a", "Z003-MediumItalic", "qzcmi", "lmroman10-italic"),
    standard("Symbol", "usyr", "StandardSymbolsPS", "", ""),
    standard("ZapfDingbats", "uzdr", "D050000L", "", ""),
];
/// The styles that Ghostscript finds in the name of a font.
const STYLES: &[(&str, usize)] = &[
    ("It", ITALIC), ("Oblique", ITALIC), ("Black", BOLD), ("Bd", BOLD), ("Bold", BOLD), ("bold", BOLD), ("Demi", BOLD),
    ("Heavy", BOLD), ("L-Medi", BOLD), ("Cn", NARROW), ("Cond", NARROW), ("Narrow", NARROW),
    // Families that it shows in bold only.
    ("Geneva", BOLD), ("Monaco", BOLD), ("GillSans", BOLD),
];
const ITALIC: usize = 1;
const BOLD: usize = 2;
const NARROW: usize = 4;
/// The first face of each standard family, and parts of the names of fonts that look
/// like it. The first that fits counts, so words that say little stand at the end.
const FAMILIES: &[(&str, &str)] = &[
    ("Symbol", "Symbol StandardSym"),
    ("ZapfDingbats", "Dingbats"),
    (CHANCERY, "Chancery"),
    ("Courier", "Cour Monospace Typewriter LetterGothic Monaco Geneva NimbusMon"),
    ("Palatino-Roman", "Pala Palladio P052 Garamond Goudy Albertus"),
    ("AvantGarde-Book", "Avant URWGothic"),
    ("Bookman-Demi", "Bookman NewYork"),
    ("NewCenturySchlbk-Roman", "Century Schlbk C059 Bodoni"),
    ("Helvetica", "Helv Arial Swiss NimbusSan Univers Frut Myriad Optima GillSans Eurostile Grot"),
    ("Times-Roman", "Times NimbusRom Minion Joanna"),
    ("NewCenturySchlbk-Roman", "Book"),
    ("Times-Roman", "Roman Charter Utopia Antiqua"),
];
const CHANCERY: &str = "ZapfChancery-MediumItalic";
/// The standard font for a font which is not installed: one of a family the name
/// speaks of, else Times or Helvetica in the style it speaks of, as Ghostscript
/// chooses. None if there is neither.
pub(super) fn substitute(name: &str) -> Option<&'static str> {
    let style = STYLES.iter().filter(|(word, _)| name.contains(word)).fold(0, |all, (_, style)| all | style);
    let known = FAMILIES.iter().find(|(_, words)| words.split(' ').any(|word| name.contains(word)));
    let family = match known {
        Some((face, _)) => Some(*face),
        _ if name.contains("Serif") && !name.contains("Sans") => Some("Times-Roman"),
        _ if style > 0 => Some("Helvetica"),
        _ => None,
    };
    let first = STANDARD.iter().position(|font| Some(font.name) == family)?;
    let faces = match family? {
        "Helvetica" => 8,
        CHANCERY | "Symbol" | "ZapfDingbats" => 1,
        _ => 4,
    };
    Some(STANDARD[first + style % faces].name)
}

/// Under this key a font dictionary tells which installed font it comes from. A copy made
/// to change the encoding takes the entry along, whatever name it gets.
pub(super) const INSTALLED: &str = ".installed";
/// And under this one, that it stands for another kind of font, which has this name.
pub(super) const UNLIKE: &str = ".unlike";

/// The data of a font in PFB form without the headers of its segments; other files as they are.
pub(super) fn strip_pfb(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while let [0x80, 1 | 2, a, b, c, d, tail @ ..] = rest {
        let length = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
        let (segment, next) = tail.split_at(length.min(tail.len()));
        out.extend_from_slice(segment);
        rest = next;
    }
    if out.is_empty() { bytes.into() } else { out.into() }
}

const EEXEC_KEY: u16 = 55665;
#[cfg(test)]
const CHARSTRING_KEY: u16 = 4330;
fn crypt(data: impl Iterator<Item = u8>, mut key: u16, decrypt: bool) -> Vec<u8> {
    data.map(|byte| {
        let out = byte ^ (key >> 8) as u8;
        let cipher = if decrypt { byte } else { out };
        key = (cipher as u16).wrapping_add(key).wrapping_mul(52845).wrapping_add(22719);
        out
    })
    .collect()
}
/// The encrypted part of a font, readable, and for each of its bytes the
/// position in `data` behind it.
fn decrypt(data: &[u8]) -> (Vec<u8>, impl Fn(usize) -> usize + '_) {
    let start = data.iter().take_while(|b| b.is_ascii_whitespace()).count();
    // The zeros behind the encrypted part end with this word.
    const END: &[u8] = b"cleartomark";
    let end = data.windows(END.len()).position(|w| w == END).unwrap_or(data.len()).max(start);
    let body = &data[start..end];
    let hex = body.len() >= 4 && body[..4].iter().all(u8::is_ascii_hexdigit);
    let plain = if hex {
        let digits = body.iter().filter_map(|b| (*b as char).to_digit(16)).collect::<Vec<_>>();
        crypt(digits.chunks_exact(2).map(|p| (p[0] * 16 + p[1]) as u8), EEXEC_KEY, true)
    } else {
        crypt(body.iter().copied(), EEXEC_KEY, true)
    };
    let position = move |used: usize| {
        if !hex {
            return start + used.min(body.len());
        }
        let digits = body.iter().enumerate().filter(|(_, b)| b.is_ascii_hexdigit());
        start + if used == 0 { 0 } else { digits.map(|(i, _)| i + 1).nth(used * 2 - 1).unwrap_or(body.len()) }
    };
    (plain, position)
}

/// The outlines of a font that a program defines, made when it is first shown.
pub(super) struct Embedded {
    /// The CharStrings; while this exists nothing else gets their address.
    glyphs: std::rc::Weak<RefCell<BTreeMap<String, Value>>>,
    /// How many there were. Some programs add glyphs as they need them.
    count: usize,
    font: Option<Rc<Font>>,
}
impl Embedded {
    pub(super) fn alive(&self) -> bool {
        self.glyphs.strong_count() > 0
    }
    pub(super) fn weight(&self) -> usize {
        self.font.as_ref().map_or(0, |font| font.size())
    }
}
/// Largest font a program may define. Its strings can stand there many times,
/// so little of the program's own memory may give any size.
const MAX_FONT: usize = 64 * 1024 * 1024;
/// Under this key a font has the CFF data it comes from.
pub(super) const CFF: &str = ".cff";
/// The fonts in CFF data as programs find them, by name.
pub(super) fn font_set(data: Vec<u8>) -> Result<Vec<(String, BTreeMap<String, Value>)>, String> {
    const CID_KEYED: c_long = 1 << 12;
    let names = font_names(&data).ok_or("invalidfont: CFF data")?;
    let shared: vm::Sequence<u8> = data.clone().into();
    let mut fonts = Vec::new();
    for name in names.into_iter().take(64) {
        let font = Font::named(data.clone(), &name)?;
        let mut dict = font.entries();
        let scale = Value::Number(1. / font.units);
        let zero = Value::Number(0.);
        dict.insert("FontMatrix".into(), Value::Array(vec![scale.clone(), zero.clone(), zero.clone(), scale, zero.clone(), zero].into()));
        dict.insert("FontType".into(), Value::Number(2.));
        dict.insert("FontName".into(), Value::Name(name.as_str().into()));
        dict.insert(CFF.into(), Value::String(shared.clone()));
        if unsafe { (*font.face).face_flags } & CID_KEYED != 0 {
            dict.insert("CIDFontType".into(), Value::Number(0.));
            dict.insert("CIDFontName".into(), Value::Name(name.as_str().into()));
        }
        fonts.push((name, dict));
    }
    Ok(fonts)
}
/// The first index in CFF data.
fn font_names(data: &[u8]) -> Option<Vec<String>> {
    let start = *data.get(2)? as usize;
    let number = |at: usize, width: usize| Some(data.get(at..at + width)?.iter().fold(0, |n, b| n << 8 | *b as usize));
    let (count, width) = (number(start, 2)?, number(start + 2, 1)?.min(4));
    let offset = |i: usize| Some(start + 2 + (count + 1) * width + number(start + 3 + i * width, width)?);
    (0..count).map(|i| Some(String::from_utf8_lossy(data.get(offset(i)?..offset(i + 1)?)?).into_owned())).collect()
}
/// Font data from the dictionaries of a Type 1 (CharStrings, Private) or Type 42 (sfnts) font.
fn font_data(dict: &BTreeMap<String, Value>) -> Option<Vec<u8>> {
    if let Some(Value::String(data)) = dict.get(CFF) {
        return Some(data.borrow().to_vec());
    }
    if dict.contains_key("sfnts") {
        return sfnt(dict);
    }
    match dict.get("FontType")? {
        Value::Number(n) | Value::Real(n) if *n == 1. => type1(dict),
        _ => None,
    }
}
fn sfnt(dict: &BTreeMap<String, Value>) -> Option<Vec<u8>> {
    let Value::Array(strings) = dict.get("sfnts")? else {
        return None;
    };
    let mut data = Vec::new();
    for string in strings.borrow().iter() {
        let Value::String(string) = string else {
            return None;
        };
        // A string of odd length has one more byte as padding.
        let string = string.borrow();
        data.extend_from_slice(&string[..string.len() & !1]);
        if data.len() > MAX_FONT {
            return None;
        }
    }
    match dict.get("GlyphDirectory") {
        Some(glyphs) if directory_size(glyphs) > 0 => with_glyphs(&data, glyphs, dict.get("MetricsCount").and_then(|n| n.number().ok()).unwrap_or(0.) as usize),
        _ => Some(data),
    }
}
/// How many glyphs a GlyphDirectory has.
fn directory_size(directory: &Value) -> usize {
    match directory {
        Value::Dict(glyphs) => glyphs.borrow().len(),
        Value::Array(glyphs) => glyphs.borrow().iter().filter(|glyph| matches!(glyph, Value::String(_))).count(),
        _ => 0,
    }
}
/// A TrueType font with the glyphs of a GlyphDirectory, which programs fill as they
/// need them. `metrics` numbers stand before each glyph.
fn with_glyphs(data: &[u8], directory: &Value, metrics: usize) -> Option<Vec<u8>> {
    let short = |at: usize| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    let mut tables = BTreeMap::new();
    for record in (0..short(4)? as usize).map(|i| 12 + 16 * i) {
        let (start, length) = (long(record + 8)?, long(record + 12)?);
        let end = start.saturating_add(length).min(data.len());
        tables.insert(data[record..record + 4].to_vec(), std::borrow::Cow::from(data.get(start..end).unwrap_or_default()));
    }
    let count = u16::from_be_bytes(tables.get(&b"maxp"[..])?.get(4..6)?.try_into().ok()?) as usize;
    let glyphs = match directory {
        Value::Dict(glyphs) => glyphs.borrow().iter().filter_map(|(key, glyph)| Some((Value::from_key(key).number().ok()? as usize, glyph.clone()))).collect(),
        Value::Array(glyphs) => glyphs.borrow().iter().cloned().enumerate().collect(),
        _ => BTreeMap::new(),
    };
    let (mut outlines, mut places, mut widths) = (Vec::new(), vec![0; 4], Vec::new());
    for index in 0..count {
        let glyph = if let Some(Value::String(glyph)) = glyphs.get(&index) { glyph.borrow().to_vec() } else { vec![] };
        let (head, outline) = glyph.split_at(metrics.saturating_mul(2).min(glyph.len()));
        widths.extend((0..4).map(|i| head.get(i).copied().unwrap_or(0)));
        outlines.extend(outline);
        outlines.resize(outlines.len().next_multiple_of(4), 0);
        places.extend((outlines.len() as u32).to_be_bytes());
        if outlines.len() > MAX_FONT {
            return None;
        }
    }
    tables.retain(|tag, _| ![b"glyx", b"locx"].iter().any(|t| t[..] == tag[..]));
    tables.insert(b"glyf".to_vec(), outlines.into());
    tables.insert(b"loca".to_vec(), places.into());
    // The places have four bytes.
    tables.get_mut(&b"head"[..])?.to_mut().get_mut(50..52)?.copy_from_slice(&[0, 1]);
    if metrics > 0 {
        tables.insert(b"hmtx".to_vec(), widths.into());
        tables.get_mut(&b"hhea"[..])?.to_mut().get_mut(34..36)?.copy_from_slice(&(count as u16).to_be_bytes());
    }
    // Tables may lie on each other, thousands of times.
    if tables.values().map(|table| table.len()).sum::<usize>() > 2 * MAX_FONT {
        return None;
    }
    let mut out = [&data[..4], &(tables.len() as u16).to_be_bytes(), &[0; 6]].concat();
    let mut start = out.len() + 16 * tables.len();
    for (tag, table) in &tables {
        out.extend(tag);
        out.extend([0, start as u32, table.len() as u32].iter().flat_map(|n| n.to_be_bytes()));
        start += table.len().next_multiple_of(4);
    }
    for table in tables.values() {
        out.extend_from_slice(table);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Some(out)
}
/// Write the dictionaries back as a font program, the form FreeType reads.
fn type1(dict: &BTreeMap<String, Value>) -> Option<Vec<u8>> {
    let (Value::Dict(private), Value::Dict(glyphs)) = (dict.get("Private")?, dict.get("CharStrings")?) else {
        return None;
    };
    let (private, glyphs) = (private.borrow(), glyphs.borrow());
    let mut out = b"\0\0\0\0dup /Private 8 dict dup begin /RD {string currentfile exch readstring pop} executeonly def /ND {def} def /NP {put} def ".to_vec();
    let charstring = |out: &mut Vec<u8>, head: String, value: &Value, tail: &[u8]| {
        if let Value::String(data) = value {
            let data = data.borrow();
            out.extend_from_slice(format!("{head} {} RD ", data.len()).as_bytes());
            out.extend_from_slice(&data);
            out.extend_from_slice(tail);
        }
    };
    if let Some(Value::Number(n) | Value::Real(n)) = private.get("lenIV") {
        out.extend_from_slice(format!("/lenIV {n} def ").as_bytes());
    }
    if let Some(Value::Array(subrs) | Value::Proc(subrs)) = private.get("Subrs") {
        let subrs = subrs.borrow();
        out.extend_from_slice(format!("/Subrs {} array ", subrs.len()).as_bytes());
        for (i, value) in subrs.iter().enumerate() {
            charstring(&mut out, format!("dup {i}"), value, b" NP ");
            if out.len() > MAX_FONT {
                return None;
            }
        }
        out.extend_from_slice(b"ND ");
    }
    out.extend_from_slice(format!("2 index /CharStrings {} dict dup begin ", glyphs.len()).as_bytes());
    for (name, value) in glyphs.iter() {
        if !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic() && !b"()<>[]{}/%".contains(&b)) {
            charstring(&mut out, format!("/{name}"), value, b" ND ");
            if out.len() > MAX_FONT {
                return None;
            }
        }
    }
    out.extend_from_slice(b"end end readonly put noaccess put dup /FontName get exch definefont pop mark currentfile closefile ");
    let mut data = b"%!PS-AdobeFont-1.0: F\n/FontName /F def /FontType 1 def /PaintType 0 def /FontMatrix [.001 0 0 .001 0 0] def /Encoding StandardEncoding def currentfile eexec\n".to_vec();
    data.extend(crypt(out.into_iter(), EEXEC_KEY, false));
    Some(data)
}

/// One character of a string to show, or a glyph asked for by name.
#[derive(Clone)]
pub(super) enum Glyph {
    Code(u8),
    Name(String),
    /// The glyph of a CIDFont.
    Cid(u32),
    /// A glyph by its number in the font file.
    Index(u32),
}
#[derive(Clone)]
pub(super) struct Character {
    pub font: Dict,
    /// What the composite fonts around `font` do to it.
    pub parent: [f64; 6],
    pub glyph: Glyph,
    /// All bytes of the character as a number.
    pub code: u32,
    pub vertical: bool,
}
/// The current font, ready to show glyphs with.
struct Face {
    dict: Dict,
    matrix: [f64; 6],
    encoding: Option<Array>,
    shapes: Shapes,
}
enum Shapes {
    /// Glyphs by name, or by code in a font without an encoding.
    Named(Rc<Font>),
    /// Type 42: CharStrings gives the index of a name.
    Indexed(Rc<Font>, Dict),
    /// Type 3: a procedure draws the glyph; it takes the name (BuildGlyph) or the code (BuildChar).
    Procedure(Value, bool),
}
type Advance<'a> = &'a dyn Fn(usize, (f64, f64)) -> (f64, f64);
impl Interpreter {
    fn outlines(&mut self, dict: &Dict) -> Option<Rc<Font>> {
        let dict = dict.borrow();
        if dict.contains_key(INSTALLED) {
            return None;
        }
        let Some(Value::Dict(glyphs)) = dict.get("CharStrings") else {
            return None;
        };
        let added = dict.get("GlyphDirectory").map_or(0, directory_size);
        let (address, count) = (Rc::as_ptr(glyphs) as usize, glyphs.borrow().len() + added);
        if let Some(known) = self.embedded.get(&address).filter(|known| known.count == count) {
            return known.font.clone();
        }
        let font = font_data(&dict).and_then(|data| Font::new(data).ok()).map(Rc::new);
        let known = Embedded { glyphs: Rc::downgrade(glyphs), count, font: font.clone() };
        self.vm.allocated += known.weight();
        self.embedded.insert(address, known);
        font
    }
    fn face(&mut self, dict: Dict, parent: [f64; 6]) -> Result<Face, String> {
        let get = |key: &str| dict.borrow().get(key).cloned();
        let mut matrix = multiply(parent, Self::matrix_value(&get("FontMatrix").ok_or("invalidfont: matrix")?)?);
        let encoding = match get("Encoding") {
            Some(Value::Array(a)) => Some(a),
            _ => None,
        };
        let kind = get("FontType").and_then(|v| v.number().ok()).unwrap_or(1.);
        let shapes = match (self.outlines(&dict), get("CharStrings")) {
            _ if kind == 3. || kind == 10. => match (get("BuildGlyph"), get("BuildChar")) {
                (Some(procedure), _) => Shapes::Procedure(procedure, true),
                (None, Some(procedure)) => Shapes::Procedure(procedure, false),
                _ => return Err("invalidfont: BuildChar".into()),
            },
            (Some(font), Some(Value::Dict(glyphs))) if kind == 42. || kind == 11. => {
                matrix = multiply(matrix, [1. / font.units, 0., 0., 1. / font.units, 0., 0.]);
                Shapes::Indexed(font, glyphs)
            }
            (Some(font), _) => Shapes::Named(font),
            _ if kind == 0. || kind >= 9. => return Err(format!("invalidfont: a composite font without glyphs of a known form (FontType {kind})")),
            _ => {
                let name = get(INSTALLED).or(get("FontName")).ok_or("invalidfont: name")?.name()?;
                let (name, _) = self.resolve_font(&name)?;
                if let Some(missing) = get(UNLIKE) {
                    self.unlike_fonts.entry(missing.name()?).or_insert(false);
                }
                Shapes::Named(self.fonts.get(&name).ok_or("invalidfont: no outlines")?.clone())
            }
        };
        Ok(Face { dict, matrix, encoding, shapes })
    }
    /// Add the outline of a glyph at `at` to the current path, or let its
    /// procedure draw it. The result is its width in user space.
    fn glyph(&mut self, face: &Face, glyph: &Glyph, at: (f64, f64), path_only: bool) -> Result<(f64, f64), String> {
        self.tick()?;
        // One glyph of a made-up font may take a third of a second.
        self.check_time()?;
        let name = match glyph {
            Glyph::Name(name) => Some(name.clone()),
            Glyph::Code(code) => face.encoding.as_ref().and_then(|e| e.borrow().get(*code as usize)?.name().ok()),
            Glyph::Cid(_) | Glyph::Index(_) => None,
        };
        let user = multiply([1., 0., 0., 1., at.0, at.1], face.matrix);
        let code = if let Glyph::Code(code) = glyph { *code } else { 0 };
        let (width, path) = match &face.shapes {
            Shapes::Named(font) => match glyph {
                // Not every font has all characters; what it has for them is glyph 0.
                Glyph::Index(index) => font.outline(*index).or_else(|_| font.outline(0))?,
                _ => font.glyph(code, name.as_deref())?,
            },
            Shapes::Indexed(font, glyphs) => {
                let glyphs = glyphs.borrow();
                let index = match glyph {
                    Glyph::Index(index) => *index,
                    _ => {
                        let index = name.and_then(|n| glyphs.get(&n)).or(glyphs.get(".notdef"));
                        index.map(Value::number).transpose()?.unwrap_or(0.) as u32
                    }
                };
                if !font.is_shallow(index, 0, &mut 10_000) {
                    return Err("limitcheck: composite glyph".into());
                }
                match font.outline(index) {
                    Err(_) if matches!(glyph, Glyph::Index(_)) => font.outline(0)?,
                    outline => outline?,
                }
            }
            Shapes::Procedure(procedure, by_name) => {
                let glyph = if let Glyph::Cid(cid) = glyph {
                    Value::Number(*cid as f64)
                } else if *by_name {
                    Value::Name(name.unwrap_or_else(|| ".notdef".into()).into())
                } else {
                    Value::Number(code as f64)
                };
                let width = self.glyph_procedure(face, procedure, glyph, user, path_only)?;
                return Ok((
                    face.matrix[0] * width.0 + face.matrix[2] * width.1,
                    face.matrix[1] * width.0 + face.matrix[3] * width.1,
                ));
            }
        };
        let device = multiply(self.graphics.matrix, user);
        self.graphics.path.extend(path.into_iter().map(|p| match p {
            Command::Move(x, y) => {
                let p = transform(device, x, y);
                Segment::Move(p.0, p.1)
            }
            Command::Line(x, y) => {
                let p = transform(device, x, y);
                Segment::Line(p.0, p.1)
            }
            Command::Curve(a) => {
                let p = transform(device, a[0], a[1]);
                let q = transform(device, a[2], a[3]);
                let r = transform(device, a[4], a[5]);
                Segment::Curve([p.0, p.1, q.0, q.1, r.0, r.1])
            }
            Command::Close => Segment::Close,
        }));
        Ok((face.matrix[0] * width, face.matrix[1] * width))
    }
    fn glyph_procedure(
        &mut self,
        face: &Face,
        procedure: &Value,
        glyph: Value,
        user: [f64; 6],
        path_only: bool,
    ) -> Result<(f64, f64), String> {
        let prior = self.graphics.clone();
        let (saved, dicts) = (self.saved.len(), self.dicts.len());
        self.graphics.matrix = multiply(prior.matrix, user);
        self.graphics.path.clear();
        self.graphics.point = None;
        self.graphics.start = None;
        let output = self.output.len();
        let outer = path_only.then(|| self.glyph_path.replace(Vec::new()));
        let outer_width = std::mem::take(&mut self.glyph_width);
        self.stack.extend([Value::Dict(face.dict.clone()), glyph]);
        let result = self.holding(prior.weight(), |s| s.execute(procedure.clone()));
        self.graphics = prior;
        self.saved.truncate(saved);
        self.dicts.truncate(dicts);
        if let Some(outer) = outer {
            self.output.truncate(output);
            let shape = std::mem::replace(&mut self.glyph_path, outer);
            self.graphics.path.extend(shape.unwrap_or_default());
        }
        let width = std::mem::replace(&mut self.glyph_width, outer_width);
        result.map(|()| width)
    }
    /// Show glyphs from the current point on, or add them to the current path.
    /// `advance` turns the width of the glyph with this index into the way to the next one.
    pub(super) fn text(&mut self, characters: &[Character], path_only: bool, advance: Advance) -> Result<(), String> {
        let (mut x, mut y) = self.current()?;
        let old_path = (!path_only).then(|| std::mem::take(&mut self.graphics.path));
        let result = self.holding(std::mem::size_of_val(characters), |s| {
            let mut last = None;
            for (i, character) in characters.iter().enumerate() {
                let step = advance(i, s.character(&mut last, character, (x, y), path_only)?);
                x += step.0;
                y += step.1;
            }
            Ok(())
        });
        let point = transform(self.graphics.matrix, x, y);
        if let Some(path) = old_path {
            let start = self.graphics.start;
            if !self.graphics.path.is_empty() {
                self.paint("f");
            }
            self.graphics.path = path;
            self.graphics.start = start;
        }
        self.graphics.point = Some(point);
        result
    }
    /// Like `glyph`, for a character of any font; `last` keeps the face from one to the next.
    fn character(&mut self, last: &mut Option<([f64; 6], Face)>, character: &Character, at: (f64, f64), path_only: bool) -> Result<(f64, f64), String> {
        let mapped;
        let (character, metrics) = if let Glyph::Cid(_) = character.glyph {
            mapped = self.cid_character(character.clone())?;
            (&mapped.0, mapped.1)
        } else {
            (character, None)
        };
        if !last.as_ref().is_some_and(|(parent, face)| Rc::ptr_eq(&face.dict, &character.font) && *parent == character.parent) {
            *last = Some((character.parent, self.face(character.font.clone(), character.parent)?));
        }
        let (_, face) = last.as_ref().ok_or("invalidfont")?;
        let Some([x, y, start_x, start_y]) = metrics else { return self.glyph(face, &character.glyph, at, path_only) };
        let unit = if let Shapes::Indexed(font, _) = &face.shapes { font.units } else { 1. };
        let vector = |x: f64, y: f64| (unit * (face.matrix[0] * x + face.matrix[2] * y), unit * (face.matrix[1] * x + face.matrix[3] * y));
        let start = vector(start_x, start_y);
        self.glyph(face, &character.glyph, (at.0 - start.0, at.1 - start.1), path_only)?;
        Ok(vector(x, y))
    }
    /// The widths of characters, in user space.
    pub(super) fn widths(&mut self, characters: &[Character]) -> Result<Vec<(f64, f64)>, String> {
        let (output, prior) = (self.output.len(), self.graphics.path.len());
        let mut last = None;
        let widths = characters
            .iter()
            .map(|character| self.character(&mut last, character, (0., 0.), false))
            .collect();
        self.output.truncate(output);
        self.graphics.path.truncate(prior);
        widths
    }
    /// `currentfile eexec`: run the encrypted part of a font where it stands
    /// and leave the file behind it, so that the drawing goes on.
    pub(super) fn eexec(&mut self) -> Result<(), String> {
        let source = self.pop()?;
        self.vm.read(&source)?;
        let (data, start) = match &source {
            Value::File(file) => {
                self.materialize_file(file)?;
                let file = file.borrow();
                (file.0[file.1..].to_vec(), file.1)
            }
            Value::String(string) => (string.borrow().to_vec(), 0),
            _ => return Err("typecheck: eexec".into()),
        };
        let (plain, position) = decrypt(&data);
        let length = plain.len();
        let first = length.min(4);
        let file: File = Rc::new(RefCell::new((plain, first))).into();
        let dicts = self.dicts.len();
        self.dicts.push(self.system.clone());
        let previous = self.current_file.replace(file.clone());
        self.closed_at = None;
        let result = self.nested(|s| s.run_file(&file));
        self.current_file = previous;
        self.dicts.truncate(dicts);
        let used = self.closed_at.take().unwrap_or(length);
        if let Value::File(file) = source {
            file.borrow_mut().1 = start + position(used);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn figure(program: &[u8]) -> (String, Option<String>) {
        let mut data = b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 100 100\n".to_vec();
        data.extend_from_slice(program);
        let mut i = Interpreter::new();
        match i.special("PSfile=\"f\"", 0., 0., |name| (name == "f").then(|| data.clone())) {
            Ok(out) => (out.unwrap(), None),
            Err(e) => (i.take_partial(), Some(e)),
        }
    }
    /// A Type 1 font with a subset name whose glyph /box, at code 65, is a
    /// square of `side` units, 1000 wide. The order is that of real fonts.
    fn type1_font(name: &str, side: u8, hex: bool) -> Vec<u8> {
        let [glyph, empty, subr] = charstrings(side);
        let mut private = PRIVATE.to_vec();
        private.extend(subr);
        private.extend(b" NP ND 2 index /CharStrings 2 dict dup begin ");
        for (name, code) in [("box", glyph), (".notdef", empty)] {
            private.extend(format!("/{name} {} RD ", code.len()).bytes());
            private.extend(code);
            private.extend(b" ND ");
        }
        private.extend(b"end end readonly put noaccess put dup /FontName get exch definefont pop mark currentfile closefile\n");
        let mut font = format!("%!PS-AdobeFont-1.0: {name}\n11 dict begin /FontName /{name} def /FontType 1 def /PaintType 0 def /FontMatrix [0.001 0 0 0.001 0 0] readonly def /Encoding 256 array 0 1 255 {{1 index exch /.notdef put}} for dup 65 /box put readonly def /FontBBox {{0 0 1000 1000}} readonly def currentdict end\ncurrentfile eexec\n").into_bytes();
        let cipher = crypt(private.into_iter(), EEXEC_KEY, false);
        if hex {
            for line in cipher.chunks(32) {
                font.extend(line.iter().flat_map(|b| format!("{b:02X}").into_bytes()));
                font.push(b'\n');
            }
        } else {
            font.extend(cipher);
        }
        font.extend(format!("\n{}cleartomark\n", format!("{}\n", "0".repeat(64)).repeat(8)).bytes());
        font
    }
    /// The glyph, an empty one and a subroutine that only returns.
    fn charstrings(side: u8) -> [Vec<u8>; 3] {
        let number = |n: i32| {
            let mut v = vec![255];
            v.extend(n.to_be_bytes());
            v
        };
        let side = number(side as i32);
        let back = number(-i32::from_be_bytes(side[1..].try_into().unwrap()));
        let mut glyph = [vec![0; 4], number(0), number(1000), vec![13], number(0), number(0), vec![21]].concat();
        glyph.extend([side.clone(), vec![6], side, vec![7], back, vec![6, 9, 14]].concat());
        let empty = [vec![0; 4], number(0), number(500), vec![13, 14]].concat();
        [glyph, empty, vec![0, 0, 0, 0, 11]].map(|code| crypt(code.into_iter(), CHARSTRING_KEY, false))
    }
    const PRIVATE: &[u8] = b"\0\0\0\0dup /Private 8 dict dup begin /RD {string currentfile exch readstring pop} executeonly def /ND {noaccess def} executeonly def /NP {noaccess put} executeonly def /BlueValues [] def /password 5839 def /Subrs 1 array dup 0 5 RD ";
    const SQUARE: &str = "0.000000 0.000000 m\n5.000000 0.000000 l\n5.000000 5.000000 l\n0.000000 5.000000 l";
    #[test]
    fn a_font_that_is_not_installed_gets_the_face_that_ghostscript_takes() {
        for (name, face) in [
            ("ArialNarrow-Bold", "Helvetica-Narrow-Bold"), ("TimesNewRomanPS-BoldItalicMT", "Times-BoldItalic"), ("CourierNewPSMT", "Courier"),
            ("BookAntiqua-Bold", "NewCenturySchlbk-Bold"), ("Swiss721BT-Roman", "Helvetica"), ("Garamond-Italic", "Palatino-Italic"),
            ("NimbusRomNo9L-Medi", "Times-Bold"), ("URWPalladioL-Roma", "Palatino-Roman"), ("Monaco", "Courier-Bold"), ("Calibri-Bold", "Helvetica-Bold"),
        ] {
            assert_eq!(substitute(name), Some(face), "{name}");
        }
        assert_eq!(substitute("Georgia"), None);
    }
    #[test]
    fn a_font_in_the_figure_does_not_end_it() {
        for hex in [false, true] {
            let mut program = b"/before 1 def\n%%BeginFont: A\n".to_vec();
            program.extend(type1_font("ABCDEF+One", 50, hex));
            program.extend(b"%%EndFont\nsystemdict begin\n");
            program.extend(type1_font("ABCDEF+Two", 80, hex));
            program.extend(b"end\n/ABCDEF+One findfont 100 scalefont setfont 0 0 moveto (A) show (A) stringwidth pop 100 eq {0 0 7 before rectfill} if\n/ABCDEF+Two findfont 100 scalefont setfont 20 0 moveto (A) show 0 0 3 3 rectfill\n");
            let (out, error) = figure(&program);
            assert_eq!(error, None);
            assert!(out.contains(SQUARE), "{out}");
            assert!(out.contains("28.000000 8.000000 l"), "{out}");
            assert!(out.contains("7.000000 1.000000 l") && out.contains("3.000000 3.000000 l"), "{out}");
        }
    }
    #[test]
    fn a_font_in_the_figure_comes_before_an_installed_one() {
        let mut eps = b"%!PS\n%%BoundingBox: 0 0 100 100\n".to_vec();
        eps.extend(type1_font("Palatino-Roman", 50, true));
        eps.extend(b"/Palatino-Roman findfont 100 scalefont setfont 0 0 moveto (A) show\n");
        let drawn = Interpreter::new().special("PSfile=\"f\"", 0., 0., |name| match name {
            "f" => Some(eps.clone()),
            _ => Some(type1_font("Palatino-Roman", 80, false)),
        });
        assert!(drawn.unwrap().unwrap().contains(SQUARE));
    }
    #[test]
    fn an_installed_font_is_like_one_that_a_program_defines() {
        let program = "%!PS\n%%BoundingBox: 0 0 100 100\n/Courier findfont begin [ FontBBox ] length 4 eq end /Courier /Font resourcestatus {pop pop true} {false} ifelse and /Nope /Font resourcestatus not and {0 0 5 5 rectfill} if\n";
        let out = Interpreter::new().special("PSfile=\"f\"", 0., 0., |name| match name {
            "f" => Some(program.into()),
            "Courier" => Some(type1_font("Courier", 50, false)),
            _ => None,
        });
        assert!(out.unwrap().unwrap().contains(SQUARE));
    }
    #[test]
    fn a_header_that_is_only_a_font_loads() {
        let font = type1_font("Head", 50, false);
        let split = font.windows(6).position(|w| w == b"eexec\n").unwrap() + 6;
        let mut pfb = Vec::new();
        for (kind, part) in [(1, &font[..split]), (2, &font[split..])] {
            pfb.extend([0x80, kind]);
            pfb.extend((part.len() as u32).to_le_bytes());
            pfb.extend(part);
        }
        pfb.extend([0x80, 3]);
        for file in [font, pfb] {
            let mut i = Interpreter::new();
            assert_eq!(i.special("header=head.pfb", 0., 0., |_| Some(file.clone())).unwrap().unwrap(), "");
            let out = i.special("pst: /Head findfont 100 scalefont setfont 0 0 moveto (A) show", 0., 0., |_| None).unwrap().unwrap();
            assert!(out.contains(SQUARE), "{out}");
        }
    }
    #[test]
    fn copies_of_a_font_keep_its_outlines() {
        let mut program = type1_font("Base", 50, true);
        program.extend(b"/Base findfont dup length dict begin {1 index /FID ne {def} {pop pop} ifelse} forall /FontName /Copy def /Encoding 256 array 0 1 255 {1 index exch /.notdef put} for dup 66 /box put def currentdict end /Copy exch definefont pop\n/Copy findfont 100 scalefont setfont 0 0 moveto (B) show 30 0 moveto /box glyphshow\n");
        let (out, error) = figure(&program);
        assert_eq!(error, None);
        assert!(out.contains(SQUARE) && out.contains("35.000000 5.000000 l"), "{out}");
    }
    #[test]
    fn glyphs_added_after_definefont_are_shown() {
        let mut program = type1_font("Grow", 50, true);
        program.extend(b"/Old /Grow findfont /CharStrings get def /New 2 dict def New /.notdef Old /.notdef get put /Grow findfont dup length dict copy dup /CharStrings New put /Grown exch definefont pop\n/Grown findfont 100 scalefont setfont 0 0 moveto (A) show New /box Old /box get put 40 0 moveto (A) show\n");
        let (out, error) = figure(&program);
        assert_eq!(error, None);
        assert!(out.contains("45.000000 5.000000 l") && !out.contains(SQUARE), "{out}");
    }
    fn shorts(values: &[i32]) -> Vec<u8> {
        values.iter().flat_map(|v| (*v as i16).to_be_bytes()).collect()
    }
    /// The square as a TrueType glyph.
    fn square() -> Vec<u8> {
        let mut glyph = shorts(&[1, 0, 0, 1000, 1000, 3, 0]);
        glyph.extend([1; 4]);
        glyph.extend(shorts(&[0, 1000, 0, -1000, 0, 0, 1000, 0]));
        glyph.resize(glyph.len().next_multiple_of(4), 0);
        glyph
    }
    /// TrueType data with an empty glyph and a square of 1000 of its 1000 units. `parts`
    /// glyphs stand between the two, each made of the next one.
    fn truetype(parts: usize) -> Vec<u8> {
        let glyph = square();
        let mut glyphs = Vec::new();
        for next in 2..parts as i32 + 2 {
            glyphs.extend(shorts(&[-1, 0, 0, 1000, 1000, 2, next, 0]));
        }
        glyphs.extend(glyph);
        let count = parts as i32 + 2;
        let starts = [0].into_iter().chain((0..=parts).map(|i| i * 16)).chain([glyphs.len()]);
        let loca = starts.flat_map(|v| (v as u32).to_be_bytes()).collect();
        let mut head = [0x10000u32, 0x10000, 0, 0x5f0f3cf5].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>();
        head.extend(shorts(&[0, 1000]));
        head.extend([0; 16]);
        head.extend(shorts(&[0, 0, 1000, 1000, 0, 8, 2, 1, 0]));
        let mut hhea = 0x10000u32.to_be_bytes().to_vec();
        hhea.extend(shorts(&[1000, 0, 0, 1000, 0, 0, 1000, 1, 0, 0, 0, 0, 0, 0, 0, count]));
        let mut maxp = 0x10000u32.to_be_bytes().to_vec();
        maxp.extend(shorts(&[count, 4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]));
        let tables = [
            (b"glyf", glyphs),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", shorts(&vec![1000; parts * 2 + 4])),
            (b"loca", loca),
            (b"maxp", maxp),
        ];
        let mut data = 0x10000u32.to_be_bytes().to_vec();
        data.extend(shorts(&[tables.len() as i32, 64, 2, 32]));
        let mut body = Vec::new();
        for (tag, table) in &tables {
            data.extend(*tag);
            for v in [0, 12 + 16 * tables.len() + body.len(), table.len()] {
                data.extend((v as u32).to_be_bytes());
            }
            body.extend(table);
            body.resize(body.len().next_multiple_of(4), 0);
        }
        data.extend(body);
        data
    }
    fn type42(parts: usize) -> String {
        let data = truetype(parts).iter().map(|b| format!("{b:02x}")).collect::<String>();
        // Two strings, both with the padding byte of the format.
        let (one, two) = data.split_at(200);
        format!("8 dict begin /FontType 42 def /FontName /TT def /FontMatrix [1 0 0 1 0 0] def /Encoding 256 array 0 1 255 {{1 index exch /.notdef put}} for dup 65 /box put def /CharStrings << /.notdef 0 /box 1 >> def /sfnts [<{one}00> <{two}00>] def FontName currentdict end definefont pop\n/TT findfont 5 scalefont setfont 0 0 moveto (A) show currentpoint pop round cvi 0 1 1 rectfill 0 0 moveto (z) show 0 0 2 2 rectfill")
    }
    #[test]
    fn type_42_glyphs_are_found_through_charstrings() {
        let program = type42(0);
        let (out, error) = figure(program.as_bytes());
        assert_eq!(error, None);
        assert_eq!(out.matches("5.000000 5.000000 l").count(), 1, "{out}");
        assert!(out.contains("5.000000 0.000000 m\n6.000000 0.000000 l"), "{out}");
    }
    #[test]
    fn glyphs_made_of_glyphs_have_a_limit() {
        let (out, error) = figure(type42(8).as_bytes());
        assert_eq!(error, None);
        assert!(out.contains("5.000000 5.000000 l"), "{out}");
        // FreeType follows such a chain by recursion.
        let (_, error) = figure(type42(30_000).as_bytes());
        assert!(error.unwrap().contains("limitcheck: composite glyph"));
    }
    #[test]
    fn a_small_program_cannot_make_a_huge_font() {
        for font in ["/FontType 42 def /sfnts [20000 {s} repeat]", "/FontType 1 def /Private << /Subrs [20000 {s} repeat] >>"] {
            let program = format!("/s 1000000 string def 9 dict begin /FontMatrix [1 0 0 1 0 0] def /CharStrings << /.notdef 0 >> def {font} def /F currentdict end definefont setfont 0 0 moveto (A) show");
            assert!(figure(program.as_bytes()).1.unwrap().contains("invalidfont"), "{font}");
        }
    }
    const TYPE3: &str = "8 dict begin /FontType 3 def /FontMatrix [.01 0 0 .01 0 0] def /FontBBox [0 0 0 0] def /Encoding 256 array 0 1 255 {1 index exch /.notdef put} for dup 65 /box put def /BuildGlyph {100 0 0 0 50 50 setcachedevice exch pop /box eq {0 0 50 50 rectfill} if} def /BuildChar {1 index /Encoding get exch get 1 index /BuildGlyph get exec} def currentdict end /T3 exch definefont pop /T3 findfont 10 scalefont setfont\n";
    #[test]
    fn type_3_procedures_draw_measure_and_give_paths() {
        for (program, expected) in [
            ("0 0 moveto (A) show", SQUARE),
            ("0 0 moveto (zA) show", "15.000000 5.000000 l"),
            ("(AA) stringwidth pop 0 moveto (A) show", "25.000000 5.000000 l"),
            ("0 0 moveto (A) true charpath pathbbox 4 2 roll pop pop 1 1 rectfill", "5.000000 5.000000 m"),
            ("0 0 moveto (AA) [3 4] xshow (A) show", "12.000000 5.000000 l"),
            ("0 0 moveto (AA) [1 2 3 4] xyshow (A) show", "9.000000 11.000000 l"),
            ("0 0 moveto {pop pop 7 0 rmoveto} (AA) kshow", "22.000000 5.000000 l"),
            ("5 {pop exch pop add 0 moveto} (A) cshow (A) show", "20.000000 5.000000 l"),
            ("0 0 moveto /box glyphshow", SQUARE),
            ("0 0 moveto 2 0 65 1 0 (AA) awidthshow (A) show", "31.000000 5.000000 l"),
        ] {
            // The same with a font that has BuildChar only.
            for font in [TYPE3.to_string(), TYPE3.replace("/BuildGlyph {", "/Glyph {").replace("/BuildGlyph get", "/Glyph get")] {
                if program.contains("glyphshow") && !font.contains("/BuildGlyph {") {
                    continue;
                }
                let (out, error) = figure(format!("{font}{program}").as_bytes());
                assert_eq!(error, None, "{program}");
                assert!(out.contains(expected), "{program}: {out}");
            }
        }
        // A glyph leaves the graphics state and the stacks alone.
        let (out, error) = figure(format!("{} 0 0 moveto (A) show count 0 eq {{0 0 1 1 rectfill}} if", TYPE3.replace("/box eq {", "/box eq {9 dict begin gsave 1 0 0 setrgbcolor ")).as_bytes());
        assert_eq!(error, None);
        assert!(out.contains("1.000000 1.000000 l") && out.ends_with("f\nQ\n"), "{out}");
        assert_eq!(out.matches("1.000000 0.000000 0.000000 rg").count(), 1, "{out}");
    }
    #[test]
    fn a_line_behind_text_starts_where_the_text_ends() {
        for show in ["(A) show", "(A) false charpath fill 10 0 moveto"] {
            let (out, error) = figure(format!("{TYPE3} 0 0 moveto {show} 7 0 rlineto stroke").as_bytes());
            assert_eq!(error, None);
            assert!(out.contains("10.000000 0.000000 m\n17.000000 0.000000 l"), "{out}");
        }
    }
    /// A composite font of two sizes of the square: 10 and 20 wide.
    fn composite(map: &str, entries: &str) -> String {
        format!("{TYPE3} << /FontType 0 /FMapType {map} /FontMatrix [1 0 0 1 0 0] /Encoding [0 1] /FDepVector [/T3 findfont 10 scalefont /T3 findfont 20 scalefont] {entries} >> /C exch definefont setfont\n")
    }
    /// The CMap /M with these ranges, and what else its dictionary has.
    fn cmap(ranges: &str) -> String {
        format!("/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /M def {ranges} endcmap CMapName currentdict /CMap defineresource pop end end\n")
    }
    #[test]
    fn each_mapping_leads_to_the_fonts_in_a_composite_font() {
        let bytes = "1 begincodespacerange <00> <ff> endcodespacerange 1 begincidrange <00> <7f> 0 endcidrange";
        let mapped = format!("{}/C /M [/T3 findfont 10 scalefont /T3 findfont 20 scalefont] composefont setfont", cmap(&format!("{bytes} 1 usefont 1 begincidrange <80> <ff> 0 endcidrange")));
        for (font, text) in [
            (composite("2", ""), "0041 0141"),
            (composite("3", ""), "41 ff01 41"),
            (composite("3", "/EscChar 0"), "41 0001 41"),
            (composite("4", ""), "41 c1"),
            (composite("5", ""), "0041 00c1"),
            (composite("6", "/SubsVector <00 80>"), "41 c1"),
            (composite("7", ""), "41 ff01 41"),
            (composite("8", ""), "41 0e 41"),
            (format!("{TYPE3}{mapped}"), "41 c1"),
            // One composite font in another.
            (format!("{} << /FontType 0 /FMapType 3 /FontMatrix [2 0 0 2 0 0] /Encoding [0 1] /FDepVector [/T3 findfont 5 scalefont /C findfont .5 scalefont] >> /D exch definefont setfont", composite("2", "")), "41 ff01 0141"),
        ] {
            let program = format!("{font} 0 0 moveto <{text}> show currentpoint pop 0 5 5 rectfill <{text}> stringwidth pop 7 5 5 rectfill 0 50 moveto <{text}> [30 40] xshow (|) pop currentpoint pop 9 5 5 rectfill");
            let (out, error) = figure(program.as_bytes());
            assert_eq!(error, None, "{font}");
            assert!(out.contains(SQUARE) && out.contains("20.000000 10.000000 l"), "{font}: {out}");
            assert!(out.contains("30.000000 0.000000 m") && out.contains("30.000000 7.000000 m") && out.contains("70.000000 9.000000 m"), "{font}: {out}");
        }
        for (font, text, message) in [
            (composite("2", ""), "0041 01", "rangecheck"),
            (composite("2", ""), "0541", "rangecheck"),
            (composite("1", ""), "41", "unsupported"),
            (composite("9", ""), "41", "invalidfont: CMap"),
            (format!("{TYPE3} << /FontType 0 /FMapType 2 /FontMatrix [1 0 0 1 0 0] /Encoding [0] /FDepVector 1 array >> dup /FDepVector get 0 2 index put /C exch definefont setfont"), "000000000000000000000000", "limitcheck"),
        ] {
            let (_, error) = figure(format!("{font} 0 0 moveto <{text}> show").as_bytes());
            assert!(error.as_ref().is_some_and(|e| e.contains(message)), "{font}: {error:?}");
        }
    }
    #[test]
    fn operators_count_the_characters_of_a_composite_font() {
        let font = composite("2", "");
        for (program, expected) in [
            // The code to widen is that of all bytes.
            ("0 0 moveto 50 0 16#141 <00410141> widthshow (z) pop currentpoint pop 0 5 5 rectfill", "80.000000 0.000000 m"),
            ("0 0 moveto 1 0 <00410141> ashow currentpoint pop 0 5 5 rectfill", "32.000000 0.000000 m"),
            ("[ {pop exch pop} <00410141> cshow ] aload pop add 0 5 5 rectfill", "30.000000 0.000000 m"),
            ("{pop pop pop rootfont /FontType get currentfont /FontMatrix get 0 get 5 mul 0 5 5 rectfill 0 7 5 5 rectfill} <0141> cshow", "1.000000 0.000000 m"),
        ] {
            let (out, error) = figure(format!("{font} {program}").as_bytes());
            assert_eq!(error, None, "{program}");
            assert!(out.contains(expected), "{program}: {out}");
        }
    }
    #[test]
    fn a_cmap_takes_the_last_definition_and_codes_of_every_length() {
        let base = cmap("2 begincodespacerange <00> <7f> <8140> <81ff> endcodespacerange 1 begincidrange <20> <7f> 100 endcidrange 1 begincidrange <8140> <817f> 1 endcidrange 1 beginnotdefrange <00> <1f> 9 endnotdefrange");
        let changed = cmap("/M usecmap 1 begincidchar <41> 7 endcidchar").replace("/CMapName /M", "/CMapName /N");
        // The square is as large as its CID, and one apart.
        let glyphs = "8 dict begin /CIDFontName /P def /CIDFontType 1 def /FontMatrix [1 0 0 1 0 0] def /BuildGlyph {exch pop dup 1 add 0 setcharwidth 0 0 3 2 roll dup rectfill} def CIDFontName currentdict end /CIDFont defineresource pop";
        let (out, error) = figure(format!("{base}{changed}{glyphs} /C /N [/P] composefont setfont 0 0 moveto <41 8142 01 22 80> show currentpoint pop 50 1 1 rectfill").as_bytes());
        assert_eq!(error, None);
        for corner in ["7.000000 7.000000 l", "11.000000 3.000000 l", "21.000000 9.000000 l", "124.000000 102.000000 l", "126.000000 50.000000 m"] {
            assert!(out.contains(corner), "{corner}: {out}");
        }
        let two_bytes = "/C /Identity-H [/P] composefont setfont 0 0 moveto <00050006> show";
        assert!(figure(format!("{glyphs} {two_bytes}").as_bytes()).0.contains("12.000000 6.000000 l"));
        assert!(figure(format!("{glyphs} /C /Nope [/P] composefont").as_bytes()).1.unwrap().contains("undefinedresource: Nope in CMap"));
    }
    /// A CIDFont with the square as CID 1 and, from a second font of half the size, as CID 2.
    fn cid_font(form: &str) -> Vec<u8> {
        let [glyph, empty, subr] = charstrings(50);
        let mut places = Vec::new();
        let (mut body, start) = (Vec::new(), 4 * 4 + 2 * 3);
        for (font, code) in [(0, &empty), (0, &glyph), (1, &glyph), (0, &vec![])] {
            places.extend([font, 0, 0, (start + body.len()) as u8]);
            body.extend(code);
        }
        for end in [0, subr.len()] {
            places.extend([0, 0, (start + body.len() + end) as u8]);
        }
        body.extend(subr);
        let data = [places, body].concat();
        let font = |scale| format!("8 dict begin /FontMatrix [{scale} 0 0 {scale} 0 0] def /Private 8 dict dup begin /password 5839 def /SubrMapOffset 16 def /SDBytes 3 def /SubrCount 1 def end def currentdict end");
        let mut program = format!("/CIDInit /ProcSet findresource begin 20 dict begin /CIDFontName /Z def /CIDFontType 0 def /CIDCount 3 def /CIDMapOffset 0 def /FDBytes 1 def /GDBytes 3 def /FDArray [{} {}] def ({form}) {} StartData ", font(".001"), font(".0005"), data.len()).into_bytes();
        match form {
            "Hex" => program.extend(data.iter().flat_map(|b| format!("{b:02x}").into_bytes()).chain(*b">")),
            _ => program.extend(data),
        }
        program.push(b'\n');
        program
    }
    #[test]
    fn a_cid_font_of_type_1_glyphs_is_drawn() {
        for form in ["Binary", "Hex"] {
            let program = [cid_font(form), b"/C /Identity-H [/Z] composefont 100 scalefont setfont 0 0 moveto <00010002> show currentpoint pop 0 9 9 rectfill".to_vec()].concat();
            let (out, error) = figure(&program);
            assert_eq!(error, None);
            assert!(out.contains(SQUARE) && out.contains("102.500000 2.500000 l") && out.contains("150.000000 0.000000 m"), "{out}");
        }
        // Programs add glyphs when they need them.
        let [glyph, empty, _] = charstrings(50).map(|code| code.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let program = format!("8 dict begin /CIDFontName /G def /CIDFontType 0 def /FDBytes 1 def /FDArray [<< /FontMatrix [.001 0 0 .001 0 0] /Private << /password 5839 >> >>] def /GlyphDirectory 9 dict dup begin 0 <00{empty}> def end def CIDFontName currentdict end /CIDFont defineresource pop \
            /C /Identity-H [/G] composefont 100 scalefont setfont 0 0 moveto <0000> show /G /CIDFont findresource /GlyphDirectory get 5 <00{glyph}> put <0005> show");
        let (out, error) = figure(program.as_bytes());
        assert_eq!(error, None);
        assert!(out.contains("55.000000 5.000000 l"), "{out}");
    }
    #[test]
    fn the_subroutines_of_a_cid_font_count_as_steps() {
        let program = "/F << /CIDFontType 0 /CIDFontName /F /FontMatrix [1 0 0 1 0 0] /FDBytes 0 /GlyphDirectory << 0 (abc) >> /GlyphData 1000 string
            /FDArray [<< /FontMatrix [1 0 0 1 0 0] /Private << /SubrCount 60000 /SubrMapOffset 0 /SDBytes 0 >> >>] >> /CIDFont defineresource pop
            /C /Identity-H [/F] composefont setfont 0 0 moveto <0000> show";
        let mut i = Interpreter::new();
        i.budget = 5000;
        let error = i.execute_bytes(program.as_bytes()).unwrap_err();
        assert!(error.contains("budget"), "{error}");
    }
    #[test]
    fn tables_that_lie_on_each_other_are_no_font() {
        let count = 60_000u16;
        let mut data = [&[0, 1, 0, 0][..], &count.to_be_bytes(), &[0; 6]].concat();
        for i in 0..count as u32 {
            let tag = if i == 0 { *b"maxp" } else { i.to_be_bytes() };
            data.extend([tag, [0; 4], [0; 4], (4u32 << 20).to_be_bytes()].concat());
        }
        data.resize(4 << 20, 1);
        let glyphs = Value::Array(vec![Value::String(vec![0; 9].into())].into());
        assert!(with_glyphs(&data, &glyphs, usize::MAX).is_none());
    }
    #[test]
    fn a_cid_font_of_truetype_glyphs_is_drawn() {
        let hex = |data: &[u8]| data.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let data = hex(&truetype(0));
        let square = hex(&square());
        let use_it = "0 0 moveto <0003> show currentpoint pop 0 9 9 rectfill";
        for (map, metrics, corner) in [
            ("/CIDMap <0000 0000 0000 0001> def".to_string(), "H", "5.000000 0.000000 m"),
            ("/CIDMap [<0000 0000> <0000 0001>] def".into(), "H", "5.000000 0.000000 m"),
            ("/CIDMap << 3 1 >> def".into(), "H", "5.000000 0.000000 m"),
            ("/CIDMap -2 def".into(), "H", "5.000000 0.000000 m"),
            // The glyphs stand beside the font, here with a width of their own.
            (format!("/CIDMap -2 def /GlyphDirectory << 1 <{square}> >> def"), "H", "5.000000 0.000000 m"),
            (format!("/CIDMap -2 def /MetricsCount 2 def /GlyphDirectory << 1 <07d00000{square}> >> def"), "H", "10.000000 0.000000 m"),
            // From top to bottom, with the glyph in its place already.
            ("/CIDMap -2 def /Metrics2 << 3 [3 0 0 0] >> def".into(), "V", "15.000000 0.000000 m"),
        ] {
            let program = format!("9 dict begin /CIDFontName /TT def /CIDFontType 2 def /FontMatrix [1 0 0 1 0 0] def /GDBytes 2 def {map} /sfnts [<{data}00>] def CIDFontName currentdict end /CIDFont defineresource pop /C /Identity-{metrics} [/TT] composefont 5 scalefont setfont {use_it}");
            let (out, error) = figure(program.as_bytes());
            assert_eq!(error, None, "{map}");
            assert!(out.contains("5.000000 5.000000 l") && out.contains(corner), "{map}: {out}");
        }
    }
    /// CFF data with an empty glyph and the square as /A.
    fn cff() -> Vec<u8> {
        let index = |items: &[&[u8]]| {
            let mut out = (items.len() as u16).to_be_bytes().to_vec();
            let mut at = 1;
            out.extend([1, at]);
            for item in items {
                at += item.len() as u8;
                out.push(at);
            }
            out.extend(items.concat());
            out
        };
        let number = |n: i16| [&[28][..], &n.to_be_bytes()].concat();
        let (side, back) = (number(50), number(-50));
        let glyph = [number(1000), number(0), number(0), vec![21], side.clone(), vec![6], side, vec![7], back, vec![6, 14]].concat();
        let glyphs = index(&[&[14], &glyph]);
        let head = [vec![1, 0, 4, 1], index(&[b"Cf"])].concat();
        // Where the charset, the glyphs and the private data (none) are.
        let places = |charset: usize| [number(charset as i16), vec![15], number(charset as i16 + 3), vec![17], number(0), number(charset as i16), vec![18]].concat();
        let (strings, routines) = ([0, 0], [0, 0]);
        let charset = head.len() + index(&[&places(0)]).len() + 4;
        // The private data say that widths are whole numbers from 0 on.
        [head, index(&[&places(charset)]), strings.to_vec(), routines.to_vec(), vec![0, 0, 34], glyphs].concat()
    }
    #[test]
    fn a_font_set_defines_its_fonts() {
        let data = cff();
        let mut program = format!("/FontSetInit /ProcSet findresource begin /Cf {} StartData ", data.len()).into_bytes();
        program.extend(data);
        program.extend(b"\n/Cf findfont dup /FontType get 2 ne {fail} if 100 scalefont setfont 0 0 moveto (A) show currentpoint pop 0 9 9 rectfill");
        let (out, error) = figure(&program);
        assert_eq!(error, None);
        assert!(out.contains(SQUARE) && out.contains("100.000000 0.000000 m"), "{out}");
    }
    #[test]
    fn broken_composite_fonts_are_errors_but_never_a_crash() {
        let use_it = "/C /Identity-H [/Z] composefont 9 scalefont setfont 0 0 moveto <000100020003> show\n";
        let font = cid_font("Binary");
        for at in 60..font.len() {
            let mut program = font.clone();
            program[at] ^= 0x55;
            program.extend(use_it.bytes());
            figure(&program);
        }
        let data = cff();
        for at in 0..data.len() {
            let mut broken = data.clone();
            broken[at] ^= 0x7f;
            let _ = font_set(broken);
            let _ = font_set(data[..at].to_vec());
        }
        let data = truetype(1);
        let glyphs = Value::Dict(Rc::new(RefCell::new(BTreeMap::from([("\u{1}1".into(), Value::String(square().into()))]))));
        for at in 0..data.len() {
            let mut broken = data.clone();
            broken[at] ^= 0x7f;
            for font in [with_glyphs(&broken, &glyphs, 4), with_glyphs(&data[..at], &glyphs, 0)].into_iter().flatten() {
                let _ = Font::new(font).and_then(|font| font.outline(1));
            }
        }
        for map in ["9 dict begin (1) usefont", "9 dict begin begincmap 1 begincidrange <00> <ff> endcidrange endcmap", "9 dict begin begincmap 1 begincidrange (12345) <ff> 1 endcidrange", "endcidrange", "begincmap", "{composefont}", "/M usecmap", "(Binary) 9 StartData", "/a 9 StartData"] {
            figure(format!("/CIDInit /ProcSet findresource begin {map}").as_bytes());
        }
    }
    #[test]
    fn a_glyph_that_shows_itself_is_stopped() {
        let font = TYPE3.replace("0 0 50 50 rectfill", "0 0 moveto (A) show").replace("[.01 0 0 .01 0 0]", "[1 0 0 1 0 0]").replace("10 scalefont", "1 scalefont");
        let (_, error) = figure(format!("{font} 0 0 moveto (A) show").as_bytes());
        let error = error.unwrap();
        assert!(error.contains("limitcheck"), "{error}");
    }
    #[test]
    fn broken_fonts_are_errors_or_other_fonts_but_never_a_crash() {
        let font = type1_font("Bad", 50, false);
        for cut in (60..font.len()).step_by(37) {
            let mut program = font[..cut].to_vec();
            program.extend(b"\n/Bad findfont 9 scalefont setfont 0 0 moveto (A) show\n");
            figure(&program);
            let mut program = font.clone();
            program[cut] ^= 0x55;
            program.extend(b"\n/Bad findfont 9 scalefont setfont 0 0 moveto (A) show\n");
            figure(&program);
        }
    }
}
