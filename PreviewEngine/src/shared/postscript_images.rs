// Original Pitex PostScript image and stream operators, from the Adobe PLRM.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
#[path = "ccitt.rs"]
mod ccitt;
pub fn recognizes(op: &str) -> bool {
    matches!(
        op,
        "image"
            | "imagemask"
            | "colorimage"
            | "setcolor"
            | "currentcolor"
            | "setcolorspace"
            | "currentcolorspace"
            | "filter"
            | "currentfile"
            | "read"
            | "readstring"
            | "readhexstring"
            | "readline"
            | "closefile"
            | "bytesavailable"
            | "resetfile"
            | "fileposition"
            | "setfileposition"
    )
}
fn bytes(value: &Value) -> Result<Vec<u8>, String> {
    match value {
        Value::String(v) => {
            v.read()?;
            Ok(v.borrow().to_vec())
        }
        Value::File(v) => {
            let mut file = v.borrow_mut();
            let result = file.0[file.1..].to_vec();
            file.1 = file.0.len();
            Ok(result)
        }
        _ => Err("typecheck: image source".into()),
    }
}
/// Bytes a program may search for at every place of long data; more would take minutes.
pub(super) const MAX_PATTERN: usize = 1024;
pub(super) fn is_supported_filter(name: &str) -> bool {
    matches!(
        name,
        "ASCIIHexDecode"
            | "ASCII85Decode"
            | "RunLengthDecode"
            | "FlateDecode"
            | "CCITTFaxDecode"
            | "DCTDecode"
            | "LZWDecode"
            | "SubFileDecode"
            | "ReusableStreamDecode"
    )
}
pub(super) fn decode(input: &[u8], name: &str) -> Result<(Vec<u8>, usize), String> {
    decode_parameters(input, name, &Entries::default())
}
/// The number of components of a JPEG and the colour transform that Adobe's marker names.
fn jpeg_components(data: &[u8]) -> (u8, Option<u8>) {
    let (mut components, mut transform, mut at) = (0, None, 2);
    while let Some(&[mark, kind, high, low]) = data.get(at..at + 4) {
        if mark != 0xFF || kind == 0xFF {
            at += 1;
            continue;
        }
        let body = &data[at + 4..];
        match kind {
            0xC4 | 0xC8 | 0xCC => {}
            0xC0..=0xCF => components = body.get(5).copied().unwrap_or(0),
            0xEE if body.starts_with(b"Adobe") => transform = body.get(11).copied(),
            0xDA => break,
            _ => {}
        }
        at += 2 + usize::from(u16::from_be_bytes([high, low]));
    }
    (components, transform)
}
fn decode_parameters(
    input: &[u8],
    name: &str,
    parameters: &Entries,
) -> Result<(Vec<u8>, usize), String> {
    let error = || format!("ioerror: {name}");
    match name {
        "ASCIIHexDecode" => {
            let mut digits = Vec::new();
            let mut consumed = input.len();
            for (i, b) in input.iter().enumerate() {
                if *b == b'>' {
                    consumed = i + 1;
                    break;
                }
                if b.is_ascii_whitespace() || *b == 0 {
                    continue;
                }
                digits.push((*b as char).to_digit(16).ok_or_else(error)? as u8);
            }
            if digits.len() % 2 != 0 {
                digits.push(0);
            }
            Ok((
                digits.chunks(2).map(|p| p[0] * 16 + p[1]).collect(),
                consumed,
            ))
        }
        "ASCII85Decode" => {
            let mut out = Vec::new();
            let mut group = Vec::new();
            let mut i = 0;
            while i < input.len() {
                let b = input[i];
                i += 1;
                if b.is_ascii_whitespace() || b == 0 {
                    continue;
                }
                if b == b'~' {
                    i += input[i..].iter().take_while(|b| b.is_ascii_whitespace()).count();
                    i += usize::from(input.get(i) == Some(&b'>'));
                    break;
                }
                if b == b'z' && group.is_empty() {
                    out.extend([0; 4]);
                    continue;
                }
                if !(b'!'..=b'u').contains(&b) {
                    return Err(error());
                }
                group.push((b - b'!') as u64);
                if group.len() == 5 {
                    let value = group.iter().fold(0u64, |a, b| a * 85 + b);
                    if value > u32::MAX as u64 {
                        return Err(error());
                    }
                    out.extend((value as u32).to_be_bytes());
                    group.clear();
                }
            }
            if group.len() == 1 {
                return Err(error());
            }
            if !group.is_empty() {
                let count = group.len() - 1;
                group.resize(5, 84);
                let value = group.iter().fold(0u64, |a, b| a * 85 + b);
                if value > u32::MAX as u64 {
                    return Err(error());
                }
                out.extend_from_slice(&(value as u32).to_be_bytes()[..count]);
            }
            Ok((out, i))
        }
        "RunLengthDecode" => {
            let mut out = Vec::new();
            let mut i = 0;
            while i < input.len() {
                let n = input[i];
                i += 1;
                if n == 128 {
                    break;
                }
                if n < 128 {
                    let count = (n as usize + 1).min(input.len() - i);
                    out.extend_from_slice(&input[i..i + count]);
                    i += count;
                } else if let Some(byte) = input.get(i) {
                    out.extend(std::iter::repeat(*byte).take(257 - n as usize));
                    i += 1;
                }
                if out.len() > 128 * 1024 * 1024 {
                    return Err("limitcheck: decoded stream".into());
                }
            }
            Ok((out, i))
        }
        "FlateDecode" => {
            unsafe extern "C" {
                fn uncompress2(
                    dest: *mut u8,
                    len: *mut libc::c_ulong,
                    source: *const u8,
                    source_len: *mut libc::c_ulong,
                ) -> i32;
            }
            let mut size = (input.len() * 4).max(1024);
            while size <= 128 * 1024 * 1024 {
                let mut out = vec![0; size];
                let mut count = size as libc::c_ulong;
                let mut used = input.len() as libc::c_ulong;
                let result =
                    unsafe { uncompress2(out.as_mut_ptr(), &mut count, input.as_ptr(), &mut used) };
                // Data that end early have given something and are used up.
                if result == 0 || result == -3 && count > 0 && used as usize == input.len() {
                    out.truncate(count as usize);
                    return Ok((out, used as usize));
                }
                if result != -5 {
                    return Err(error());
                }
                size *= 2;
            }
            Err("limitcheck: decoded stream".into())
        }
        "CCITTFaxDecode" => ccitt::decode(input, parameters),
        "DCTDecode" => {
            let prefix = input.iter().take_while(|b| b.is_ascii_whitespace()).count();
            let mut cursor = std::io::Cursor::new(&input[prefix..]);
            let (components, adobe) = jpeg_components(&input[prefix..]);
            // The marker goes before the parameter, and both before the usual coding.
            let transformed = match (adobe, parameters.get("ColorTransform").and_then(|v| v.number().ok())) {
                (Some(transform), _) => transform != 0,
                (None, Some(transform)) => transform != 0.,
                (None, None) => components == 3,
            };
            let mut result = {
                use {jpeg_decoder::ColorTransform::*, std::io::Read};
                // Behind data that end early the rest of the picture is empty.
                let mut decoder = jpeg_decoder::Decoder::new((&mut cursor).chain(&b"\xFF\xD9"[..]));
                decoder.set_max_decoding_buffer_size(128 * 1024 * 1024);
                decoder.set_color_transform(match (components, transformed) {
                    (1, _) => Grayscale,
                    (3, true) => YCbCr,
                    (3, false) => RGB,
                    (4, true) => YCCK,
                    (4, false) => CMYK,
                    _ => return Err(error()),
                });
                decoder
                    .decode()
                    .map_err(|e| format!("ioerror: DCTDecode {e}"))?
            };
            // The decoder gives the four inks inverted.
            if components == 4 {
                result.iter_mut().for_each(|v| *v = !*v);
            }
            Ok((result, prefix + cursor.position() as usize))
        }
        "LZWDecode" => {
            let mut dictionary = (0u16..256).map(|v| vec![v as u8]).collect::<Vec<_>>();
            dictionary.extend([vec![], vec![]]);
            let (mut width, mut bit, mut previous, mut out) =
                (9usize, 0usize, None::<Vec<u8>>, Vec::new());
            loop {
                if bit + width > input.len() * 8 {
                    break;
                }
                let mut code = 0usize;
                for _ in 0..width {
                    code = (code << 1) | ((input[bit / 8] >> (7 - bit % 8)) & 1) as usize;
                    bit += 1;
                }
                if code == 256 {
                    dictionary.truncate(258);
                    width = 9;
                    previous = None;
                    continue;
                }
                if code == 257 {
                    break;
                }
                let entry = if code < dictionary.len() {
                    dictionary[code].clone()
                } else if code == dictionary.len() {
                    let mut value = previous.clone().ok_or_else(error)?;
                    value.push(value[0]);
                    value
                } else {
                    return Err(error());
                };
                if entry.is_empty() {
                    return Err(error());
                }
                out.extend(&entry);
                if let Some(mut value) = previous {
                    if dictionary.len() < 4096 {
                        value.push(entry[0]);
                        dictionary.push(value);
                        if width < 12
                            && dictionary.len()
                                + parameters
                                    .get("EarlyChange")
                                    .and_then(|v| v.number().ok())
                                    .unwrap_or(1.)
                                    .clamp(0., 1.) as usize
                                == (1 << width)
                        {
                            width += 1;
                        }
                    }
                }
                previous = Some(entry);
                if out.len() > 128 * 1024 * 1024 {
                    return Err("limitcheck: decoded stream".into());
                }
            }
            Ok((out, (bit + 7) / 8))
        }
        "SubFileDecode" => {
            let mut count = parameters.get("EODCount").map_or(Ok(0.), Value::number)? as usize;
            let end = match parameters.get("EODString") {
                Some(Value::String(s)) => s.borrow().to_vec(),
                _ => vec![],
            };
            if end.is_empty() {
                // Without a string the count is in bytes, and 0 means all of them.
                let length = if count == 0 { input.len() } else { count.min(input.len()) };
                return Ok((input[..length].to_vec(), length));
            }
            if end.len() > MAX_PATTERN {
                return Err("limitcheck: SubFileDecode".into());
            }
            // The string that ends the data is passed on when a count is given.
            let pass = count > 0;
            let mut at = 0;
            while let Some(found) = input[at..].windows(end.len()).position(|w| w == end) {
                let (start, behind) = (at + found, at + found + end.len());
                count = count.saturating_sub(1);
                if count == 0 {
                    return Ok((input[..if pass { behind } else { start }].to_vec(), behind));
                }
                at = behind;
            }
            Ok((input.to_vec(), input.len()))
        }
        _ => Err(format!("undefined: filter {name}")),
    }
}
fn undo_predictor(
    mut bytes: Vec<u8>,
    parameters: &Entries,
) -> Result<Vec<u8>, String> {
    let number = |key: &str, default: usize| {
        parameters
            .get(key)
            .and_then(|v| v.number().ok())
            .map(|v| v as usize)
            .unwrap_or(default)
    };
    let predictor = number("Predictor", 1);
    if predictor == 1 {
        return Ok(bytes);
    }
    let colors = number("Colors", 1);
    let bits = number("BitsPerComponent", 8);
    let columns = number("Columns", 1);
    if colors == 0 || columns == 0 || !matches!(bits, 1 | 2 | 4 | 8 | 16) {
        return Err("rangecheck: filter predictor".into());
    }
    let samples = columns
        .checked_mul(colors)
        .ok_or("limitcheck: filter predictor")?;
    let row = samples
        .checked_mul(bits)
        .ok_or("limitcheck: filter predictor")?
        .div_ceil(8);
    if predictor == 2 {
        if bytes.len() % row != 0 {
            return Err("ioerror: short predictor row".into());
        }
        for line in bytes.chunks_mut(row) {
            for sample in colors..samples {
                let mut left = 0u32;
                let mut current = 0u32;
                for bit in 0..bits {
                    let a = (sample - colors) * bits + bit;
                    let b = sample * bits + bit;
                    left = (left << 1) | ((line[a / 8] >> (7 - a % 8)) & 1) as u32;
                    current = (current << 1) | ((line[b / 8] >> (7 - b % 8)) & 1) as u32;
                }
                let value = (left + current) & ((1u32 << bits) - 1);
                for bit in 0..bits {
                    let at = sample * bits + bit;
                    let mask = 1u8 << (7 - at % 8);
                    line[at / 8] = (line[at / 8] & !mask)
                        | ((((value >> (bits - 1 - bit)) & 1) as u8) << (7 - at % 8));
                }
            }
        }
        return Ok(bytes);
    }
    let stride = row.checked_add(1).ok_or("limitcheck: filter predictor")?;
    if !(10..=15).contains(&predictor) || bytes.len() % stride != 0 {
        return Err("rangecheck: PNG predictor".into());
    }
    if bytes.is_empty() {
        return Ok(bytes);
    }
    let bpp = (colors * bits).div_ceil(8);
    let mut previous = vec![0u8; row];
    let mut out = Vec::new();
    for line in bytes.chunks(stride) {
        let filter = line[0];
        let mut decoded = line[1..].to_vec();
        for i in 0..row {
            let a = if i >= bpp { decoded[i - bpp] } else { 0 };
            let b = previous[i];
            let c = if i >= bpp { previous[i - bpp] } else { 0 };
            let predicted = match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((a as u16 + b as u16) / 2) as u8,
                4 => {
                    let p = a as i32 + b as i32 - c as i32;
                    let (pa, pb, pc) = (
                        (p - a as i32).abs(),
                        (p - b as i32).abs(),
                        (p - c as i32).abs(),
                    );
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                _ => return Err("rangecheck: PNG predictor filter".into()),
            };
            decoded[i] = decoded[i].wrapping_add(predicted);
        }
        out.extend(&decoded);
        previous = decoded;
    }
    Ok(out)
}

