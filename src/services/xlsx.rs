//! A small reader for .xlsx workbooks (Office Open XML spreadsheets): every sheet's cells as
//! numbers and text, nothing else (no styles, formulas or formats). Enough for the broker exports
//! the finance tiles import (`services::xtb`). The zip container is read here; its deflated
//! entries are inflated by `miniz_oxide` (pure Rust).

use std::collections::HashMap;
use std::path::Path;

/// A cell's value as stored: shared and inline strings are resolved to text.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Empty,
    Num(f64),
    Text(String),
    Bool(bool),
}

impl Cell {
    pub fn is_empty(&self) -> bool {
        match self {
            Cell::Empty => true,
            Cell::Text(t) => t.trim().is_empty(),
            _ => false,
        }
    }
    /// The cell as text ("" for empty; numbers as Rust prints them).
    pub fn text(&self) -> String {
        match self {
            Cell::Empty => String::new(),
            Cell::Num(n) => n.to_string(),
            Cell::Text(t) => t.trim().to_string(),
            Cell::Bool(b) => b.to_string(),
        }
    }
}

/// One worksheet: rows from the first (index 0 = row 1), cells from column A.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<Cell>>,
}

impl Sheet {
    pub fn cell(&self, row: usize, col: usize) -> &Cell {
        self.rows.get(row).and_then(|r| r.get(col)).unwrap_or(&Cell::Empty)
    }
}

/// Uncompressed size a single entry may reach (a sheet of a few hundred thousand rows).
const MAX_ENTRY: usize = 256 << 20;
/// Rows read per sheet, at most.
const MAX_ROWS: usize = 200_000;
/// Columns read per row, at most.
const MAX_COLS: usize = 256;

/// Reads the workbook at `path`.
pub fn read(path: &Path) -> Result<Vec<Sheet>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("nie można otworzyć pliku: {e}"))?;
    parse(&bytes)
}

/// The workbook's sheets, in the workbook's order.
pub fn parse(bytes: &[u8]) -> Result<Vec<Sheet>, String> {
    let zip = Zip::open(bytes)?;
    let workbook = zip.text("xl/workbook.xml")?;
    let rels = zip.text("xl/_rels/workbook.xml.rels").unwrap_or_default();
    let shared = match zip.text("xl/sharedStrings.xml") {
        Ok(xml) => shared_strings(&xml),
        Err(_) => Vec::new(),
    };
    let targets: HashMap<String, String> = elements(&rels, "Relationship")
        .into_iter()
        .filter_map(|a| Some((attr(a, "Id")?.to_string(), attr(a, "Target")?.to_string())))
        .collect();
    let mut sheets = Vec::new();
    for (i, a) in elements(&workbook, "sheet").into_iter().enumerate() {
        let name = attr(a, "name").unwrap_or_default().to_string();
        let target = attr(a, "id")
            .and_then(|id| targets.get(id.as_ref()))
            .map(|t| sheet_path(t))
            .unwrap_or_else(|| format!("xl/worksheets/sheet{}.xml", i + 1));
        let Ok(xml) = zip.text(&target) else { continue };
        sheets.push(Sheet {
            name,
            rows: sheet_rows(&xml, &shared),
        });
    }
    if sheets.is_empty() {
        return Err("skoroszyt nie ma arkuszy".into());
    }
    Ok(sheets)
}

/// A relationship target as a path inside the zip ("worksheets/sheet1.xml" → "xl/worksheets/sheet1.xml").
fn sheet_path(target: &str) -> String {
    match target.strip_prefix('/') {
        Some(abs) => abs.to_string(),
        None => format!("xl/{}", target.trim_start_matches("./")),
    }
}

// ---------------------------------------------------------------- zip

struct Entry {
    method: u16,
    compressed: usize,
    size: usize,
    offset: usize,
}

