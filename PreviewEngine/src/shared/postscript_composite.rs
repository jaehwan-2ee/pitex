// Original Pitex composite fonts, from the Adobe PLRM (5.10 and 5.11) and Adobe Technical Notes
// 5014 (CMap and CIDFont files), 5012 (Type 42) and 5176 (CFF).
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::fonts::{Character, Glyph};
use super::*;

/// What the ProcSets of the interpreter hold; programs `begin` them.
const CID_INIT: &str = "begincmap endcmap usecmap usefont begincodespacerange endcodespacerange begincidchar endcidchar \
    begincidrange endcidrange beginnotdefchar endnotdefchar beginnotdefrange endnotdefrange beginbfchar endbfchar \
    beginbfrange endbfrange StartData";
/// The mapping of a CMap under this key: records of `Mapping::SIZE` bytes in a string.
const MAPPING: &str = ".mapping";
/// The font number that `usefont` sets for the ranges that follow.
const USED_FONT: &str = ".usefont";
/// Here a CIDFont of Type 1 glyphs has them as fonts: a dictionary, by the index in FDArray.
const PARTS: &str = ".parts";
/// Composite fonts may be this deep in each other.
const MAX_NESTING: usize = 5;
const IDENTITY: [f64; 6] = [1., 0., 0., 1., 0., 0.];

/// The ProcSets that programs look for before they use composite fonts.
pub(super) fn procsets() -> Value {
    let set = |names: &'static str| {
        let entries = names.split_whitespace().map(|name| (name.into(), Value::Op(name))).collect::<BTreeMap<_, _>>();
        Value::Dict(Rc::new(RefCell::new(entries)))
    };
    let sets = BTreeMap::from([("CIDInit".into(), set(CID_INIT)), ("FontSetInit".into(), set("StartData"))]);
    Value::Dict(Rc::new(RefCell::new(sets)))
}
/// The CMaps that every interpreter has: two bytes are the CID.
pub(super) fn identity_cmap(name: &str) -> Option<Value> {
    let vertical = match name {
        "Identity-H" | "Identity" => 0.,
        "Identity-V" => 1.,
        _ => return None,
    };
    let range = |kind| Mapping { kind, length: 2, font: 0, low: 0, high: 0xffff, value: 0 }.bytes();
    let info = BTreeMap::from([
        ("Registry".into(), Value::String(b"Adobe".to_vec().into())),
        ("Ordering".into(), Value::String(b"Identity".to_vec().into())),
        ("Supplement".into(), Value::Number(0.)),
    ]);
    Some(Value::Dict(Rc::new(RefCell::new(BTreeMap::from([
        ("CMapName".into(), Value::Name(name.into())),
        ("CMapType".into(), Value::Number(1.)),
        ("CIDSystemInfo".into(), Value::Dict(Rc::new(RefCell::new(info)))),
        ("WMode".into(), Value::Number(vertical)),
        (MAPPING.into(), Value::String([range(Kind::CodeSpace), range(Kind::Cid)].concat().into())),
    ])))))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    CodeSpace = 0,
    Cid = 1,
    NotDef = 2,
    Code = 3,
}
/// What a CMap does with the codes from `low` to `high`, all of `length` bytes.
struct Mapping {
    kind: Kind,
    length: u8,
    font: u8,
    low: u32,
    high: u32,
    value: u32,
}
impl Mapping {
    const SIZE: usize = 15;
    fn bytes(&self) -> Vec<u8> {
        let head = [self.kind as u8, self.length, self.font];
        [&head[..], &self.low.to_be_bytes(), &self.high.to_be_bytes(), &self.value.to_be_bytes()].concat()
    }
    fn read(bytes: &[u8]) -> Self {
        let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let kind = [Kind::CodeSpace, Kind::Cid, Kind::NotDef, Kind::Code][bytes[0] as usize % 4];
        Self { kind, length: bytes[1], font: bytes[2], low: number(3), high: number(7), value: number(11) }
    }
    /// A range of codes is one of each byte, not of the whole number.
    fn contains(&self, code: u32, length: usize) -> bool {
        self.length as usize == length
            && (0..length).all(|byte| {
                let of = |n: u32| (n >> (8 * byte)) as u8;
                (of(self.low)..=of(self.high)).contains(&of(code))
            })
    }
}
fn number(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |n, b| n << 8 | *b as u32)
}
/// Part of long data: a string, or strings none of which ends inside of such a part.
fn part(data: &Value, start: usize, length: usize) -> Option<Value> {
    match data {
        Value::String(s) => s.interval(start, length).ok().map(Value::String),
        Value::Array(strings) | Value::Proc(strings) => {
            let mut start = start;
            for string in strings.borrow().iter() {
                let Value::String(string) = string else { return None };
                let size = string.borrow().len();
                if start < size {
                    return string.interval(start, length).ok().map(Value::String);
                }
                start -= size;
            }
            None
        }
        _ => None,
    }
}
fn entry(dict: &Dict, key: &str) -> Option<Value> {
    dict.borrow().get(key).cloned()
}
/// A length or an offset that a font gives; no font is longer than the limit.
fn size(dict: &Dict, key: &str) -> usize {
    entry(dict, key).and_then(|v| v.number().ok()).unwrap_or(0.).min(1e9) as usize
}

