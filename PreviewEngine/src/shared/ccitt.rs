// Original Pitex decoder for fax-coded images (CCITTFaxDecode), from ITU-T T.4 and T.6 and the Adobe PLRM.
// Copyright (c) 2026 Pitex contributors. SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

/// The codes for runs of 0 to 63 pixels, then for 64, 128 and so on up to 1728.
const WHITE: &str = "00110101 000111 0111 1000 1011 1100 1110 1111 10011 10100 00111 01000 001000 000011 110100 110101 \
    101010 101011 0100111 0001100 0001000 0010111 0000011 0000100 0101000 0101011 0010011 0100100 0011000 00000010 \
    00000011 00011010 00011011 00010010 00010011 00010100 00010101 00010110 00010111 00101000 00101001 00101010 \
    00101011 00101100 00101101 00000100 00000101 00001010 00001011 01010010 01010011 01010100 01010101 00100100 \
    00100101 01011000 01011001 01011010 01011011 01001010 01001011 00110010 00110011 00110100 \
    11011 10010 010111 0110111 00110110 00110111 01100100 01100101 01101000 01100111 011001100 011001101 011010010 \
    011010011 011010100 011010101 011010110 011010111 011011000 011011001 011011010 011011011 010011000 010011001 \
    010011010 011000 010011011";
const BLACK: &str = "0000110111 010 11 10 011 0011 0010 00011 000101 000100 0000100 0000101 0000111 00000100 00000111 \
    000011000 0000010111 0000011000 0000001000 00001100111 00001101000 00001101100 00000110111 00000101000 \
    00000010111 00000011000 000011001010 000011001011 000011001100 000011001101 000001101000 000001101001 \
    000001101010 000001101011 000011010010 000011010011 000011010100 000011010101 000011010110 000011010111 \
    000001101100 000001101101 000011011010 000011011011 000001010100 000001010101 000001010110 000001010111 \
    000001100100 000001100101 000001010010 000001010011 000000100100 000000110111 000000111000 000000100111 \
    000000101000 000001011000 000001011001 000000101011 000000101100 000001011010 000001100110 000001100111 \
    0000001111 000011001000 000011001001 000001011011 000000110011 000000110100 000000110101 0000001101100 \
    0000001101101 0000001001010 0000001001011 0000001001100 0000001001101 0000001110010 0000001110011 0000001110100 \
    0000001110101 0000001110110 0000001110111 0000001010010 0000001010011 0000001010100 0000001010101 0000001011010 \
    0000001011011 0000001100100 0000001100101";
/// Of either colour, for 1792 to 2560.
const LONG: &str = "00000001000 00000001100 00000001101 000000010010 000000010011 000000010100 000000010101 \
    000000010110 000000010111 000000011100 000000011101 000000011110 000000011111";
const LONGEST: usize = 13;