struct Zip<'a> {
    bytes: &'a [u8],
    entries: HashMap<String, Entry>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> Zip<'a> {
    fn open(bytes: &'a [u8]) -> Result<Zip<'a>, String> {
        const NOT_ZIP: &str = "to nie jest plik .xlsx";
        if bytes.len() < 22 || u32_at(bytes, 0) != Some(0x0403_4b50) {
            return Err(NOT_ZIP.into());
        }
        // The end of central directory record: the last one within the comment's reach.
        let lowest = bytes.len().saturating_sub(22 + 65_535);
        let eocd = (lowest..=bytes.len() - 22)
            .rev()
            .find(|&i| u32_at(bytes, i) == Some(0x0605_4b50))
            .ok_or(NOT_ZIP)?;
        let count = u16_at(bytes, eocd + 10).ok_or(NOT_ZIP)? as usize;
        let mut at = u32_at(bytes, eocd + 16).ok_or(NOT_ZIP)? as usize;
        let mut entries = HashMap::new();
        for _ in 0..count {
            if u32_at(bytes, at) != Some(0x0201_4b50) {
                return Err(NOT_ZIP.into());
            }
            let field = |o: usize| u32_at(bytes, at + o).map(|v| v as usize);
            let short = |o: usize| u16_at(bytes, at + o).map(|v| v as usize);
            let (Some(method), Some(compressed), Some(size), Some(name_len), Some(extra), Some(comment), Some(offset)) = (
                u16_at(bytes, at + 10),
                field(20),
                field(24),
                short(28),
                short(30),
                short(32),
                field(42),
            ) else {
                return Err(NOT_ZIP.into());
            };
            let name = bytes.get(at + 46..at + 46 + name_len).ok_or(NOT_ZIP)?;
            entries.insert(
                String::from_utf8_lossy(name).replace('\\', "/"),
                Entry {
                    method,
                    compressed,
                    size,
                    offset,
                },
            );
            at += 46 + name_len + extra + comment;
        }
        Ok(Zip { bytes, entries })
    }

    fn data(&self, name: &str) -> Result<Vec<u8>, String> {
        let e = self
            .entries
            .get(name)
            .or_else(|| {
                // Names are case-insensitive in practice (some writers capitalise them).
                self.entries
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            })
            .ok_or_else(|| format!("brak {name} w pliku"))?;
        let b = self.bytes;
        let broken = || format!("uszkodzony wpis {name}");
        if u32_at(b, e.offset) != Some(0x0403_4b50) {
            return Err(broken());
        }
        let name_len = u16_at(b, e.offset + 26).ok_or_else(broken)? as usize;
        let extra = u16_at(b, e.offset + 28).ok_or_else(broken)? as usize;
        let start = e.offset + 30 + name_len + extra;
        let raw = b.get(start..start + e.compressed).ok_or_else(broken)?;
        match e.method {
            0 => Ok(raw.to_vec()),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, MAX_ENTRY.max(e.size)).map_err(|_| broken()),
            m => Err(format!("nieobsługiwana kompresja ({m}) wpisu {name}")),
        }
    }

    fn text(&self, name: &str) -> Result<String, String> {
        let data = self.data(name)?;
        let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data);
        Ok(String::from_utf8_lossy(data).into_owned())
    }
}

// ---------------------------------------------------------------- xml

/// One piece of an XML document: a start tag (with its attribute text), an end tag or text.
#[derive(Debug, PartialEq)]
enum Token<'a> {
    Start { name: &'a str, attrs: &'a str, empty: bool },
    End(&'a str),
    Text(&'a str),
}

/// A tag's name without its namespace prefix ("x:row" → "row").
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The document's tokens; declarations, comments and processing instructions are skipped, CDATA
/// sections come as text.
fn tokens(xml: &str) -> impl Iterator<Item = Token<'_>> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        loop {
            if rest.is_empty() {
                return None;
            }
            if !rest.starts_with('<') {
                let end = rest.find('<').unwrap_or(rest.len());
                let (text, tail) = rest.split_at(end);
                rest = tail;
                return Some(Token::Text(text));
            }
            if let Some(tail) = rest.strip_prefix("<![CDATA[") {
                let end = tail.find("]]>").unwrap_or(tail.len());
                let text = &tail[..end];
                rest = tail.get(end + 3..).unwrap_or("");
                return Some(Token::Text(text));
            }
            if let Some(tail) = rest.strip_prefix("<!--") {
                rest = tail.find("-->").map_or("", |e| &tail[e + 3..]);
                continue;
            }
            if rest.starts_with("<?") || rest.starts_with("<!") {
                rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
                continue;
            }
            // A tag: '>' inside a quoted attribute value does not end it.
            let mut quote = None;
            let mut end = None;
            for (i, c) in rest.char_indices().skip(1) {
                match (quote, c) {
                    (None, '"' | '\'') => quote = Some(c),
                    (Some(q), c) if c == q => quote = None,
                    (None, '>') => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end.unwrap_or(rest.len());
            let inner = &rest[1..end.min(rest.len())];
            rest = rest.get(end + 1..).unwrap_or("");
            if let Some(name) = inner.strip_prefix('/') {
                return Some(Token::End(local(name.trim())));
            }
            let empty = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let split = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
            let (name, attrs) = inner.split_at(split);
            return Some(Token::Start {
                name: local(name),
                attrs,
                empty,
            });
        }
    })
}