impl Interpreter {
    pub(super) fn composite_operator(&mut self, op: &str) -> Result<(), String> {
        match op {
            "begincmap" => self.set_current(MAPPING, Value::String(vec![].into()))?,
            "endcmap" => {}
            "usefont" => {
                let font = self.pop()?;
                font.number()?;
                self.set_current(USED_FONT, font)?;
            }
            "usecmap" => {
                let name = self.pop()?;
                let base = self.find_cmap(name)?;
                let Some(mapping) = entry(&base, MAPPING) else { return Err("invalidfont: usecmap".into()) };
                self.set_current(MAPPING, mapping)?;
            }
            _ if op.starts_with("begin") => {
                self.num()?;
                self.stack.push(Value::Mark);
            }
            "StartData" => {
                let length = self.num()? as usize;
                let form = self.pop()?;
                self.start_data(form, length)?;
            }
            "composefont" => {
                let fonts = self.array()?;
                let cmap = self.pop()?;
                let cmap = self.find_cmap(cmap)?;
                let name = self.pop()?;
                let mut descendants = Vec::new();
                for font in fonts.borrow().to_vec() {
                    descendants.push(match &font {
                        Value::Dict(_) => font,
                        // A CIDFont goes before a font of the same name.
                        _ => match self.resource("CIDFont", &font.key()?)? {
                            Some(font) => font,
                            None => {
                                self.stack.push(font);
                                self.operator("findfont")?;
                                self.pop()?
                            }
                        },
                    });
                }
                let count = descendants.len();
                let font = BTreeMap::from([
                    ("FontType".into(), Value::Number(0.)),
                    ("FMapType".into(), Value::Number(9.)),
                    ("FontName".into(), name.clone()),
                    ("FontMatrix".into(), Value::Array(IDENTITY.map(Value::Number).to_vec().into())),
                    ("Encoding".into(), Value::Array((0..count).map(|i| Value::Number(i as f64)).collect::<Vec<_>>().into())),
                    ("FDepVector".into(), Value::Array(descendants.into())),
                    ("WMode".into(), entry(&cmap, "WMode").unwrap_or(Value::Number(0.))),
                    ("CMap".into(), Value::Dict(cmap)),
                ]);
                self.stack.extend([name, Value::Dict(Rc::new(RefCell::new(font)))]);
                self.operator("definefont")?;
            }
            _ if op.starts_with("end") => self.end_ranges(op)?,
            _ => return Err(format!("unsupported operator {op}")),
        }
        Ok(())
    }
    /// An entry of the dictionary that the program fills.
    fn set_current(&mut self, key: &str, value: Value) -> Result<(), String> {
        let dict = self.dicts.last().ok_or("dictstackunderflow")?.clone();
        self.vm.store(&Value::Dict(dict.clone()), &value)?;
        put(&dict, key, value);
        Ok(())
    }
    fn find_cmap(&mut self, cmap: Value) -> Result<Dict, String> {
        if let Value::Dict(cmap) = cmap {
            return Ok(cmap);
        }
        let name = cmap.key()?;
        match self.resource("CMap", &name)? {
            Some(Value::Dict(cmap)) => Ok(cmap),
            _ => Err(format!("undefinedresource: {name} in CMap")),
        }
    }
    fn end_ranges(&mut self, op: &str) -> Result<(), String> {
        let mark = self.stack.iter().rposition(|v| matches!(v, Value::Mark)).ok_or("unmatchedmark")?;
        let values = self.stack.split_off(mark);
        let kind = match op {
            "endcodespacerange" => Kind::CodeSpace,
            "endcidchar" | "endcidrange" => Kind::Cid,
            "endnotdefchar" | "endnotdefrange" => Kind::NotDef,
            _ => Kind::Code,
        };
        let dict = self.dicts.last().ok_or("dictstackunderflow")?.clone();
        let mut mapping = match entry(&dict, MAPPING) {
            Some(Value::String(known)) => known.borrow().to_vec(),
            _ => vec![],
        };
        let font = size(&dict, USED_FONT) as u8;
        let code = |value: &Value| match value {
            Value::String(s) if (1..=4).contains(&s.borrow().len()) => Ok((number(&s.borrow()), s.borrow().len() as u8)),
            _ => Err("typecheck: code of a CMap".to_string()),
        };
        let each = if op.ends_with("char") || kind == Kind::CodeSpace { 2 } else { 3 };
        for values in values[1..].chunks_exact(each) {
            let (low, length) = code(&values[0])?;
            let (high, value) = match &values[1..] {
                [high] if kind == Kind::CodeSpace => (code(high)?.0, None),
                [value] => (low, Some(value)),
                [high, value] => (code(high)?.0, Some(value)),
                _ => unreachable!(),
            };
            let mut add = |low, high, value: Option<&Value>| {
                let value = match value {
                    None => 0,
                    Some(Value::Number(n) | Value::Real(n)) => *n as u32,
                    // The text of a glyph, for a CMap that shows none.
                    Some(value) => match code(value) { Ok((code, _)) => code, Err(_) => return },
                };
                mapping.extend(Mapping { kind, length, font, low, high, value }.bytes());
            };
            match value {
                Some(Value::Array(list)) => {
                    for (i, value) in list.borrow().iter().enumerate().take(256) {
                        add(low.wrapping_add(i as u32), low.wrapping_add(i as u32), Some(value));
                    }
                }
                value => add(low, high, value),
            }
        }
        self.vm.allocated += mapping.len();
        self.set_current(MAPPING, Value::String(mapping.into()))
    }
    /// The data of a font right behind the operator, which also defines the font.
    fn start_data(&mut self, form: Value, length: usize) -> Result<(), String> {
        let file = self.current_file.clone().ok_or("ioerror: StartData")?;
        self.materialize_file(&file)?;
        let hex = matches!(&form, Value::String(s) if &*s.borrow() == b"Hex");
        let data = {
            let mut file = file.borrow_mut();
            let (data, at) = &mut *file;
            let rest = &data[*at..];
            let (found, used) = if hex {
                images::decode(rest, "ASCIIHexDecode")?
            } else {
                let end = length.min(rest.len());
                (rest[..end].to_vec(), end)
            };
            *at += used;
            found
        };
        self.vm.allocated += data.len();
        if matches!(form, Value::String(_)) {
            // The glyphs of the CIDFont whose dictionary the program is filling.
            self.set_current("GlyphData", Value::String(data.into()))?;
            let font = self.dicts.pop().ok_or("dictstackunderflow")?;
            let name = entry(&font, "CIDFontName").ok_or("invalidfont: CIDFontName")?;
            self.stack.extend([name, Value::Dict(font), Value::Name("CIDFont".into())]);
            self.operator("defineresource")?;
            self.pop()?;
        } else {
            for (name, dict) in fonts::font_set(data)? {
                let category = if dict.contains_key("CIDFontType") { "CIDFont" } else { "Font" };
                self.stack.extend([Value::Name(name.into()), Value::Dict(Rc::new(RefCell::new(dict))), Value::Name(category.into())]);
                self.operator("defineresource")?;
                self.pop()?;
            }
        }
        // The ProcSet, which the program has begun.
        if self.dicts.len() > 3 {
            self.dicts.pop();
        }
        Ok(())
    }
    /// What an interpreter adds to a CIDFont when it is defined.
    pub(super) fn complete_cid_font(&mut self, font: &Dict) -> Result<(), String> {
        let kind = entry(font, "CIDFontType").ok_or("invalidfont: CIDFontType")?.number()?;
        self.vm.touch(&Value::Dict(font.clone()));
        let mut font = font.borrow_mut();
        font.insert("FontType".into(), Value::Number(9. + kind));
        font.entry("FontMatrix".into()).or_insert_with(|| Value::Array(IDENTITY.map(Value::Number).to_vec().into()));
        // A copy with other glyphs must not find those of the first one.
        font.insert(PARTS.into(), Value::Dict(Default::default()));
        font.entry("CharStrings".into()).or_insert_with(|| Value::Dict(Default::default()));
        if let Some(Value::Array(strings) | Value::Proc(strings)) = font.get("GlyphData").cloned() {
            let all = strings.borrow().iter().flat_map(|s| if let Value::String(s) = s { s.borrow().to_vec() } else { vec![] }).collect::<Vec<_>>();
            self.vm.allocated += all.len();
            font.insert("GlyphData".into(), Value::String(all.into()));
        }
        Ok(())
    }