/// The run and the length of the code that the next `LONGEST` bits begin with; a length of 0 means none.
fn table(codes: &str) -> Vec<(usize, usize)> {
    let mut table = vec![(0, 0); 1 << LONGEST];
    for (i, code) in codes.split_whitespace().chain(LONG.split_whitespace()).enumerate() {
        let run = if i < 64 { i } else { (i - 63) * 64 };
        let rest = LONGEST - code.len();
        let first = usize::from_str_radix(code, 2).unwrap() << rest;
        table[first..first + (1 << rest)].fill((run, code.len()));
    }
    table
}
#[derive(Clone)]
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}
impl Bits<'_> {
    fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.at)
    }
    /// The next bits, at most 24; zeros follow the data.
    fn peek(&self, count: usize) -> usize {
        let word = (0..4).fold(0, |word, i| word << 8 | u32::from(self.data.get(self.at / 8 + i).copied().unwrap_or(0)));
        (word << (self.at % 8) >> (32 - count)) as usize
    }
    /// Pass over an end-of-line code: at least 11 zeros and a one.
    fn end_of_line(&mut self) -> bool {
        let zeros = (0..self.left()).take_while(|i| self.data[(self.at + i) / 8] & 0x80 >> ((self.at + i) % 8) == 0).count();
        let found = zeros >= 11 && zeros < self.left();
        if found {
            self.at += zeros + 1;
        }
        found
    }
    /// Go to the next end-of-line code.
    fn resume(&mut self) -> bool {
        let mut zeros = 0;
        while self.left() > 0 {
            if self.peek(1) == 0 {
                zeros += 1;
            } else if zeros >= 11 {
                self.at -= zeros;
                return true;
            } else {
                zeros = 0;
            }
            self.at += 1;
        }
        false
    }
    fn run(&mut self, table: &[(usize, usize)]) -> Option<usize> {
        let mut total = 0;
        loop {
            let (run, length) = table[self.peek(LONGEST)];
            if length == 0 {
                return None;
            }
            self.at += length;
            total += run;
            if run < 64 {
                return Some(total);
            }
        }
    }
    /// Read a row as the places where its colour changes, beginning with white. `above` are those of the
    /// row before when it is coded with two dimensions. None when the data are damaged or end.
    fn row(&mut self, columns: usize, above: Option<&[usize]>, tables: &[Vec<(usize, usize)>; 2], row: &mut Vec<usize>) -> Option<()> {
        fn change(row: &mut Vec<usize>, at: usize) {
            // Two changes at one place are none.
            if row.last() == Some(&at) {
                row.pop();
            } else {
                row.push(at);
            }
        }
        row.clear();
        // `next` is the first pixel whose change above counts: that of the row's start does, later that of `at` does not.
        let (mut at, mut next, mut black, mut index) = (0, 0, false, 0);
        while at < columns {
            let Some(above) = above else {
                at += self.run(&tables[usize::from(black)])?;
                if at > columns {
                    return None;
                }
                change(row, at);
                black = !black;
                continue;
            };
            while index > 0 && above[index - 1] >= next {
                index -= 1;
            }
            while index < above.len() && (above[index] < next || (index % 2 == 1) != black) {
                index += 1;
            }
            let place = |i: usize| above.get(i).copied().unwrap_or(columns);
            let (length, shift) = match self.peek(7) {
                0b1000000.. => (1, 0),
                0b0110000..=0b0111111 => (3, 1),
                0b0100000..=0b0101111 => (3, -1),
                0b0010000..=0b0011111 => {
                    self.at += 3;
                    for color in [black, !black] {
                        at += self.run(&tables[usize::from(color)])?;
                        if at > columns {
                            return None;
                        }
                        change(row, at);
                    }
                    next = at + 1;
                    continue;
                }
                0b0001000..=0b0001111 => {
                    self.at += 4;
                    at = place(index + 1);
                    next = at + 1;
                    continue;
                }
                0b0000110 | 0b0000111 => (6, 2),
                0b0000100 | 0b0000101 => (6, -2),
                0b0000011 => (7, 3),
                0b0000010 => (7, -3),
                _ => return None,
            };
            self.at += length;
            at = place(index).checked_add_signed(shift).filter(|to| (at..=columns).contains(to))?;
            change(row, at);
            next = at + 1;
            black = !black;
        }
        (self.at <= self.data.len() * 8).then_some(())
    }
}
/// The rows of the image and the number of bytes that they took. Damaged data end the image.
pub(super) fn decode(data: &[u8], parameters: &BTreeMap<String, Value>) -> Result<(Vec<u8>, usize), String> {
    let number = |key: &str, default: f64| parameters.get(key).map_or(Ok(default), Value::number);
    let flag = |key: &str, default: bool| parameters.get(key).map_or(Ok(default), Value::boolean);
    let k = number("K", 0.)? as i32;
    let columns = number("Columns", 1728.)? as usize;
    let rows = number("Rows", 0.)? as usize;
    let mut damaged = number("DamagedRowsBeforeError", 0.)? as usize;
    let (align, black_is_1) = (flag("EncodedByteAlign", false)?, flag("BlackIs1", false)?);
    let (end_of_line, end_of_block) = (flag("EndOfLine", false)?, flag("EndOfBlock", true)?);
    if !(1..=1 << 20).contains(&columns) {
        return Err("rangecheck: CCITTFaxDecode Columns".into());
    }
    let tables = [table(WHITE), table(BLACK)];
    let mut bits = Bits { data, at: 0 };
    let (mut out, mut above, mut row) = (Vec::new(), Vec::new(), Vec::new());
    let width = columns.div_ceil(8);
    // Rows that depend on the one above, before one that does not.
    let mut dependent = 0i32;
    while end_of_block || rows == 0 || out.len() / width < rows {
        // An end-of-line code begins where the row before ends, and its zeros fill the byte.
        if align && !(end_of_line && bits.clone().end_of_line()) {
            bits.at = bits.at.next_multiple_of(8);
        }
        let start = bits.at;
        let (mut two, mut marks) = (k < 0 || dependent > 0, 0);
        while marks < if k < 0 { 2 } else { 6 } && bits.end_of_line() {
            marks += 1;
            if k > 0 {
                two = bits.peek(1) == 0;
                bits.at += 1;
            }
        }
        if marks > 1 {
            return Ok((out, bits.at.div_ceil(8).min(data.len())));
        }
        if bits.row(columns, two.then_some(&above[..]), &tables, &mut row).is_none() {
            if damaged == 0 || !end_of_line || k < 0 || !bits.resume() {
                if out.is_empty() && bits.left() > 0 {
                    return Err("ioerror: CCITTFaxDecode".into());
                }
                bits.at = start;
                break;
            }
            damaged -= 1;
        }
        dependent = if two { (dependent - 1).max(0) } else { k.max(1) - 1 };
        if out.len() + width > 128 * 1024 * 1024 {
            return Err("limitcheck: decoded stream".into());
        }
        let first = out.len();
        out.resize(first + width, if black_is_1 { 0 } else { 0xFF });
        for run in row.chunks(2) {
            let (mut x, end) = (run[0], run.get(1).copied().unwrap_or(columns));
            while x < end {
                let whole = x % 8 == 0 && end - x >= 8;
                out[first + x / 8] ^= if whole { 0xFF } else { 0x80 >> (x % 8) };
                x += if whole { 8 } else { 1 };
            }
        }
        std::mem::swap(&mut above, &mut row);
    }
    Ok((out, bits.at.div_ceil(8).min(data.len())))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn hex(text: &str) -> Vec<u8> {
        (0..text.len() / 2).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap()).collect()
    }
    fn parameters(entries: &[(&str, Value)]) -> BTreeMap<String, Value> {
        entries.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
    }
    #[test]
    fn every_code_is_read_as_itself() {
        for codes in [WHITE, BLACK] {
            let table = table(codes);
            let codes = codes.split_whitespace().chain(LONG.split_whitespace()).collect::<Vec<_>>();
            assert_eq!(codes.len(), 64 + 27 + 13);
            for (i, code) in codes.iter().enumerate() {
                let bits = format!("{code:0<13}");
                let run = if i < 64 { i } else { (i - 63) * 64 };
                assert_eq!(table[usize::from_str_radix(&bits, 2).unwrap()], (run, code.len()), "{code}");
            }
        }
    }
    #[test]
    fn all_kinds_of_fax_coding_give_the_same_image() {
        // Made by Ghostscript's CCITTFaxEncode.
        let image = hex("0f000c0e000effffff0000001c0f01");
        let (yes, no) = (Value::Bool(true), Value::Bool(false));
        for (k, line, align, data) in [
            (-1., false, false, "36c91eae4d40b9501b988f35001001"),
            (-1., false, true, "36c91cab8026a05c2a0370311e6a001001"),
            (0., false, false, "b646f7070e6a05d445cfd0008008008008008008"),
            (0., true, true, "0001b646e001b83870013502e0015000018b9fa0001001001001001001"),
            (2., false, false, "b646f573502e5406f173f4003001800c0060030018"),
            (2., true, false, "001db23700155c0066a05c0045406e0038b9fa001800c006003001800c"),
        ] {
            let mut entries = vec![
                ("K", Value::Number(k)),
                ("Columns", Value::Number(24.)),
                ("BlackIs1", yes.clone()),
                ("EndOfLine", Value::Bool(line)),
                ("EncodedByteAlign", Value::Bool(align)),
            ];
            let mut data = hex(data);
            let length = data.len();
            data.extend(b"\n1 2 add");
            // What stands behind the end of the block is not part of the data.
            assert_eq!(decode(&data, &parameters(&entries)).unwrap(), (image.clone(), length), "{k} {line} {align}");
            // Data that end early give the rows that are complete.
            let cut = decode(&data[..8], &parameters(&entries)).unwrap().0;
            assert!(!cut.is_empty() && cut.len() < image.len() && image.starts_with(&cut), "{k} {line} {align}: {cut:?}");
            // White is one by default, and Rows ends an image that has no end of the block.
            entries.retain(|(key, _)| *key != "BlackIs1");
            entries.extend([("EndOfBlock", no.clone()), ("Rows", Value::Number(2.))]);
            let two = decode(&data, &parameters(&entries)).unwrap();
            assert_eq!(two.0, image[..6].iter().map(|b| !b).collect::<Vec<_>>());
            assert!(two.1 < length - 3);
        }
    }
    #[test]
    fn damaged_fax_data_end_the_image() {
        let columns = |n: f64| ("Columns", Value::Number(n));
        let fax = ("K", Value::Number(-1.));
        assert!(decode(&hex("0f0f0f"), &parameters(&[fax.clone(), columns(24.)])).unwrap_err().contains("ioerror"));
        for wrong in [0., -1., 1e300] {
            assert!(decode(b"abc", &parameters(&[columns(wrong)])).unwrap_err().contains("rangecheck"));
        }
        // One bit of these data is a row.
        assert!(decode(&[0xFF; 4096], &parameters(&[fax, columns(1e6)])).unwrap_err().contains("limitcheck"));
        // A damaged row is passed over when the program asks for that and the rows have marks.
        let data = hex("0001b646e001b83800013502e0015000018b9fa0001001001001001001");
        let mut entries = vec![columns(24.), ("BlackIs1", Value::Bool(true)), ("EndOfLine", Value::Bool(true)), ("EncodedByteAlign", Value::Bool(true))];
        assert_eq!(decode(&data, &parameters(&entries)).unwrap().0, hex("0f000c"));
        entries.push(("DamagedRowsBeforeError", Value::Number(1.)));
        let whole = decode(&data, &parameters(&entries)).unwrap().0;
        assert!(whole.starts_with(&hex("0f000c")) && whole.ends_with(&hex("ffffff0000001c0f01")), "{whole:?}");
    }
}