/// An attribute's unescaped value from a start tag's attribute text (prefix ignored: "r:id" is "id").
fn attr<'a>(attrs: &'a str, want: &str) -> Option<std::borrow::Cow<'a, str>> {
    let mut rest = attrs;
    loop {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let key = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let q = after.chars().next()?;
        if q != '"' && q != '\'' {
            return None;
        }
        let close = after[1..].find(q)? + 1;
        let value = &after[1..close];
        if local(key) == want {
            return Some(unescape(value));
        }
        rest = &after[close + 1..];
    }
}

/// The attribute texts of every `name` element.
fn elements<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    tokens(xml)
        .filter_map(|t| match t {
            Token::Start { name: n, attrs, .. } if n == name => Some(attrs),
            _ => None,
        })
        .collect()
}

/// XML's five entities and numeric references.
fn unescape(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('&') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let ch = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// The shared string table: each `<si>` as its text (rich-text runs joined, phonetic runs left out).
fn shared_strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    let mut in_t = false;
    let mut in_phonetic = false;
    for t in tokens(xml) {
        match t {
            Token::Start { name: "si", empty, .. } => {
                if empty {
                    out.push(String::new());
                } else {
                    current = Some(String::new());
                }
            }
            Token::End("si") => out.push(current.take().unwrap_or_default()),
            Token::Start { name: "rPh", empty, .. } => in_phonetic = !empty,
            Token::End("rPh") => in_phonetic = false,
            Token::Start { name: "t", empty, .. } => in_t = !empty,
            Token::End("t") => in_t = false,
            Token::Text(text) if in_t && !in_phonetic => {
                if let Some(c) = current.as_mut() {
                    c.push_str(&unescape(text));
                }
            }
            _ => {}
        }
    }
    out
}

/// A cell reference's zero-based column ("A1" → 0, "AB12" → 27).
fn column_of(reference: &str) -> Option<usize> {
    let letters: Vec<u8> = reference.bytes().take_while(u8::is_ascii_alphabetic).collect();
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let n = letters
        .iter()
        .fold(0usize, |n, b| n * 26 + (b.to_ascii_uppercase() - b'A') as usize + 1);
    Some(n - 1)
}

/// A cell reference's zero-based row ("B7" → 6).
fn row_of(reference: &str) -> Option<usize> {
    let digits = reference.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    digits.parse::<usize>().ok().filter(|r| *r > 0).map(|r| r - 1)
}