    /// The characters of a string in the current font. A composite font maps the bytes
    /// to the characters of others.
    pub(super) fn characters(&mut self, bytes: &[u8]) -> Result<Vec<Character>, String> {
        // Each takes far more memory than its byte.
        if bytes.len() > 1 << 20 {
            return Err("limitcheck: length of a text".into());
        }
        let root = self.graphics.font.clone().ok_or("invalidfont: no currentfont")?;
        if entry(&root, "FontType").and_then(|v| v.number().ok()) != Some(0.) {
            let simple = |code: &u8| Character { font: root.clone(), parent: IDENTITY, glyph: Glyph::Code(*code), code: *code as u32, vertical: false };
            return Ok(bytes.iter().map(simple).collect());
        }
        let vertical = size(&root, "WMode") == 1;
        let mut characters = Vec::new();
        let mut at = 0;
        // The fonts that are chosen until the next escape or shift, and what each of them chose.
        let mut modal = vec![(root.clone(), 0)];
        if matches!(size(&root, "FMapType"), 3 | 7 | 8) {
            self.choose(&mut modal, 0)?;
        }
        while at < bytes.len() {
            self.tick()?;
            let (mut font, chosen) = modal.last().ok_or("invalidfont")?.clone();
            let mut take = || { at += 1; bytes.get(at - 1).map(|b| *b as usize).ok_or("rangecheck: string for a composite font") };
            let mut code = take()?;
            let mut value = code as u32;
            let depth = modal.len();
            match size(&font, "FMapType") {
                kind @ (3 | 7) => {
                    let escape = entry(&font, "EscChar").and_then(|v| v.number().ok()).unwrap_or(255.) as usize;
                    if code == escape {
                        let mut choice = take()?;
                        if kind == 7 && choice == escape {
                            choice = 256 + take()?;
                        } else if choice == escape && depth > 1 {
                            // Back to the font around this one, which has the same escape.
                            modal.pop();
                            choice = take()?;
                        }
                        self.choose(&mut modal, choice)?;
                        continue;
                    }
                    value += (chosen as u32) << 8;
                    font = self.descendant(&font, chosen)?;
                }
                8 => {
                    let shift = |key, default| entry(&font, key).and_then(|v| v.number().ok()).unwrap_or(default) as usize;
                    let (out, into) = (shift("ShiftOut", 14.), shift("ShiftIn", 15.));
                    if code == out || code == into {
                        self.choose(&mut modal, (code == out) as usize)?;
                        continue;
                    }
                    font = self.descendant(&font, chosen)?;
                }
                _ => {}
            }
            let mut matrix = modal.iter().skip(1).try_fold(Self::font_matrix(&root)?, |all, (font, _)| Ok::<_, String>(multiply(all, Self::font_matrix(font)?)))?;
            let mut cid = None;
            for nesting in depth.. {
                if entry(&font, "FontType").and_then(|v| v.number().ok()) != Some(0.) {
                    break;
                }
                if nesting >= MAX_NESTING {
                    return Err("limitcheck: composite fonts in each other".into());
                }
                if !Rc::ptr_eq(&font, &root) {
                    matrix = multiply(matrix, Self::font_matrix(&font)?);
                }
                let mut more = || { let next = take()?; value = value << 8 | next as u32; Ok::<_, String>(next) };
                let choice = match size(&font, "FMapType") {
                    2 => std::mem::replace(&mut code, more()?),
                    4 => { let all = code; code &= 127; all >> 7 }
                    5 => { let all = code << 8 | more()?; code = all & 127; all >> 7 }
                    6 => {
                        let Some(Value::String(vector)) = entry(&font, "SubsVector") else { return Err("invalidfont: SubsVector".into()) };
                        let vector = vector.borrow();
                        let width = *vector.first().ok_or("invalidfont: SubsVector")? as usize + 1;
                        if width > 4 {
                            return Err("rangecheck: SubsVector".into());
                        }
                        for _ in 1..width {
                            code = code << 8 | more()?;
                        }
                        let mut choice = 0;
                        for range in vector[1..].chunks_exact(width).map(|range| number(range) as usize) {
                            if code < range { break; }
                            code -= range;
                            choice += 1;
                        }
                        choice
                    }
                    9 => {
                        let Some(Value::Dict(cmap)) = entry(&font, "CMap") else { return Err("invalidfont: CMap".into()) };
                        let Some(Value::String(mapping)) = entry(&cmap, MAPPING) else { return Err("invalidfont: CMap".into()) };
                        let start = at - 1;
                        let (length, choice, glyph) = map_code(&mapping.borrow(), &bytes[start..]);
                        at = start + length;
                        value = number(&bytes[start..at]);
                        code = glyph as usize & 255;
                        cid = Some(glyph);
                        font = self.descendant(&font, choice as usize)?;
                        break;
                    }
                    kind => return Err(format!("invalidfont: composite fonts with FMapType {kind} here are unsupported")),
                };
                font = self.descendant(&font, choice)?;
            }
            let glyph = match cid {
                Some(cid) if entry(&font, "CIDFontType").is_some() => Glyph::Cid(cid),
                _ => Glyph::Code(code as u8),
            };
            characters.push(Character { font, parent: matrix, glyph, code: value, vertical });
        }
        Ok(characters)
    }
    fn font_matrix(font: &Dict) -> Result<[f64; 6], String> {
        Self::matrix_value(&entry(font, "FontMatrix").ok_or("invalidfont: matrix")?)
    }
    /// The font that a composite one has under this number.
    fn descendant(&self, font: &Dict, choice: usize) -> Result<Dict, String> {
        let list = |key: &str| match entry(font, key) {
            Some(Value::Array(list) | Value::Proc(list)) => Ok(list),
            _ => Err(format!("invalidfont: {key}")),
        };
        let index = list("Encoding")?.borrow().get(choice).ok_or("rangecheck: composite font")?.number()? as usize;
        let fonts = list("FDepVector")?;
        let found = fonts.borrow().get(index).cloned();
        match found {
            Some(Value::Dict(font)) => Ok(font),
            _ => Err("rangecheck: composite font".into()),
        }
    }
    /// An escape or a shift chose this font for the characters that follow.
    fn choose(&self, modal: &mut Vec<(Dict, usize)>, choice: usize) -> Result<(), String> {
        let last = modal.last_mut().ok_or("invalidfont")?;
        last.1 = choice;
        let font = self.descendant(&last.0, choice)?;
        let kind = size(&font, "FMapType");
        if entry(&font, "FontType").and_then(|v| v.number().ok()) == Some(0.) && matches!(kind, 3 | 7 | 8) {
            if modal.len() >= MAX_NESTING {
                return Err("limitcheck: composite fonts in each other".into());
            }
            modal.push((font, 0));
        }
        Ok(())
    }
    /// The glyph of a CIDFont, which goes by its CID, as one that the font files know.
    /// In vertical writing also the way to the next glyph, and the place from which that
    /// starts; Ghostscript writes glyphs from left to right for which the font has no such.
    pub(super) fn cid_character(&mut self, mut character: Character) -> Result<(Character, Option<[f64; 4]>), String> {
        let Glyph::Cid(cid) = character.glyph else { return Ok((character, None)) };
        let font = character.font.clone();
        let metrics = match entry(&font, "Metrics2").filter(|_| character.vertical) {
            Some(Value::Dict(all)) => {
                let found = all.borrow().get(&*Value::Number(cid as f64).key()?).cloned();
                found.map(|v| color::numbers(&v)).transpose()?.and_then(|v| v.try_into().ok())
            }
            _ => None,
        };
        match size(&font, "CIDFontType") {
            0 if entry(&font, fonts::CFF).is_none() => {
                let (index, name) = self.type1_part(&font, cid)?;
                let parts = entry(&font, PARTS);
                let part = match &parts { Some(Value::Dict(parts)) => entry(parts, &index.to_string()), _ => None };
                let Some(Value::Dict(part)) = part else { return Err("invalidfont: FDArray".into()) };
                character.parent = multiply(character.parent, Self::font_matrix(&font)?);
                character.font = part;
                character.glyph = Glyph::Name(name);
            }
            // Fonts of CFF data take the CID itself.
            0 => character.glyph = Glyph::Index(cid),
            2 => character.glyph = Glyph::Index(glyph_index(&font, cid)?),
            _ => {}
        }
        Ok((character, metrics))
    }
    /// Which part of a CIDFont of Type 1 glyphs has the glyph, and under which name.
    fn type1_part(&mut self, font: &Dict, cid: u32) -> Result<(usize, String), String> {
        let Some(Value::Dict(parts)) = entry(font, PARTS) else { return Err("invalidfont: CIDFont is not defined".into()) };
        // Not every font has all characters; what it has for them is CID 0.
        let (index, name) = match charstring(font, cid)? {
            Some((index, _)) => (index, glyph_name(cid)),
            None => (charstring(font, 0)?.ok_or("invalidfont: glyph of a CIDFont")?.0, glyph_name(0)),
        };
        // Programs may add glyphs at any time.
        let has = |parts: &Dict| match entry(parts, &index.to_string()) {
            Some(Value::Dict(part)) => match entry(&part, "CharStrings") {
                Some(Value::Dict(glyphs)) => glyphs.borrow().contains_key(&name),
                _ => false,
            },
            _ => false,
        };
        if !has(&parts) {
            self.collect_type1(font, &parts)?;
        }
        Ok((index, name))
    }
    /// Make fonts of all glyphs there are now: a small one for each font of FDArray.
    fn collect_type1(&mut self, font: &Dict, parts: &Dict) -> Result<(), String> {
        let Some(Value::Array(list) | Value::Proc(list)) = entry(font, "FDArray") else { return Err("invalidfont: FDArray".into()) };
        let list = list.borrow().to_vec();
        let mut glyphs = vec![BTreeMap::new(); list.len()];
        let cids: Vec<u32> = match entry(font, "GlyphDirectory") {
            Some(Value::Dict(all)) => all.borrow().keys().filter_map(|key| Value::from_key(key).number().ok()).map(|cid| cid as u32).collect(),
            Some(Value::Array(all)) => (0..all.borrow().len() as u32).collect(),
            _ => (0..size(font, "CIDCount").min(65536) as u32).collect(),
        };
        for cid in cids {
            self.tick()?;
            if let Some((index, outline)) = charstring(font, cid)? {
                if let Some(glyphs) = glyphs.get_mut(index) {
                    glyphs.insert(glyph_name(cid), outline);
                }
            }
        }
        for (index, glyphs) in glyphs.into_iter().enumerate().filter(|(_, glyphs)| !glyphs.is_empty()) {
            let Value::Dict(source) = &list[index] else { return Err("invalidfont: FDArray".into()) };
            let mut part = source.borrow().clone();
            let Some(Value::Dict(private)) = part.get("Private").cloned() else { return Err("invalidfont: Private".into()) };
            let count = size(&private, "SubrCount").min(65536);
            if count > 0 && !private.borrow().contains_key("Subrs") {
                let (map, width) = (size(&private, "SubrMapOffset"), size(&private, "SDBytes"));
                let data = entry(font, "GlyphData").ok_or("invalidfont: GlyphData")?;
                let offset = |i: usize| match part_number(&data, map + i * width, width) {
                    Some(offset) => Ok(offset),
                    None => Err("invalidfont: SubrMapOffset".to_string()),
                };
                let mut subrs = Vec::new();
                for i in 0..count {
                    self.tick()?;
                    let (start, end) = (offset(i)?, offset(i + 1)?);
                    subrs.push(self::part(&data, start, end.saturating_sub(start)).ok_or("invalidfont: Subrs")?);
                }
                let mut whole = private.borrow().clone();
                whole.insert("Subrs".into(), Value::Array(subrs.into()));
                part.insert("Private".into(), Value::Dict(Rc::new(RefCell::new(whole))));
            }
            part.insert("FontType".into(), Value::Number(1.));
            part.insert("CharStrings".into(), Value::Dict(Rc::new(RefCell::new(glyphs))));
            let part = Value::Dict(Rc::new(RefCell::new(part)));
            self.vm.store(&Value::Dict(parts.clone()), &part)?;
            put(parts, &index.to_string(), part);
        }
        Ok(())
    }
}
/// The name that a glyph of a CIDFont gets in a Type 1 font.
fn glyph_name(cid: u32) -> String {
    if cid == 0 { ".notdef".into() } else { format!("c{cid}") }
}
fn part_number(data: &Value, start: usize, length: usize) -> Option<usize> {
    if length > 4 { return None; }
    match part(data, start, length)? {
        Value::String(s) => Some(number(&s.borrow()) as usize),
        _ => None,
    }
}
/// The outline of a glyph of a CIDFont of Type 1 glyphs and its font in FDArray.
fn charstring(font: &Dict, cid: u32) -> Result<Option<(usize, Value)>, String> {
    let bytes = size(font, "FDBytes");
    let glyph = match entry(font, "GlyphDirectory") {
        Some(Value::Dict(all)) => all.borrow().get(&*Value::Number(cid as f64).key()?).cloned(),
        Some(Value::Array(all)) => all.borrow().get(cid as usize).cloned(),
        _ => None,
    };
    if let Some(glyph @ Value::String(_)) = glyph {
        let Value::String(text) = &glyph else { unreachable!() };
        let length = text.borrow().len();
        let index = part_number(&glyph, 0, bytes.min(length)).unwrap_or(0);
        return Ok(part(&glyph, bytes, length.saturating_sub(bytes)).map(|outline| (index, outline)));
    }
    let Some(data) = entry(font, "GlyphData") else { return Ok(None) };
    if cid as usize >= size(font, "CIDCount") {
        return Ok(None);
    }
    let width = bytes + size(font, "GDBytes");
    let at = size(font, "CIDMapOffset").saturating_add(cid as usize * width);
    let offset = |at| part_number(&data, at, width - bytes);
    let (Some(index), Some(start), Some(end)) = (part_number(&data, at, bytes), offset(at + bytes), offset(at + bytes + width)) else {
        return Err("invalidfont: CIDMapOffset".into());
    };
    Ok(if end > start { part(&data, start, end - start).map(|outline| (index, outline)) } else { None })
}
/// The number of a glyph in the TrueType font of a CIDFont.
fn glyph_index(font: &Dict, cid: u32) -> Result<u32, String> {
    let width = size(font, "GDBytes").clamp(1, 4);
    Ok(match entry(font, "CIDMap") {
        Some(Value::Number(n) | Value::Real(n)) => (cid as f64 + n) as u32,
        Some(Value::Dict(map)) => {
            let found = map.borrow().get(&*Value::Number(cid as f64).key()?).cloned();
            found.map_or(Ok(0.), |v| v.number())? as u32
        }
        Some(map) => part_number(&map, cid as usize * width, width).unwrap_or(0) as u32,
        None => cid,
    })
}
/// How many bytes the next character has, its font and its CID or code. Later
/// definitions win over those of a CMap they build on.
fn map_code(mapping: &[u8], bytes: &[u8]) -> (usize, u8, u32) {
    let all = || mapping.chunks_exact(Mapping::SIZE).rev().map(Mapping::read);
    let spaces = || all().filter(|m| m.kind == Kind::CodeSpace);
    let fits = |length: &usize| spaces().any(|m| m.contains(number(&bytes[..*length]), *length));
    let Some(length) = (1..=bytes.len().min(4)).find(fits) else {
        let shortest = spaces().map(|m| m.length as usize).min().unwrap_or(1);
        return (shortest.clamp(1, bytes.len()), 0, 0);
    };
    let code = number(&bytes[..length]);
    let mut undefined = (length, 0, 0);
    for m in all().filter(|m| m.contains(code, length)) {
        match m.kind {
            Kind::Cid | Kind::Code => return (length, m.font, m.value.wrapping_add(code - m.low)),
            Kind::NotDef => undefined = (length, m.font, m.value),
            Kind::CodeSpace => {}
        }
    }
    undefined
}
