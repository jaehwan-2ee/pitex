// Original Pitex PostScript/PDF shading bridge, from the Adobe PLRM and ISO 32000.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
#[derive(Clone)]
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
fn pdf(value: &Value, vm: &vm::Vm) -> Result<String, String> {
    pdf_depth(value, vm, 0)
}
fn pdf_depth(value: &Value, vm: &vm::Vm, depth: usize) -> Result<String, String> {
    if depth > MAX_SHADING_DEPTH {
        return Err("limitcheck: PDF shading recursion".into());
    }
    vm.read(value)?;
    Ok(match value {
        Value::Number(n) if n.is_finite() => { let mut text=format!("{n:.10}");while text.ends_with('0'){text.pop();}if text.ends_with('.'){text.pop();}if text=="-0"{text="0".into();}text },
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
                .map(|v| pdf_depth(v, vm, depth + 1))
                .collect::<Result<Vec<_>, _>>()?
                .join(" ")
        ),
        Value::Dict(dict) => format!(
            "<<{}>>",
            dict.borrow()
                .iter()
                .map(|(k, v)| Ok(format!(
                    "{} {}",
                    pdf_depth(&Value::Name(k.as_str().into()), vm, depth + 1)?,
                    pdf_depth(v, vm, depth + 1)?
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
fn add(objects: &mut Vec<Object>, dictionary: String, data: Option<Vec<u8>>) -> String {
    let id = objects.len();
    objects.push(Object { dictionary, data });
    format!("@@{id}@@")
}
fn entries(dict: &BTreeMap<String, Value>, keys: &[&str], vm: &vm::Vm) -> Result<String, String> {
    let mut out = String::new();
    for key in keys {
        if let Some(value) = dict.get(*key) {
            out += &format!("/{key} {} ", pdf(value, vm)?);
        }
    }
    Ok(out)
}
pub(super) fn function(value: &Value, objects: &mut Vec<Object>, vm: &vm::Vm) -> Result<String, String> {
    function_depth(value, objects, vm, 0)
}
fn function_depth(value: &Value, objects: &mut Vec<Object>, vm: &vm::Vm, depth: usize) -> Result<String, String> {
    if depth > MAX_SHADING_DEPTH {
        return Err("limitcheck: shading function recursion".into());
    }
    vm.read(value)?;
    if let Value::Array(array) = value {
        return Ok(format!(
            "[{}]",
            array
                .borrow()
                .iter()
                .map(|v| function_depth(v, objects, vm, depth + 1))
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
        body += &format!("/Functions {} ", function_depth(children, objects, vm, depth + 1)?);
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
            let body = entries(
                &dict,
                &[
                    "ShadingType",
                    "BBox",
                    "Background",
                    "AntiAlias",
                    "Coords",
                    "Domain",
                    "Matrix",
                    "Extend",
                    "BitsPerCoordinate",
                    "BitsPerComponent",
                    "BitsPerFlag",
                    "Decode",
                    "VerticesPerRow",
                ],
                &self.vm,
            )?;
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
        let data = if let Some(value) = data_source_value {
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
        if self.graphics.fill_alpha != 1. || self.graphics.stroke_alpha != 1. {
            let key = self
                .alphas
                .iter()
                .find(|(_, f, s)| {
                    *f == self.graphics.fill_alpha && *s == self.graphics.stroke_alpha
                })
                .map(|(n, _, _)| n.clone())
                .unwrap_or_else(|| {
                    let key = format!("PSTalpha{}", self.alphas.len());
                    self.alphas.push((
                        key.clone(),
                        self.graphics.fill_alpha,
                        self.graphics.stroke_alpha,
                    ));
                    key
                });
            self.output += &format!("/{key} gs\n");
        }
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