struct SourceBuffer {
    value: Value,
    pending: Vec<u8>,
    initialized: bool,
}
/// What a filter makes of the rest of its source, which goes on behind the data.
fn filtered(source: &Value, name: &str, parameters: &Entries) -> Result<Vec<u8>, String> {
    let (data, used) = match source {
        // The rest of a file can be long: it is read in place.
        Value::File(file) => {
            let file = file.borrow();
            decode_parameters(&file.0[file.1..], name, parameters)?
        }
        Value::String(string) => decode_parameters(&string.borrow(), name, parameters)?,
        _ => return Err("typecheck: filter source".into()),
    };
    let data = undo_predictor(data, parameters)?;
    if let Value::File(file) = source {
        file.borrow_mut().1 += used;
    }
    Ok(data)
}
pub(super) fn sample(data: &[u8], bit: usize, bits: usize) -> u32 {
    if bits == 8 && bit % 8 == 0 {
        return data[bit / 8].into();
    }
    (0..bits).fold(0, |value, i| {
        (value << 1) | ((data[(bit + i) / 8] >> (7 - (bit + i) % 8)) & 1) as u32
    })
}
fn store_sample(data: &mut [u8], bit: usize, bits: usize, value: u32) {
    if bits == 8 && bit % 8 == 0 {
        data[bit / 8] = value as u8;
        return;
    }
    for i in 0..bits {
        data[(bit + i) / 8] |= (((value >> (bits - 1 - i)) & 1) as u8) << (7 - (bit + i) % 8);
    }
}
fn dimensions(
    width: usize,
    height: usize,
    bits: usize,
    components: usize,
) -> Result<(usize, usize), String> {
    if width == 0
        || height == 0
        || width > 65535
        || height > 65535
        || !matches!(bits, 1 | 2 | 4 | 8 | 12 | 16)
        || components == 0
        || components > 32
    {
        return Err("rangecheck: image dimensions".into());
    }
    let row = width
        .checked_mul(components * bits)
        .map(|n| (n + 7) / 8)
        .ok_or("limitcheck: image")?;
    let length = row
        .checked_mul(height)
        .filter(|n| *n <= 128 * 1024 * 1024)
        .ok_or("limitcheck: image")?;
    Ok((row, length))
}
fn normalize_12(
    data: Vec<u8>,
    width: usize,
    height: usize,
    components: usize,
    bits: usize,
) -> (Vec<u8>, usize) {
    if bits != 12 {
        return (data, bits);
    }
    let row = (width * components * 12 + 7) / 8;
    let mut out = Vec::with_capacity(width * height * components * 2);
    for y in 0..height {
        for x in 0..width * components {
            let value = sample(&data, y * row * 8 + x * 12, 12);
            out.extend((((value * 65535 + 2047) / 4095) as u16).to_be_bytes());
        }
    }
    (out, 16)
}
#[derive(Clone)]
struct Image {
    width: usize,
    height: usize,
    bits: usize,
    matrix: [f64; 6],
    sources: Vec<Value>,
    decode: Option<Vec<f64>>,
    interpolate: bool,
}
impl Interpreter {
    /// The next bytes of a source; fewer when its data end. A source without any data is an error.
    fn image_row(&mut self, source: &mut SourceBuffer, length: usize) -> Result<Vec<u8>, String> {
        let row = self.source_bytes(source, length)?;
        if row.is_empty() && !source.initialized {
            return Err("ioerror: image source without data".into());
        }
        source.initialized = true;
        Ok(row)
    }
    fn source_bytes(&mut self, source: &mut SourceBuffer, length: usize) -> Result<Vec<u8>, String> {
        if let Value::File(file) = &source.value {
            self.vm.read(&source.value)?;
            self.materialize_file(file)?;
            let mut file = file.borrow_mut();
            let end = file.1.saturating_add(length).min(file.0.len());
            let result = file.0[file.1..end].to_vec();
            file.1 = end;
            return Ok(result);
        }
        while source.pending.len() < length {
            if let Value::String(data) = &source.value {
                // A string that is too short begins again.
                data.read()?;
                if data.borrow().is_empty() {
                    break;
                }
                source.pending.extend(data.borrow().iter());
                continue;
            }
            self.execute(source.value.clone())?;
            let value = self.pop()?;
            let Value::String(data) = value else {
                return Err("typecheck: image procedure source".into());
            };
            data.read()?;
            if data.borrow().is_empty() {
                break;
            }
            source.pending.extend(data.borrow().iter());
        }
        Ok(source.pending.drain(..length.min(source.pending.len())).collect())
    }
    /// The samples. When the data end early, the image keeps the rows that are complete.
    fn image_samples(&mut self, image: &mut Image, components: usize) -> Result<Vec<u8>, String> {
        let (row, length) = dimensions(image.width, image.height, image.bits, components)?;
        if image.sources.len() != 1 && image.sources.len() != components {
            return Err("rangecheck: image sources".into());
        }
        let mut sources = image
            .sources
            .iter()
            .cloned()
            .map(|value| SourceBuffer {
                value,
                pending: vec![],
                initialized: false,
            })
            .collect::<Vec<_>>();
        let mut result = vec![0; length];
        let part = if sources.len() == 1 { row } else { (image.width * image.bits + 7) / 8 };
        for y in 0..image.height {
            self.check_time()?;
            let mut planes = Vec::new();
            for source in &mut sources {
                planes.push(self.image_row(source, part)?);
            }
            if planes.iter().any(|plane| plane.len() < part) {
                image.height = y;
                result.truncate(y * row);
                break;
            }
            if let [bytes] = &planes[..] {
                result[y * row..(y + 1) * row].copy_from_slice(bytes);
                continue;
            }
            for (c, plane) in planes.iter().enumerate() {
                for x in 0..image.width {
                    store_sample(
                        &mut result,
                        y * row * 8 + (x * components + c) * image.bits,
                        image.bits,
                        sample(plane, x * image.bits, image.bits),
                    );
                }
            }
        }
        Ok(result)
    }
    fn image_dictionary(&self, value: &Value, mask: bool) -> Result<Image, String> {
        let Value::Dict(dict) = value else {
            return Err("typecheck: image dictionary".into());
        };
        self.vm.read(value)?;
        let dict = dict.borrow();
        let get = |key: &str| {
            dict.get(key)
                .ok_or_else(|| format!("undefined: Image {key}"))
        };
        let sources = match dict.get("DataSource").unwrap_or(&Value::Null) {
            Value::Array(a) => {
                a.read()?;
                a.borrow().to_vec()
            }
            value => vec![value.clone()],
        };
        let decode = dict.get("Decode").map(color::numbers).transpose()?;
        Ok(Image {
            width: get("Width")?.number()? as usize,
            height: get("Height")?.number()? as usize,
            bits: if mask {
                1
            } else {
                get("BitsPerComponent")?.number()? as usize
            },
            matrix: Self::matrix_value(get("ImageMatrix")?)?,
            sources,
            decode,
            interpolate: dict
                .get("Interpolate")
                .map(Value::boolean)
                .transpose()?
                .unwrap_or(false),
        })
    }
    pub(super) fn image_begin(&mut self, placement: [f64; 6]) {
        self.output += "q\n";
        for (path, even) in &self.graphics.clips {
            self.output += &format_path(path, UNIT);
            self.output += if *even { "W* n\n" } else { "W n\n" };
        }
        self.write_states();
        self.output += &format!(
            "{}\n{} cm\n",
            self.graphics.color,
            placement
                .iter()
                .map(|v| format!("{:.6}", v * UNIT))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    fn image_placement(&self, image: &Image) -> Result<[f64; 6], String> {
        Ok(multiply(
            self.graphics.matrix,
            multiply(
                inverse(image.matrix)?,
                [
                    image.width as f64,
                    0.,
                    0.,
                    -(image.height as f64),
                    0.,
                    image.height as f64,
                ],
            ),
        ))
    }
    pub(super) fn materialize_file(&mut self, file: &File) -> Result<(), String> {
        let key = Rc::as_ptr(&file.data) as usize;
        let Some(mut pending) = self.pending_filters.remove(&key) else {
            return Ok(());
        };
        if !pending.target.ptr_eq(&Rc::downgrade(&file.data)) {
            return Ok(());
        }
        if let Value::File(src_file) = &pending.source {
            self.nested(|s| s.materialize_file(src_file))?;
        }
        if let Value::Proc(_) = pending.source {
            pending.source = self.procedure_data(pending.source)?;
        }
        self.check_time()?;
        let data = filtered(&pending.source, &pending.name, &pending.parameters)?;
        *file.borrow_mut() = (data, 0);
        Ok(())
    }
    /// All that a procedure gives as a data source, up to its first empty string.
    fn procedure_data(&mut self, procedure: Value) -> Result<Value, String> {
        let mut data = Vec::new();
        loop {
            self.execute(procedure.clone())?;
            let part = bytes(&self.pop()?)?;
            if part.is_empty() {
                return Ok(Value::String(data.into()));
            }
            data.extend(part);
            if data.len() > 128 * 1024 * 1024 {
                return self.fatal("data source");
            }
        }
    }
    /// Read all of the source now, through the filters of the dictionary, into a file of its own.
    fn reusable_stream(&mut self, mut source: Value, parameters: &Entries) -> Result<(), String> {
        let list = |key: &str| match parameters.get(key) {
            Some(Value::Array(a)) => a.borrow().to_vec(),
            Some(value) => vec![value.clone()],
            None => vec![],
        };
        let settings = list("DecodeParms");
        for (i, filter) in list("Filter").into_iter().enumerate() {
            self.stack.push(source);
            self.stack.extend(settings.get(i).filter(|v| matches!(v, Value::Dict(_))).cloned());
            self.stack.push(filter);
            self.operator("filter")?;
            source = self.pop()?;
        }
        if let Value::File(file) = &source {
            self.materialize_file(file)?;
        }
        if let Value::Proc(_) = source {
            source = self.procedure_data(source)?;
        }
        let data = bytes(&source)?;
        self.stack.push(Value::File(Rc::new(RefCell::new((data, 0))).into()));
        Ok(())
    }
    fn emit_image(
        &mut self,
        width: usize,
        height: usize,
        bits: usize,
        matrix: [f64; 6],
        sources: Vec<Value>,
        components: usize,
        mask: Option<bool>,
        decode_values: Option<Vec<f64>>,
        interpolate: bool,
        selected_space: bool,
    ) -> Result<(), String> {
        let mut image = Image {
            width,
            height,
            bits,
            matrix,
            sources,
            decode: decode_values.clone(),
            interpolate,
        };
        let data = self.image_samples(&mut image, components)?;
        let height = image.height;
        if height == 0 {
            return Ok(());
        }
        let (data, bits) = normalize_12(data, width, height, components, bits);
        let placement = self.image_placement(&image)?;
        if mask.is_some() && self.graphics.color.is_empty() {
            self.page.patterns = true;
            return Ok(());
        }
        // All that can fail comes before the first output: an error must not leave half an image.
        let colors = if let Some(polarity) = mask {
            format!("/IM true /D [{}] ", if polarity { "1 0" } else { "0 1" })
        } else {
            let space = if selected_space {
                self.graphics.color_space.clone()
            } else {
                match components {
                    1 => color::Space::Gray,
                    3 => color::Space::Rgb,
                    _ => color::Space::Cmyk,
                }
            };
            let resource = self.color_resource(&space)?;
            let decoded = space.decode(decode_values, image.bits)?;
            format!(
                "/CS {resource} /D [{}] ",
                decoded
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        };
        self.image_begin(placement);
        self.output += &format!("BI /W {width} /H {height} /BPC {bits} /F /ASCIIHexDecode {colors}");
        if interpolate {
            self.output += "/I true ";
        }
        self.output += "ID\n";
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        self.output.reserve(data.len() * 2 + 8);
        for byte in data {
            self.output.push(HEX[byte as usize >> 4] as char);
            self.output.push(HEX[byte as usize & 15] as char);
        }
        self.output += ">\nEI\nQ\n";
        Ok(())
    }
    fn named_image(
        &mut self,
        image: &Image,
        data: Vec<u8>,
        mask: Option<(Image, Vec<u8>)>,
        keys: Option<Vec<f64>>,
    ) -> Result<(), String> {
        let components = self.graphics.image_components;
        let (data, bits) = normalize_12(data, image.width, image.height, components, image.bits);
        let space = self.graphics.color_space.clone();
        let mut objects = Vec::new();
        let color = self.color_pdf(&space, &mut objects)?;
        let mut mask_entry = String::new();
        if let Some((mask, bytes)) = mask {
            let id = objects.len();
            let decode = mask.decode.unwrap_or(vec![0., 1.]);
            if decode.len() != 2 {
                return Err("rangecheck: mask Decode".into());
            }
            objects.push(shading::Object{dictionary:format!("/Type /XObject /Subtype /Image /Width {} /Height {} /ImageMask true /BitsPerComponent 1 /Decode [{} {}] /Interpolate {}",mask.width,mask.height,decode[0],decode[1],mask.interpolate),data:Some(bytes)});
            mask_entry = format!("/Mask @@{id}@@");
        }
        if let Some(mut values) = keys {
            if values.len() == components {
                values = values.iter().flat_map(|v| [*v, *v]).collect();
            }
            if values.len() != components * 2 || values.chunks(2).any(|v| v[0] > v[1]) {
                return Err("rangecheck: MaskColor".into());
            }
            if image.bits == 12 {
                for v in &mut values {
                    *v = (*v * 65535. / 4095.).round();
                }
            }
            mask_entry = format!(
                "/Mask [{}]",
                values
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        let decode = space.decode(image.decode.clone(), image.bits)?;
        let root = objects.len();
        objects.push(shading::Object{dictionary:format!("/Type /XObject /Subtype /Image /Width {} /Height {} /BitsPerComponent {bits} /ColorSpace {color} /Decode [{}] /Interpolate {} {mask_entry}",image.width,image.height,decode.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "),image.interpolate),data:Some(data)});
        let name = format!("PSTimage{}", self.shadings.len());
        self.add_shading(shading::Shading {
            name: name.clone(),
            objects,
            root,
        });
        let placement = self.image_placement(image)?;
        self.image_begin(placement);
        self.output += &format!("/{name} Do\nQ\n");
        Ok(())
    }
    fn masked_image(&mut self, dict: &Entries) -> Result<(), String> {
        let get = |key: &str| {
            dict.get(key)
                .ok_or_else(|| format!("undefined: Image {key}"))
        };
        let kind = get("ImageType")?.number()? as i32;
        if kind == 4 {
            let mut image =
                self.image_dictionary(&Value::Dict(Rc::new(RefCell::new(dict.clone()))), false)?;
            let data = self.image_samples(&mut image, self.graphics.image_components)?;
            let keys = color::numbers(get("MaskColor")?)?;
            if image.height == 0 {
                return Ok(());
            }
            return self.named_image(&image, data, None, Some(keys));
        }
        let mut image = self.image_dictionary(get("DataDict")?, false)?;
        let mut mask = self.image_dictionary(get("MaskDict")?, false)?;
        let interleave = get("InterleaveType")?.number()? as i32;
        let components = self.graphics.image_components;
        let (color_row, color_length) =
            dimensions(image.width, image.height, image.bits, components)?;
        let (mask_row, mask_length) = dimensions(mask.width, mask.height, 1, 1)?;
        let image_matrix = multiply(
            inverse(image.matrix)?,
            [image.width as f64, 0., 0., image.height as f64, 0., 0.],
        );
        let mask_matrix = multiply(
            inverse(mask.matrix)?,
            [mask.width as f64, 0., 0., mask.height as f64, 0., 0.],
        );
        if image_matrix
            .iter()
            .zip(mask_matrix)
            .any(|(a, b)| (a - b).abs() > 0.000001)
        {
            return Err("typecheck: mask placement does not align with image".into());
        }
        let (mut color, mut masked) = (vec![0; color_length], vec![0; mask_length]);
        // The rows of the image and of the mask that are complete.
        let (mut rows, mut mask_rows) = (image.height, mask.height);
        match interleave {
            1 => {
                if image.sources.len() != 1
                    || image.width != mask.width
                    || image.height != mask.height
                    || image.bits != mask.bits
                {
                    return Err("typecheck: sample-interleaved mask".into());
                }
                let (row, length) =
                    dimensions(image.width, image.height, image.bits, components + 1)?;
                let mut source = SourceBuffer {
                    value: image.sources[0].clone(),
                    pending: vec![],
                    initialized: false,
                };
                let data = self.image_row(&mut source, length)?;
                rows = data.len() / row;
                mask_rows = rows;
                for y in 0..rows {
                    for x in 0..image.width {
                        let bit = y * row * 8 + x * (components + 1) * image.bits;
                        let value = sample(&data, bit, image.bits);
                        store_sample(&mut masked, y * mask_row * 8 + x, 1, u32::from(value != 0));
                        for c in 0..components {
                            store_sample(
                                &mut color,
                                y * color_row * 8 + (x * components + c) * image.bits,
                                image.bits,
                                sample(&data, bit + (c + 1) * image.bits, image.bits),
                            );
                        }
                    }
                }
            }
            2 => {
                if image.sources.len() != 1
                    || mask.bits != 1
                    || (image.height % mask.height != 0 && mask.height % image.height != 0)
                {
                    return Err("typecheck: row-interleaved mask".into());
                }
                let mut source = SourceBuffer {
                    value: image.sources[0].clone(),
                    pending: vec![],
                    initialized: false,
                };
                let blocks = image.height.min(mask.height);
                let (mask_part, part) = (mask_length / blocks, color_length / blocks);
                for block in 0..blocks {
                    let bytes = self.image_row(&mut source, mask_part + part)?;
                    if bytes.len() < mask_part + part {
                        rows = image.height / blocks * block;
                        mask_rows = mask.height / blocks * block;
                        break;
                    }
                    let (mask, image) = bytes.split_at(mask_part);
                    masked[block * mask_part..(block + 1) * mask_part].copy_from_slice(mask);
                    color[block * part..(block + 1) * part].copy_from_slice(image);
                }
            }
            3 => {
                if mask.bits != 1 || mask.sources.len() != 1 {
                    return Err("typecheck: separate mask".into());
                }
                let (height, mask_height) = (image.height, mask.height);
                let data = self.image_samples(&mut mask, 1)?;
                masked[..data.len()].copy_from_slice(&data);
                let data = self.image_samples(&mut image, components)?;
                color[..data.len()].copy_from_slice(&data);
                rows = std::mem::replace(&mut image.height, height);
                mask_rows = std::mem::replace(&mut mask.height, mask_height);
            }
            _ => return Err("rangecheck: InterleaveType".into()),
        }
        // Where data are missing, the mask hides the image.
        let shown = mask_rows.min(rows * mask.height / image.height);
        let hidden = if mask.decode.as_ref().is_some_and(|d| d.first() == Some(&1.)) { 0 } else { 0xFF };
        masked[shown * mask_row..].fill(hidden);
        mask.bits = 1;
        self.named_image(&image, color, Some((mask, masked)), None)
    }
    pub(super) fn image_operator(&mut self, op: &str) -> Result<(), String> {
        match op {
            "setcolor" => {
                if matches!(self.stack.last(), Some(Value::Dict(_))) {
                    self.operator("setpattern")?;
                } else {
                    let values = self.nums(self.graphics.image_components)?;
                    self.set_selected_color(values)?;
                }
            }
            "currentcolor" => {
                for value in self.graphics.color_values.clone() {
                    self.pushnum(value)?;
                }
            }
            "currentfile" => self.stack.push(Value::File(
                self.current_file
                    .clone()
                    .ok_or("invalidaccess: no current file")?,
            )),
            "setcolorspace" => {
                let value = self.pop()?;
                let pattern_base = match &value {
                    Value::Name(n) | Value::Word(n) if n == "Pattern" => Some(None),
                    Value::Array(a) => {
                        a.read()?;
                        let items = a.borrow();
                        if items.first().and_then(|v| v.name().ok()).as_deref() == Some("Pattern") {
                            Some(items.get(1).cloned())
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(base) = pattern_base {
                    if let Some(base) = base {
                        self.select_space(base)?;
                    }
                    self.graphics.color_definition = value;
                } else {
                    self.select_space(value)?;
                }
            }
            "currentcolorspace" => {
                let value = match &self.graphics.color_definition {
                    Value::Array(a) => Value::Array(a.clone()),
                    other => Value::Array(vec![other.clone()].into()),
                };
                self.stack.push(value);
            }
            "filter" => {
                let name = self.pop()?.name()?;
                let mut parameters = if matches!(self.stack.last(), Some(Value::Dict(_))) {
                    let Value::Dict(dict) = self.pop()? else {
                        unreachable!()
                    };
                    self.vm.read(&Value::Dict(dict.clone()))?;
                    let value = dict.borrow().clone();
                    value
                } else {
                    Entries::default()
                };
                if name == "SubFileDecode" && !parameters.contains_key("EODCount") {
                    let end = self.pop()?;
                    parameters.insert("EODCount".into(), self.pop()?);
                    parameters.insert("EODString".into(), end);
                }
                let source = self.pop()?;
                self.vm.read(&source)?;
                if !is_supported_filter(&name) {
                    return Err(format!("undefined: filter {name}"));
                }
                self.check_time()?;
                if name == "ReusableStreamDecode" {
                    // Its own filters may be of this kind, too.
                    return self.nested(|s| s.reusable_stream(source, &parameters));
                }
                let defer = match &source {
                    Value::File(src) => {
                        self.current_file
                            .as_ref()
                            .is_some_and(|cur| Rc::ptr_eq(&cur.data, &src.data))
                            || self
                                .pending_filters
                                .contains_key(&(Rc::as_ptr(&src.data) as usize))
                    }
                    // It may find what it reads on the stack when the data are wanted.
                    Value::Proc(_) => true,
                    _ => false,
                };
                if defer {
                    let file: File = Rc::new(RefCell::new((Vec::new(), 0))).into();
                    let key = Rc::as_ptr(&file.data) as usize;
                    self.pending_filters.insert(
                        key,
                        PendingFilter {
                            target: Rc::downgrade(&file.data),
                            source,
                            name,
                            parameters,
                        },
                    );
                    self.stack.push(Value::File(file));
                } else {
                    let data = filtered(&source, &name, &parameters)?;
                    self.stack
                        .push(Value::File(Rc::new(RefCell::new((data, 0))).into()));
                }
            }
            "read" => {
                let Value::File(file) = self.pop()? else {
                    return Err("typecheck: read".into());
                };
                self.vm.read(&Value::File(file.clone()))?;
                self.materialize_file(&file)?;
                let mut file = file.borrow_mut();
                let value = file.0.get(file.1).copied();
                if let Some(value) = value {
                    file.1 += 1;
                    self.stack.push(Value::Number(value as f64));
                }
                self.stack.push(Value::Bool(value.is_some()));
            }
            "readstring" | "readhexstring" => {
                let Value::String(target) = self.pop()? else {
                    return Err("typecheck: readstring".into());
                };
                let Value::File(file) = self.pop()? else {
                    return Err("typecheck: readstring file".into());
                };
                target.write()?;
                self.vm.read(&Value::File(file.clone()))?;
                self.materialize_file(&file)?;
                let mut length = 0;
                {
                    let mut target = target.borrow_mut();
                    let mut file = file.borrow_mut();
                    let (data, at) = &mut *file;
                    if op == "readstring" {
                        length = target.len().min(data.len() - *at);
                        target[..length].copy_from_slice(&data[*at..*at + length]);
                        *at += length;
                    } else {
                        let mut high = None;
                        while length < target.len() && *at < data.len() {
                            let b = data[*at];
                            *at += 1;
                            // Everything else, such as a % before each line, is skipped.
                            let Some(digit) = (b as char).to_digit(16).map(|d| d as u8) else {
                                continue;
                            };
                            if let Some(high) = high.take() {
                                target[length] = high * 16 + digit;
                                length += 1;
                            } else {
                                high = Some(digit);
                            }
                        }
                    }
                }
                let complete = length == target.borrow().len();
                self.stack.push(Value::String(target.interval(0, length)?));
                self.stack.push(Value::Bool(complete));
            }
            "readline" => {
                let Value::String(target) = self.pop()? else {
                    return Err("typecheck: readline".into());
                };
                let Value::File(file) = self.pop()? else {
                    return Err("typecheck: readline file".into());
                };
                target.write()?;
                self.vm.read(&Value::File(file.clone()))?;
                self.materialize_file(&file)?;
                let capacity = target.borrow().len();
                let mut line = Vec::new();
                let mut found_eol = false;
                {
                    let mut f = file.borrow_mut();
                    while f.1 < f.0.len() {
                        let b = f.0[f.1];
                        f.1 += 1;
                        if b == b'\n' {
                            found_eol = true;
                            break;
                        }
                        if b == b'\r' {
                            if f.0.get(f.1) == Some(&b'\n') {
                                f.1 += 1;
                            }
                            found_eol = true;
                            break;
                        }
                        if line.len() == capacity {
                            return Err("rangecheck: readline".into());
                        }
                        line.push(b);
                    }
                }
                target.borrow_mut()[..line.len()].copy_from_slice(&line);
                self.stack.push(Value::String(target.interval(0, line.len())?));
                self.stack.push(Value::Bool(found_eol));
            }
            "closefile" | "bytesavailable" | "resetfile" | "fileposition" | "setfileposition" => {
                let position = if op == "setfileposition" {
                    Some(self.num()? as usize)
                } else {
                    None
                };
                let Value::File(file) = self.pop()? else {
                    return Err("typecheck: file".into());
                };
                if op == "closefile" {
                    self.pending_filters.remove(&(Rc::as_ptr(&file.data) as usize));
                } else {
                    self.materialize_file(&file)?;
                }
                let closing = file.clone();
                let mut file = file.borrow_mut();
                match op {
                    "closefile" => {
                        if self.current_file.as_ref().is_some_and(|f| Rc::ptr_eq(&f.data, &closing.data)) {
                            self.closed_at = Some(file.1);
                        }
                        file.1 = file.0.len()
                    }
                    "resetfile" => file.1 = 0,
                    "setfileposition" => file.1 = position.unwrap().min(file.0.len()),
                    "fileposition" => self.stack.push(Value::Number(file.1 as f64)),
                    _ => self
                        .stack
                        .push(Value::Number((file.0.len() - file.1) as f64)),
                }
            }
            // The first mark; its data may be long.
            "image" | "imagemask" | "colorimage" if self.probing => return self.fatal("page size found"),
            "image" | "imagemask" if matches!(self.stack.last(), Some(Value::Dict(_))) => {
                let Value::Dict(dict) = self.pop()? else {
                    unreachable!()
                };
                self.vm.read(&Value::Dict(dict.clone()))?;
                let dict = dict.borrow();
                let get = |key: &str| {
                    dict.get(key)
                        .cloned()
                        .ok_or_else(|| format!("undefined: Image {key}"))
                };
                let kind = dict
                    .get("ImageType")
                    .map(Value::number)
                    .transpose()?
                    .unwrap_or(1.) as i32;
                if matches!(kind, 3 | 4) && op == "image" {
                    let values = dict.clone();
                    drop(dict);
                    self.masked_image(&values)?;
                    return Ok(());
                }
                if kind != 1 {
                    return Err("rangecheck: ImageType".into());
                }
                let width = get("Width")?.number()? as usize;
                let height = get("Height")?.number()? as usize;
                let bits = if op == "imagemask" {
                    1
                } else {
                    get("BitsPerComponent")?.number()? as usize
                };
                let matrix = Self::matrix_value(&get("ImageMatrix")?)?;
                let data = get("DataSource")?;
                let sources = if let Value::Array(array) = data {
                    array.read()?;
                    array.borrow().to_vec()
                } else {
                    vec![data]
                };
                let decoded = if let Some(Value::Array(a)) = dict.get("Decode") {
                    a.read()?;
                    Some(
                        a.borrow()
                            .iter()
                            .map(Value::number)
                            .collect::<Result<Vec<_>, _>>()?,
                    )
                } else {
                    None
                };
                let mask = if op == "imagemask" {
                    Some(
                        decoded
                            .as_ref()
                            .and_then(|v| v.first())
                            .copied()
                            .unwrap_or(0.)
                            != 0.,
                    )
                } else {
                    None
                };
                let interpolate = dict
                    .get("Interpolate")
                    .map(Value::boolean)
                    .transpose()?
                    .unwrap_or(false);
                drop(dict);
                self.emit_image(
                    width,
                    height,
                    bits,
                    matrix,
                    sources,
                    if mask.is_some() {
                        1
                    } else {
                        self.graphics.image_components
                    },
                    mask,
                    if mask.is_some() { None } else { decoded },
                    interpolate,
                    true,
                )?;
            }
            "image" | "imagemask" | "colorimage" => {
                let components = if op == "colorimage" {
                    self.num()? as usize
                } else {
                    1
                };
                if !matches!(components, 1 | 3 | 4) {
                    return Err("rangecheck: colorimage components".into());
                }
                let multiple = if op == "colorimage" {
                    self.pop()?.boolean()?
                } else {
                    false
                };
                let count = if multiple { components } else { 1 };
                let mut sources = Vec::new();
                for _ in 0..count {
                    sources.push(self.pop()?);
                }
                sources.reverse();
                let matrix = Self::matrix_value(&self.pop()?)?;
                let (bits, mask) = if op == "imagemask" {
                    (1, Some(self.pop()?.boolean()?))
                } else {
                    (self.num()? as usize, None)
                };
                let height = self.num()? as usize;
                let width = self.num()? as usize;
                self.emit_image(
                    width, height, bits, matrix, sources, components, mask, None, false, false,
                )?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_filters() {
        assert_eq!(decode(b"61 62 6>", "ASCIIHexDecode").unwrap().0, b"ab`");
        assert_eq!(
            decode(b"87cURD]j7BEbo80~>", "ASCII85Decode").unwrap().0,
            b"Hello world!"
        );
        assert_eq!(
            decode(&[2, b'a', b'b', b'c', 254, b'd', 128], "RunLengthDecode")
                .unwrap()
                .0,
            b"abcddd"
        );
    }
    #[test]
    fn pixels_and_currentfile() {
        let mut i = Interpreter::new();
        let out=i.special("pst: 20 20 scale 2 1 8 [2 0 0 -1 0 1] {currentfile 6 string readhexstring pop} false 3 colorimage FF00000000FF",0.,0.,|_|None).unwrap().unwrap();
        assert!(out.contains("FF00000000FF"));
        assert!(out.contains("/DeviceRGB"));
        assert!(out.contains("20.000000 0.000000 0.000000 20.000000"));
    }
}

#[cfg(test)]
mod regression_tests {
    use super::*;
    #[test]
    fn shared_file_planes_follow_scanline_order(){
        let mut i=Interpreter::new();let output=i.special("pst: /f (FF000000FF00>) /ASCIIHexDecode filter def 1 2 8 [1 0 0 2 0 0] {f 1 string readstring pop} {f 1 string readstring pop} {f 1 string readstring pop} true 3 colorimage",0.,0.,|_|None).unwrap().unwrap();assert!(output.contains("ID\nFF000000FF00>"),"{output}");
    }
    #[test]
    fn alpha_and_twelve_bit_samples_reach_real_pdf_output(){
        let mut i=Interpreter::new();let output=i.special("pst: .25 .setopacityalpha 1 1 12 [1 0 0 1 0 0] <FFF0> image",0.,0.,|_|None).unwrap().unwrap();assert!(output.contains("/PSTalpha0 gs"));assert!(output.contains("/BPC 16"));assert!(output.contains("ID\nFFFF>"));assert_eq!(i.opacity_resources(),vec![("PSTalpha0".into(),0.25,0.25)]);
    }
    #[test]
    fn mask_objects_and_color_key_ranges_are_not_presence_stubs(){
        let mut i=Interpreter::new();i.special("pst: /DeviceRGB setcolorspace << /ImageType 3 /InterleaveType 1 /DataDict << /ImageType 1 /Width 1 /Height 1 /BitsPerComponent 8 /ImageMatrix [1 0 0 1 0 0] /Decode [0 1 0 1 0 1] /DataSource <FF123456> >> /MaskDict << /ImageType 1 /Width 1 /Height 1 /BitsPerComponent 8 /ImageMatrix [1 0 0 1 0 0] /Decode [0 1] >> >> image",0.,0.,|_|None).unwrap();let image=i.shadings.last().unwrap();assert!(image.objects[image.root].dictionary.contains("/Mask @@"));assert_eq!(image.objects[image.root].data.as_deref(),Some(&[0x12,0x34,0x56][..]));let mask=image.objects.iter().find(|obj|obj.dictionary.contains("/ImageMask true")).unwrap();assert_eq!(mask.data.as_deref(),Some(&[0x80][..]));
    }
    #[test]
    fn empty_png_predictor_input_returns_without_allocating_columns() {
        let mut i = Interpreter::new();
        i.special(
            "pst: () << /Predictor 12 /Columns 1e15 >> /ASCIIHexDecode filter pop",
            0.,
            0.,
            |_| None,
        )
        .unwrap();
    }
    #[test]
    fn lazy_currentfile_filter_and_readline_token_work() {
        let mut i = Interpreter::new();
        let eps = concat!(
            "pst: gsave 60 60 scale /DeviceGray setcolorspace\n",
            "<< /ImageType 1 /Width 2 /Height 2 /BitsPerComponent 8 ",
            "/ImageMatrix [2 0 0 -2 0 2] /Decode [0 1] ",
            "/DataSource currentfile /ASCII85Decode filter >> image\n",
            "!'l(U~>\n",
            "grestore\n",
        );
        let out = i.special(eps, 0., 0., |_| None).unwrap().unwrap();
        assert!(out.contains("ID\n004080C8>"), "{out}");

        let mut i = Interpreter::new();
        let rl = concat!(
            "pst: /line 80 string def currentfile line readline\n",
            "30 20\n",
            "pop token pop exch token pop exch pop 10 10 4 2 roll rectfill\n",
        );
        let out = i.special(rl, 0., 0., |_| None).unwrap().unwrap();
        assert!(out.contains("10.000000 10.000000 m"), "{out}");
        assert!(out.contains("40.000000 30.000000 l"), "{out}");
    }
    #[test]
    fn chained_string_filters_work_for_shfill_and_sampled_functions() {
        // Mesh shading (ShadingType 4) with chained string-backed ASCIIHexDecode + FlateDecode.
        let mut i = Interpreter::new();
        let mesh_ps = concat!(
            "pst: << /ShadingType 4 /ColorSpace /DeviceRGB ",
            "/BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 ",
            "/Decode [0 40 0 40 0 1 0 1 0 1] ",
            "/DataSource (789C636060F8CF00C6300A0026EB04FC>) /ASCIIHexDecode filter /FlateDecode filter ",
            ">> shfill",
        );
        let out = i.special(mesh_ps, 0., 0., |_| None).unwrap().unwrap();
        assert!(out.contains("/PSTshade0 sh"), "{out}");
        let mesh_obj = &i.shadings[0].objects[i.shadings[0].root];
        assert_eq!(
            mesh_obj.data.as_deref(),
            Some(&[0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 0, 0, 255][..])
        );

        // Sampled FunctionType 0 with chained string-backed ASCIIHexDecode + FlateDecode.
        let mut i = Interpreter::new();
        let fn_ps = concat!(
            "pst: << /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 40 0] ",
            "/Function << /FunctionType 0 /Domain [0 1] /Range [0 1] /Size [4] /BitsPerSample 8 ",
            "/DataSource (789C637068F80F0002C301C0>) /ASCIIHexDecode filter /FlateDecode filter >> ",
            ">> shfill",
        );
        let out = i.special(fn_ps, 0., 0., |_| None).unwrap().unwrap();
        assert!(out.contains("/PSTshade0 sh"), "{out}");
        let fn_obj = i.shadings[0]
            .objects
            .iter()
            .find(|obj| obj.dictionary.contains("/FunctionType 0"))
            .unwrap();
        assert_eq!(fn_obj.data.as_deref(), Some(&[0, 64, 128, 255][..]));

        // Chained lazy currentfile filters remain deferred until image consumption.
        let mut i = Interpreter::new();
        let lazy_ps = concat!(
            "pst: gsave 60 60 scale /DeviceGray setcolorspace\n",
            "<< /ImageType 1 /Width 2 /Height 2 /BitsPerComponent 8 ",
            "/ImageMatrix [2 0 0 -2 0 2] /Decode [0 1] ",
            "/DataSource currentfile /ASCII85Decode filter /FlateDecode filter >> image\n",
            "Gar8_BK-\"m!fR/:~>\n",
            "grestore\n",
        );
        let out = i.special(lazy_ps, 0., 0., |_| None).unwrap().unwrap();
        assert!(out.contains("ID\n004080C8>"), "{out}");
    }
    #[test]
    fn cut_off_image_data_gives_the_rows_there_are() {
        let run = |program: &str| {
            let mut i = Interpreter::new();
            let result = i.special(&format!("pst: 3 3 scale {program} 0 0 1 1 rectfill"), 0., 0., |_| None);
            (result.map(Option::unwrap), i)
        };
        let end = "3.000000 3.000000 l";
        for (program, shown) in [
            ("2 3 8 [2 0 0 -3 0 3] (0040801020>) /ASCIIHexDecode filter image", "/W 2 /H 2 /BPC 8 /F /ASCIIHexDecode /CS /DeviceGray /D [0 1] ID\n00408010>"),
            ("/f (0040801020>) /ASCIIHexDecode filter def 2 3 8 [2 0 0 -3 0 3] {f 3 string readstring pop} image", "/H 2 /BPC 8 /F /ASCIIHexDecode /CS /DeviceGray /D [0 1] ID\n00408010>"),
            ("16 3 false [16 0 0 -3 0 3] (FF0080FF10>) /ASCIIHexDecode filter imagemask", "/W 16 /H 2 /BPC 1 /F /ASCIIHexDecode /IM true /D [0 1] ID\nFF0080FF>"),
            ("1 3 8 [1 0 0 -3 0 3] (102030405060>) /ASCIIHexDecode filter (1121>) /ASCIIHexDecode filter (122232>) /ASCIIHexDecode filter true 3 colorimage", "/W 1 /H 2 /BPC 8 /F /ASCIIHexDecode /CS /DeviceRGB /D [0 1 0 1 0 1] ID\n101112202122>"),
            // The filter itself has too little.
            ("2 3 8 [2 0 0 -3 0 3] (07004080) /ASCIIHexDecode filter /RunLengthDecode filter image", "/H 1 /BPC 8 /F /ASCIIHexDecode /CS /DeviceGray /D [0 1] ID\n0040>"),
            ("2 3 8 [2 0 0 -3 0 3] (78016370106850) /ASCIIHexDecode filter /FlateDecode filter image", "/H 2 /BPC 8 /F /ASCIIHexDecode /CS /DeviceGray /D [0 1] ID\n00401080>"),
            // A string begins again.
            ("2 3 8 [2 0 0 -3 0 3] <00408010> image", "/H 3 /BPC 8 /F /ASCIIHexDecode /CS /DeviceGray /D [0 1] ID\n004080100040>"),
        ] {
            let out = run(program).0.unwrap();
            assert!(out.contains(shown) && out.contains(end), "{program}: {out}");
        }
        // The rows stay where they were.
        let out = run("2 3 8 [2 0 0 -3 0 3] (0040801020>) /ASCIIHexDecode filter image").0.unwrap();
        assert!(out.contains("3.000000 0.000000 0.000000 2.000000 0.000000 1.000000 cm"), "{out}");
        // Not one row: no image, but the program goes on.
        let out = run("2 3 8 [2 0 0 -3 0 3] (40>) /ASCIIHexDecode filter image").0.unwrap();
        assert!(!out.contains("BI ") && out.contains(end), "{out}");
        for nothing in ["()", "() /ASCIIHexDecode filter", "{()}"] {
            let (result, mut i) = run(&format!("2 3 8 [2 0 0 -3 0 3] {nothing} image"));
            assert!(result.unwrap_err().contains("ioerror"), "{nothing}");
            assert_eq!(i.take_partial(), "");
        }
    }
    #[test]
    fn a_masked_image_with_cut_off_data_ends_early() {
        let image = |kind: u8, bits: u8, data: &str, mask: &str| {
            let program = format!(
                "pst: /DeviceGray setcolorspace << /ImageType 3 /InterleaveType {kind} \
                /DataDict << /ImageType 1 /Width 2 /Height 3 /BitsPerComponent 8 /ImageMatrix [2 0 0 3 0 0] /Decode [0 1] /DataSource {data} >> \
                /MaskDict << /ImageType 1 /Width 2 /Height 3 /BitsPerComponent {bits} /ImageMatrix [2 0 0 3 0 0] /Decode [{mask} >> >> image"
            );
            let mut i = Interpreter::new();
            i.special(&program, 0., 0., |_| None).unwrap();
            i.shadings.last().unwrap().objects.iter().map(|object| object.data.clone().unwrap()).collect::<Vec<_>>()
        };
        // Below the last whole row the mask lets nothing through.
        assert_eq!(image(1, 8, "(00100120 013001>) /ASCIIHexDecode filter", "0 1]"), [vec![0x40, 0xFF, 0xFF], vec![0x10, 0x20, 0, 0, 0, 0]]);
        assert_eq!(image(2, 1, "(001020 00304050>) /ASCIIHexDecode filter", "1 0]"), [vec![0, 0, 0], vec![0x10, 0x20, 0x30, 0x40, 0, 0]]);
        assert_eq!(image(3, 1, "(102030>) /ASCIIHexDecode filter", "0 1] /DataSource <00>"), [vec![0, 0xFF, 0xFF], vec![0x10, 0x20, 0, 0, 0, 0]]);
    }
    #[test]
    fn a_palette_of_asymptote_is_one_row_of_32766_samples() {
        let program = "/s 32766 string def 32766 1 8 [32766 0 0 1 0 0] {s} image 0 0 9 9 rectfill";
        let drawn = Interpreter::new().special("PSfile=\"f\"", 0., 0., |_| Some(program.as_bytes().to_vec())).unwrap().unwrap();
        assert!(drawn.contains("9.000000 9.000000 l"));
    }
    #[test]
    fn sub_file_and_reusable_streams_read_what_they_should() {
        let run = |program: &str| {
            let mut i = Interpreter::new();
            i.special("PSfile=\"f\"", 0., 0., |_| Some(program.as_bytes().to_vec())).unwrap().unwrap()
        };
        let mark = "7 8 9 10 rectfill";
        for program in [
            // The data stand behind the filter, up to the end mark.
            "/s 9 string def currentfile 0 (%END) /SubFileDecode filter s readstring\n12 34%END\npop (12 34) eq {MARK} if",
            "currentfile << /EODCount 2 /EODString (;) >> /SubFileDecode filter 9 string readstring\na;b;\npop (a;b;) eq {MARK} if",
            "(abcdef) 3 () /SubFileDecode filter 9 string readstring pop (abc) eq {MARK} if",
            // A procedure is asked for data when they are wanted, not before.
            "{next} /ASCIIHexDecode filter /next {(4142>) /next {()} def} def 2 string readstring pop (AB) eq {MARK} if",
            // A reusable stream holds all of its data at once and can be read twice.
            "/r currentfile /ASCIIHexDecode filter /ReusableStreamDecode filter\n4142> def /s 2 string def r s readstring pop pop r 0 setfileposition r s readstring pop (AB) eq {MARK} if",
            "/r (4142>) << /Filter [/ASCIIHexDecode] >> /ReusableStreamDecode filter def r 2 string readstring pop (AB) eq {MARK} if",
            // A procedure can be the source, too.
            "/n 0 def {/n n 1 add def n 3 lt {(41)} {()} ifelse} /ASCIIHexDecode filter 2 string readstring pop (AA) eq {MARK} if",
            // flushfile passes over the rest of the data.
            "/d currentfile /ASCIIHexDecode filter def {d 1 string readstring pop pop d flushfile} exec\n41 42 43>\nMARK",
        ] {
            let out = run(&program.replace("MARK", mark));
            assert!(out.contains("16.000000 18.000000 l"), "{program}: {out}");
        }
    }
    #[test]
    fn a_fax_coded_image_is_drawn_and_the_program_goes_on() {
        let program = b"/DeviceGray setcolorspace << /ImageType 1 /Width 24 /Height 5 /BitsPerComponent 1 /ImageMatrix [24 0 0 5 0 0] /Decode [0 1] \
            /DataSource currentfile << /K -1 /Columns 24 >> /CCITTFaxDecode filter >> image\n\
            \x36\xC9\x1E\xAE\x4D\x40\xB9\x50\x1B\x98\x8F\x35\x00\x10\x01\n7 8 9 10 rectfill";
        let mut i = Interpreter::new();
        let out = i.special("PSfile=\"f\"", 0., 0., |_| Some(program.to_vec())).unwrap().unwrap();
        assert!(out.contains("ID\nF0FFF3F1FFF1000000FFFFFFE3F0FE>"), "{out}");
        assert!(out.contains("16.000000 18.000000 l"), "{out}");
    }
    #[test]
    fn hex_strings_skip_what_is_no_digit() {
        let run = |program: &str| {
            let mut i = Interpreter::new();
            i.special("PSfile=\"f\"", 0., 0., |_| Some(program.as_bytes().to_vec())).map(Option::unwrap)
        };
        for program in [
            // Digits of one byte may stand on two lines.
            "/s 3 string def currentfile s readhexstring\n%41 4\n%2zz43 pop (ABC) eq {7 8 9 10 rectfill} if",
            // The end of the data ends the string; half a byte does not count.
            "/f (%41 42 4) 0 () /SubFileDecode filter def f 9 string readhexstring not {(AB) eq {7 8 9 10 rectfill} if} if",
        ] {
            let out = run(program).unwrap();
            assert!(out.contains("16.000000 18.000000 l"), "{program}: {out}");
        }
        // The filter for the same digits is strict.
        assert!(run("(41zz42>) /ASCIIHexDecode filter 9 string readstring").unwrap_err().contains("ioerror"));
    }
    /// A JPEG of one pixel; each sample is at least 64 away from 128. `marker` is the transform of Adobe's marker.
    fn jpeg(samples: &[u8], marker: Option<u8>) -> Vec<u8> {
        let count = samples.len() as u8;
        let mut data = b"\xFF\xD8".to_vec();
        if let Some(transform) = marker {
            data.extend(b"\xFF\xEE\0\x0EAdobe\0\x64\0\0\0\0");
            data.push(transform);
        }
        data.extend(b"\xFF\xDB\0\x43\0");
        data.extend([1; 64]);
        data.extend([0xFF, 0xC0, 0, 8 + 3 * count, 8, 0, 1, 0, 1, count]);
        (1..=count).for_each(|id| data.extend([id, 0x11, 0]));
        // One code for a difference of ten bits, and one for the end of the block.
        for (table, symbol) in [(0, 10), (0x10, 0)] {
            data.extend([0xFF, 0xC4, 0, 20, table, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, symbol]);
        }
        data.extend([0xFF, 0xDA, 0, 6 + 2 * count, count]);
        (1..=count).for_each(|id| data.extend([id, 0]));
        data.extend([0, 63, 0]);
        let bits = samples.iter().map(|v| {
            let level = (i32::from(*v) - 128) * 8;
            format!("0{:010b}0", if level < 0 { level + 1023 } else { level })
        });
        let bits = bits.collect::<String>() + "1111111";
        data.extend(bits.as_bytes().chunks_exact(8).map(|byte| byte.iter().fold(0, |v, b| v * 2 + (b - b'0'))));
        data.extend([0xFF, 0xD9]);
        data
    }
    #[test]
    fn jpeg_samples_are_those_of_the_filter() {
        let samples = [200, 40, 220, 30];
        let (rgb, cmyk) = ([255, 165, 44], [0, 90, 211, 30]);
        for (count, marker, parameter, wanted) in [
            // Three components are YCbCr, four are plain, and either can be told otherwise.
            (3, None, None, &rgb[..]),
            (3, None, Some(0.), &samples[..3]),
            (4, None, None, &samples[..]),
            (4, None, Some(1.), &cmyk[..]),
            // Adobe's marker decides alone.
            (3, Some(0), Some(1.), &samples[..3]),
            (3, Some(1), Some(0.), &rgb[..]),
            (4, Some(0), Some(1.), &samples[..]),
            (4, Some(2), None, &cmyk[..]),
            (1, None, Some(1.), &samples[..1]),
        ] {
            let parameters = parameter.map(|v| ("ColorTransform".to_string(), Value::Number(v))).into_iter().collect();
            let mut data = jpeg(&samples[..count], marker);
            let length = data.len();
            data.extend(b"\nshowpage");
            assert_eq!(decode_parameters(&data, "DCTDecode", &parameters).unwrap(), (wanted.to_vec(), length), "{count} {marker:?} {parameter:?}");
            // The end mark may be missing.
            assert_eq!(decode_parameters(&data[..length - 2], "DCTDecode", &parameters).unwrap().0, wanted);
        }
        // No other number of components has colours.
        assert!(decode(&jpeg(&samples[..2], None), "DCTDecode").is_err());
    }
    #[test]
    fn a_long_end_mark_is_refused() {
        let mut i = Interpreter::new();
        let error = i.special("pst: (abc) 1 2000 string /SubFileDecode filter", 0., 0., |_| None).unwrap_err();
        assert!(error.contains("limitcheck"), "{error}");
    }
    #[test]
    fn an_encoded_program_runs_and_the_file_goes_on() {
        let program = "currentfile /ASCIIHexDecode filter cvx exec\n30 20 31 20 31 20 72 65 63 74 66 69 6c 6c>\n0 0 7 7 rectfill";
        let program = program.replacen("30 20 31", "30 20 30 20 31", 1);
        let mut i = Interpreter::new();
        let out = i.special("PSfile=\"f\"", 0., 0., |_| Some(program.as_bytes().to_vec())).unwrap().unwrap();
        assert!(out.contains("1.000000 1.000000 l") && out.contains("7.000000 7.000000 l"), "{out}");
    }
}
