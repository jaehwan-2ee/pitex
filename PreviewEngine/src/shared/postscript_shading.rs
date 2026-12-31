// Original Pitex PostScript/PDF shading bridge, from the Adobe PLRM and ISO 32000.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
#[derive(Clone, PartialEq)]
pub struct Object {
    pub dictionary: String,
    pub data: Option<Vec<u8>>,
}
#[derive(Clone)]
pub struct Shading {
    pub name: String,
    pub objects: Vec<Object>,
    pub root: usize,
}
const MAX_SHADING_DEPTH: usize = 256;
/// Arrays that hold one array many times, level by level, would grow without end. This is
/// for all bytes that one object of a program may come to.
pub(super) const MAX_UNFOLDED: usize = 16 * 1024 * 1024;
pub(super) fn unfold(room: &mut usize, bytes: usize) -> Result<(), String> {
    *room = room.checked_sub(bytes).ok_or("limitcheck: size of a color or shading object")?;
    Ok(())
}
fn pdf_depth(value: &Value, vm: &vm::Vm, depth: usize, room: &mut usize) -> Result<String, String> {
    if depth > MAX_SHADING_DEPTH {
        return Err("limitcheck: PDF shading recursion".into());
    }
    unfold(room, 32 + if let Value::String(data) = value { data.borrow().len() } else { 0 })?;
    vm.read(value)?;
    Ok(match value {
        Value::Number(n) | Value::Real(n) if n.is_finite() => { let mut text=format!("{n:.10}");while text.ends_with('0'){text.pop();}if text.ends_with('.'){text.pop();}if text=="-0"{text="0".into();}text },
        Value::Bool(b) => b.to_string(),
        Value::Name(name) | Value::Word(name) => {
            let mut out = String::from("/");
            for byte in name.bytes() {
                if byte <= 32 || byte >= 127 || b"#/%()<>[]{}@".contains(&byte) {
                    out += &format!("#{byte:02X}");
                } else {
                    out.push(byte as char);
                }
            }
            out
        }
        Value::String(data) => format!(
            "<{}>",
            data.borrow()
                .iter()
                .map(|v| format!("{v:02X}"))
                .collect::<String>()
        ),
        Value::Array(array) => format!(
            "[{}]",
            array
                .borrow()
                .iter()
                .map(|v| pdf_depth(v, vm, depth + 1, room))
                .collect::<Result<Vec<_>, _>>()?
                .join(" ")
        ),
        Value::Dict(dict) => format!(
            "<<{}>>",
            dict.borrow()
                .iter()
                .map(|(k, v)| Ok(format!(
                    "{} {}",
                    pdf_depth(&Value::Name(k.as_str().into()), vm, depth + 1, room)?,
                    pdf_depth(v, vm, depth + 1, room)?
                )))
                .collect::<Result<Vec<_>, String>>()?
                .join(" ")
        ),
        Value::Null => "null".into(),
        _ => return Err("typecheck: PDF shading value".into()),
    })
}
fn source(value: &Value, vm: &vm::Vm) -> Result<Vec<u8>, String> {
    vm.read(value)?;
    match value {
        Value::String(data) => Ok(data.borrow().to_vec()),
        Value::File(file) => {
            let mut file = file.borrow_mut();
            let data = file.0[file.1..].to_vec();
            file.1 = file.0.len();
            Ok(data)
        }
        _ => Err("typecheck: shading DataSource".into()),
    }
}
/// The numbers of a mesh as the string that a PDF file needs, and how to read it. Without
/// a space the colour is one number for the shading's function.
fn mesh(kind: i32, numbers: &[f64], space: Option<&color::Space>) -> Result<(String, Vec<u8>), String> {
    let colors = space.map_or(1, color::Space::components);
    // Flags, points and colour numbers, in the order of the data.
    let (mut flags, mut points, mut values) = (vec![], vec![], vec![]);
    let mut rest = numbers;
    while !rest.is_empty() {
        let mut take = |count: usize| -> Result<&[f64], String> {
            let part = rest.get(..count).ok_or("rangecheck: mesh data")?;
            rest = &rest[count..];
            Ok(part)
        };
        let flag = if kind == 5 { 0. } else { take(1)?[0] };
        let (corners, ends) = match (kind, flag == 0.) {
            (4 | 5, _) => (1, 1),
            (6, true) => (12, 4),
            (6, false) => (8, 2),
            (_, true) => (16, 4),
            _ => (12, 2),
        };
        if !(0. ..=3.).contains(&flag) {
            return Err("rangecheck: mesh flag".into());
        }
        flags.push((flag as u8, corners * 2, ends * colors));
        points.extend_from_slice(take(corners * 2)?);
        for color in take(ends * colors)?.chunks(colors) {
            values.extend(space.map_or_else(|| color.to_vec(), |space| space.normalized(color)));
        }
    }
    let range = |values: &mut dyn Iterator<Item = &f64>| {
        let (low, high) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |r, v| (r.0.min(*v), r.1.max(*v)));
        if low < high { (low, high) } else { (if low.is_finite() { low } else { 0. }, if low.is_finite() { low + 1. } else { 1. }) }
    };
    let (x, y) = (range(&mut points.iter().step_by(2)), range(&mut points.iter().skip(1).step_by(2)));
    let c = if space.is_some() { (0., 1.) } else { range(&mut values.iter()) };
    let mut data = Vec::new();
    let (mut points, mut values) = (points.iter().zip([x, y].into_iter().cycle()), values.iter());
    for (flag, corners, colors) in flags {
        if kind != 5 {
            data.push(flag);
        }
        for (v, r) in points.by_ref().take(corners) {
            data.extend((((v - r.0) / (r.1 - r.0) * u32::MAX as f64).round() as u32).to_be_bytes());
        }
        for v in values.by_ref().take(colors) {
            data.extend((((v - c.0) / (c.1 - c.0) * 65535.).round() as u16).to_be_bytes());
        }
    }
    let decode = [x, y].into_iter().chain(vec![c; colors]).map(|r| format!("{:.10} {:.10}", r.0, r.1)).collect::<Vec<_>>();
    let flag = if kind == 5 { "" } else { "/BitsPerFlag 8 " };
    Ok((format!("/BitsPerCoordinate 32 /BitsPerComponent 16 {flag}/Decode [{}] ", decode.join(" ")), data))
}
fn add(objects: &mut Vec<Object>, dictionary: String, data: Option<Vec<u8>>) -> String {
    let id = objects.len();
    objects.push(Object { dictionary, data });
    format!("@@{id}@@")
}
fn entries(dict: &BTreeMap<String, Value>, keys: &[&str], vm: &vm::Vm) -> Result<String, String> {
    let (mut out, mut room) = (String::new(), MAX_UNFOLDED);
    for key in keys {
        if let Some(value) = dict.get(*key) {
            out += &format!("/{key} {} ", pdf_depth(value, vm, 0, &mut room)?);
        }
    }
    Ok(out)
}
pub(super) fn function(value: &Value, objects: &mut Vec<Object>, vm: &vm::Vm) -> Result<String, String> {
    function_depth(value, objects, vm, 0, &mut { MAX_UNFOLDED })
}
fn function_depth(value: &Value, objects: &mut Vec<Object>, vm: &vm::Vm, depth: usize, room: &mut usize) -> Result<String, String> {
    if depth > MAX_SHADING_DEPTH {
        return Err("limitcheck: shading function recursion".into());
    }
    unfold(room, 128)?;
    vm.read(value)?;
    if let Value::Array(array) = value {
        return Ok(format!(
            "[{}]",
            array
                .borrow()
                .iter()
                .map(|v| function_depth(v, objects, vm, depth + 1, room))
                .collect::<Result<Vec<_>, _>>()?
                .join(" ")
        ));
    }
    let Value::Dict(dict) = value else {
        return Err("typecheck: shading Function".into());
    };
    let dict = dict.borrow();
    let kind = dict
        .get("FunctionType")
        .ok_or("undefined: FunctionType")?
        .number()? as i32;
    if !(0..=4).contains(&kind) || kind == 1 {
        return Err("rangecheck: FunctionType".into());
    }
    let mut body = entries(
        &dict,
        &[
            "FunctionType",
            "Domain",
            "Range",
            "Size",
            "BitsPerSample",
            "Order",
            "Encode",
            "Decode",
            "C0",
            "C1",
            "N",
            "Bounds",
        ],
        vm,
    )?;
    if let Some(children) = dict.get("Functions") {
        body += &format!("/Functions {} ", function_depth(children, objects, vm, depth + 1, room)?);
    }
    let data = if kind == 0 || kind == 4 {
        Some(source(
            dict.get("DataSource")
                .ok_or("undefined: function DataSource")?,
            vm,
        )?)
    } else {
        None
    };
    unfold(room, body.len() + data.as_ref().map_or(0, Vec::len))?;
    Ok(add(objects, body, data))
}
impl Shading {
    /// Bytes it holds, for the memory limit.
    pub(super) fn weight(&self) -> usize {
        self.objects
            .iter()
            .map(|o| 128 + o.dictionary.len() + o.data.as_ref().map_or(0, Vec::len))
            .sum()
    }
}
impl Interpreter {
    pub fn shading_resources(&self) -> Vec<Shading> {
        self.shadings.clone()
    }
    /// Keep an object for the resources of the page.
    pub(super) fn add_shading(&mut self, shading: Shading) {
        self.vm.allocated += shading.weight();
        self.shadings.push(shading);
    }
    pub(super) fn shade(&mut self) -> Result<(), String> {
        let Value::Dict(dict) = self.pop()? else {
            return Err("typecheck: shfill".into());
        };
        self.vm.read(&Value::Dict(dict.clone()))?;
        let (kind, mut body, color_space_value, function_value, data_source_value) = {
            let dict = dict.borrow();
            let kind = dict
                .get("ShadingType")
                .ok_or("undefined: ShadingType")?
                .number()? as i32;
            if !(1..=7).contains(&kind) {
                return Err("rangecheck: ShadingType".into());
            }
            // The numbers of a mesh in an array are written as a string below.
            let coded: &[&str] = match dict.get("DataSource") {
                Some(Value::Array(_) | Value::Proc(_)) if kind >= 4 => &[],
                _ => &["BitsPerCoordinate", "BitsPerComponent", "BitsPerFlag", "Decode"],
            };
            let keys = ["ShadingType", "BBox", "Background", "AntiAlias", "Coords", "Domain", "Matrix", "Extend", "VerticesPerRow"];
            let body = entries(&dict, &[&keys, coded].concat(), &self.vm)?;
            let color_space_value = dict
                .get("ColorSpace")
                .ok_or("undefined: shading ColorSpace")?
                .clone();
            let function_value = dict.get("Function").cloned();
            let data_source_value = if kind >= 4 {
                Some(
                    dict.get("DataSource")
                        .ok_or("undefined: mesh DataSource")?
                        .clone(),
                )
            } else {
                None
            };
            (
                kind,
                body,
                color_space_value,
                function_value,
                data_source_value,
            )
        };
        let mut objects = Vec::new();
        let space = self.color_space(&color_space_value)?;
        let space_pdf = self.color_pdf(&space, &mut objects)?;
        body += &format!("/ColorSpace {space_pdf} ");
        let single = function_value.is_some();
        if let Some(value) = function_value {
            let normalized = self.normalized_color_function(&value, &space, &mut objects)?;
            let reference = if let Some(reference) = normalized {
                reference
            } else {
                function(&value, &mut objects, &self.vm)?
            };
            body += &format!("/Function {} ", reference);
        } else if kind <= 3 {
            return Err("undefined: shading Function".into());
        }
        let data = if let Some(value @ (Value::Array(_) | Value::Proc(_))) = data_source_value {
            let (decode, data) = mesh(kind, &color::numbers(&value)?, (!single).then_some(&space))?;
            body += &decode;
            Some(data)
        } else if let Some(value) = data_source_value {
            Some(source(&value, &self.vm)?)
        } else {
            None
        };
        let root = objects.len();
        objects.push(Object {
            dictionary: body,
            data,
        });
        let name = format!("PSTshade{}", self.shadings.len());
        self.add_shading(Shading {
            name: name.clone(),
            objects,
            root,
        });
        self.output += "q\n";
        self.write_states();
        for (path, even) in &self.graphics.clips {
            self.output += &format_path(path, self.page.unit);
            self.output += if *even { "W* n\n" } else { "W n\n" };
        }
        let unit = self.page.unit;
        self.output += &format!(
            "{} cm\n/{name} sh\nQ\n",
            self.graphics
                .matrix
                .iter()
                .map(|v| format!("{:.10}", v * unit))
                .collect::<Vec<_>>()
                .join(" ")
        );
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn axial_real_function_objects() {
        let mut i = Interpreter::new();
        let output=i.special("pst: << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 40 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> /Extend [true true] >> shfill",0.,0.,|_|None).unwrap().unwrap();
        assert!(output.contains("/PSTshade0 sh"));
        let resources = i.shading_resources();
        assert_eq!(resources[0].objects.len(), 2);
        assert!(resources[0].objects[1]
            .dictionary
            .contains("/Function @@0@@"));
    }
    #[test]
    fn a_mesh_may_stand_in_an_array() {
        let draw = |shading: &str| {
            let mut i = Interpreter::new();
            i.special(&format!("pst: << {shading} >> shfill"), 0., 0., |_| None).map(|_| {
                let object = i.shadings[0].objects.last().unwrap().clone();
                (object.dictionary, object.data.unwrap())
            })
        };
        let (dictionary, data) = draw("/ShadingType 4 /ColorSpace /DeviceGray /DataSource [0 40 5 0 0 140 5 .5 1 40 55 1]").unwrap();
        assert!(dictionary.contains("/BitsPerFlag 8 /Decode [40.0000000000 140.0000000000 5.0000000000 55.0000000000 0.0000000000 1.0000000000]"), "{dictionary}");
        assert_eq!(data.len(), 3 * 11);
        assert_eq!(data[11..22], [0, 255, 255, 255, 255, 0, 0, 0, 0, 128, 0]);
        assert_eq!(data[22..], [1, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255]);
        // A row of a lattice has no flags; with a function the colour is one number.
        let function = "/Function << /FunctionType 2 /Domain [0 9] /C0 [1 0 0] /C1 [0 0 1] /N 1 >>";
        let (dictionary, data) = draw(&format!("/ShadingType 5 /VerticesPerRow 2 /ColorSpace /DeviceRGB /DataSource [0 0 3 9 0 9 0 9 3 9 9 9] {function}")).unwrap();
        assert!(dictionary.contains("/VerticesPerRow 2") && !dictionary.contains("BitsPerFlag") && dictionary.contains("3.0000000000 9.0000000000]"), "{dictionary}");
        assert_eq!(data.len(), 4 * 10);
        let patch = |points: usize, colors: usize| "1 ".repeat(points * 2) + &"0 ".repeat(colors);
        for (kind, first, next) in [(6, 12, 8), (7, 16, 12)] {
            let (_, data) = draw(&format!("/ShadingType {kind} /ColorSpace /DeviceGray /DataSource [0 {} 2 {}]", patch(first, 4), patch(next, 2))).unwrap();
            assert_eq!(data.len(), 2 + (first + next) * 8 + 6 * 2);
        }
        for data in ["0 1", "0 1 1", "7 1 1 0", "0 1 (a) 0"] {
            assert!(draw(&format!("/ShadingType 4 /ColorSpace /DeviceGray /DataSource [{data}]")).is_err(), "{data}");
        }
    }
    #[test]
    fn shfill_separation_tint_mutating_shading_dict_does_not_panic() {
        let mut i = Interpreter::new();
        let output = i.special(
            "ps: << /ShadingType 2 /ColorSpace [/Separation /Ink /DeviceGray { /x 1 def }] /Coords [0 0 10 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >> >> dup begin shfill end",
            0.,
            0.,
            |_| None,
        ).unwrap().unwrap();
        assert!(output.contains("/PSTshade0 sh"));
    }
    #[test]
    fn shfill_cyclic_matrix_and_function_return_limitcheck() {
        let mut i = Interpreter::new();
        let err = i.special(
            "pst: /a 1 array def a 0 a put << /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 10 0] /Matrix a /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >> >> shfill",
            0.,
            0.,
            |_| None,
        ).unwrap_err();
        assert!(err.contains("limitcheck"), "{err}");

        let mut i = Interpreter::new();
        let err = i.special(
            "pst: /f << /FunctionType 3 /Domain [0 1] /Bounds [] /Encode [0 1] >> def f /Functions [f] put << /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 10 0] /Function f >> shfill",
            0.,
            0.,
            |_| None,
        ).unwrap_err();
        assert!(err.contains("limitcheck"), "{err}");
    }
}