/// A sheet's rows of cells.
fn sheet_rows(xml: &str, shared: &[String]) -> Vec<Vec<Cell>> {
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut row: Option<usize> = None;
    let mut col = 0usize;
    // The open cell: its column and type, and the text of its <v> or inline <t>.
    let mut cell: Option<(usize, String)> = None;
    let mut value = String::new();
    let mut reading = false;
    let put = |rows: &mut Vec<Vec<Cell>>, r: usize, c: usize, v: Cell| {
        if r >= MAX_ROWS || c >= MAX_COLS || v == Cell::Empty {
            return;
        }
        if rows.len() <= r {
            rows.resize_with(r + 1, Vec::new);
        }
        let line = &mut rows[r];
        if line.len() <= c {
            line.resize(c + 1, Cell::Empty);
        }
        line[c] = v;
    };
    for t in tokens(xml) {
        match t {
            Token::Start {
                name: "row",
                attrs,
                empty,
            } => {
                let next = row.map_or(0, |r| r + 1);
                let r = attr(attrs, "r")
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|r| *r > 0)
                    .map_or(next, |r| r - 1);
                row = Some(r);
                col = 0;
                if empty {
                    continue;
                }
            }
            Token::Start {
                name: "c",
                attrs,
                empty,
            } => {
                let reference = attr(attrs, "r");
                let c = reference.as_deref().and_then(column_of).unwrap_or(col);
                if let Some(r) = reference.as_deref().and_then(row_of) {
                    row = Some(r);
                }
                col = c + 1;
                let kind = attr(attrs, "t").map(|t| t.into_owned()).unwrap_or_default();
                value.clear();
                if empty {
                    cell = None;
                } else {
                    cell = Some((c, kind));
                }
            }
            Token::Start {
                name: "v" | "t", empty, ..
            } if cell.is_some() => reading = !empty,
            Token::End("v" | "t") => reading = false,
            Token::Text(text) if reading => value.push_str(&unescape(text)),
            Token::End("c") => {
                if let (Some((c, kind)), Some(r)) = (cell.take(), row) {
                    let v = match kind.as_str() {
                        "s" => value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i))
                            .map_or(Cell::Empty, |s| Cell::Text(s.clone())),
                        "inlineStr" | "str" | "d" => Cell::Text(value.clone()),
                        "b" => Cell::Bool(value.trim() == "1"),
                        "e" => Cell::Empty,
                        _ => value
                            .trim()
                            .parse::<f64>()
                            .map_or_else(|_| Cell::Text(value.clone()), Cell::Num),
                    };
                    put(&mut rows, r, c, v);
                }
                reading = false;
            }
            _ => {}
        }
    }
    rows
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
pub mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A zip of `files`, deflated (as Excel writes it), for the tests.
    pub fn zip(files: &[(&str, String)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, content) in files {
            let data = content.as_bytes();
            let packed = miniz_oxide::deflate::compress_to_vec(data, 6);
            let offset = out.len() as u32;
            let crc = crc32(data);
            let header = |sig: u32, central_entry: bool| {
                let mut h = Vec::new();
                h.extend(sig.to_le_bytes());
                if central_entry {
                    h.extend(20u16.to_le_bytes());
                }
                h.extend(20u16.to_le_bytes());
                h.extend(0u16.to_le_bytes());
                h.extend(8u16.to_le_bytes());
                h.extend(0u32.to_le_bytes());
                h.extend(crc.to_le_bytes());
                h.extend((packed.len() as u32).to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((name.len() as u16).to_le_bytes());
                h.extend(0u16.to_le_bytes());
                if central_entry {
                    h.extend(0u16.to_le_bytes());
                    h.extend(0u16.to_le_bytes());
                    h.extend(0u16.to_le_bytes());
                    h.extend(0u32.to_le_bytes());
                    h.extend(offset.to_le_bytes());
                }
                h.extend(name.as_bytes());
                h
            };
            out.extend(header(0x0403_4b50, false));
            out.extend(&packed);
            central.extend(header(0x0201_4b50, true));
        }
        let cd_offset = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn col_name(mut c: usize) -> String {
        let mut s = Vec::new();
        loop {
            s.push(b'A' + (c % 26) as u8);
            if c < 26 {
                break;
            }
            c = c / 26 - 1;
        }
        s.reverse();
        String::from_utf8(s).unwrap()
    }

    /// A workbook of `sheets` (name, rows of cells), strings shared as Excel stores them.
    pub fn workbook(sheets: &[(&str, Vec<Vec<Cell>>)]) -> Vec<u8> {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let mut strings: Vec<String> = Vec::new();
        let mut files: Vec<(String, String)> = Vec::new();
        let mut list = String::new();
        let mut rels = String::new();
        for (i, (name, rows)) in sheets.iter().enumerate() {
            let mut data = String::new();
            for (r, row) in rows.iter().enumerate() {
                data.push_str(&format!("<row r=\"{}\">", r + 1));
                for (c, cell) in row.iter().enumerate() {
                    let at = format!("{}{}", col_name(c), r + 1);
                    match cell {
                        Cell::Empty => {}
                        Cell::Num(n) => data.push_str(&format!("<c r=\"{at}\" s=\"1\"><v>{n}</v></c>")),
                        Cell::Bool(b) => data.push_str(&format!("<c r=\"{at}\" t=\"b\"><v>{}</v></c>", *b as u8)),
                        Cell::Text(t) => {
                            let k = strings.iter().position(|s| s == t).unwrap_or_else(|| {
                                strings.push(t.clone());
                                strings.len() - 1
                            });
                            data.push_str(&format!("<c r=\"{at}\" t=\"s\"><v>{k}</v></c>"));
                        }
                    }
                }
                data.push_str("</row>");
            }
            files.push((
                format!("xl/worksheets/sheet{}.xml", i + 1),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{data}</sheetData></worksheet>"
                ),
            ));
            list.push_str(&format!(
                "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
                esc(name),
                i + 1,
                i + 1
            ));
            rels.push_str(&format!(
                "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
                i + 1,
                i + 1
            ));
        }
        let shared = strings
            .iter()
            .map(|s| format!("<si><t xml:space=\"preserve\">{}</t></si>", esc(s)))
            .collect::<String>();
        let mut all: Vec<(&str, String)> = vec![
            ("[Content_Types].xml", "<Types/>".into()),
            (
                "xl/workbook.xml",
                format!(
                    "<workbook xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{list}</sheets></workbook>"
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                format!("<Relationships>{rels}</Relationships>"),
            ),
            ("xl/sharedStrings.xml", format!("<sst>{shared}</sst>")),
        ];
        for (n, c) in &files {
            all.push((n.as_str(), c.clone()));
        }
        zip(&all)
    }

    #[test]
    fn reads_sheets_strings_and_numbers() {
        let t = |s: &str| Cell::Text(s.into());
        let book = workbook(&[
            (
                "First",
                vec![vec![t("Name"), t("Value")], vec![t("a & b"), Cell::Num(1.5)]],
            ),
            (
                "Second",
                vec![vec![], vec![Cell::Empty, Cell::Num(45425.5), Cell::Bool(true)]],
            ),
        ]);
        let sheets = parse(&book).unwrap();
        assert_eq!(sheets.len(), 2);
        assert_eq!(sheets[0].name, "First");
        assert_eq!(sheets[0].cell(1, 0), &t("a & b"));
        assert_eq!(sheets[0].cell(1, 1), &Cell::Num(1.5));
        assert_eq!(sheets[1].name, "Second");
        assert_eq!(sheets[1].cell(1, 1), &Cell::Num(45425.5));
        assert_eq!(sheets[1].cell(1, 2), &Cell::Bool(true));
        assert_eq!(sheets[1].cell(0, 0), &Cell::Empty);
        assert!(parse(b"not a zip at all, just some text bytes").is_err());
    }

    #[test]
    fn xml_pieces() {
        assert_eq!(column_of("A1"), Some(0));
        assert_eq!(column_of("Z9"), Some(25));
        assert_eq!(column_of("AB12"), Some(27));
        assert_eq!(row_of("B7"), Some(6));
        assert_eq!(
            unescape("a &lt;b&gt; &amp; &#65;&#x42; &bogus; &"),
            "a <b> & AB &bogus; &"
        );
        assert_eq!(
            attr(r#" name="Open &amp; Closed" r:id='rId3'"#, "id").as_deref(),
            Some("rId3")
        );
        assert_eq!(attr(r#" name="x""#, "id"), None);
        let rich = r#"<sst><si><t>plain</t></si><si><r><rPr><b/></rPr><t>ri</t></r><r><t xml:space="preserve">ch</t></r><rPh><t>ignored</t></rPh></si><si/></sst>"#;
        assert_eq!(shared_strings(rich), vec!["plain", "rich", ""]);
        // Inline strings, formula strings, namespaced tags and cells without references.
        let xml = r#"<x:worksheet><x:sheetData><x:row r="2"><x:c r="B2" t="inlineStr"><x:is><x:t>in</x:t></x:is></x:c><x:c t="str"><x:f>A1</x:f><x:v>calc</x:v></x:c></x:row><x:row><x:c><x:v>7</x:v></x:c></x:row></x:sheetData></x:worksheet>"#;
        let rows = sheet_rows(xml, &[]);
        assert_eq!(rows[1][1], Cell::Text("in".into()));
        assert_eq!(rows[1][2], Cell::Text("calc".into()));
        assert_eq!(rows[2][0], Cell::Num(7.0));
        assert_eq!(sheet_path("/xl/worksheets/a.xml"), "xl/worksheets/a.xml");
        assert_eq!(sheet_path("worksheets/a.xml"), "xl/worksheets/a.xml");
    }
}
