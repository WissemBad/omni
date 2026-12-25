//! The few CSV tables omni writes and reads back (RFC 4180: quotes only where needed, CRLF lines).

use indexmap::IndexMap;

pub type Row = IndexMap<String, String>;

pub fn write(fields: &[&str], rows: &[Row]) -> String {
    let cell = |v: &str| match v.contains([',', '"', '\r', '\n']) {
        true => format!("\"{}\"", v.replace('"', "\"\"")),
        false => v.to_string(),
    };
    let mut out = fields.join(",") + "\r\n";
    for r in rows {
        let cells: Vec<String> = fields
            .iter()
            .map(|f| cell(r.get(*f).map_or("", String::as_str)))
            .collect();
        out += &(cells.join(",") + "\r\n");
    }
    out
}

/// Rows by the names of the first line. Missing cells are empty.
pub fn read(text: &str) -> Vec<Row> {
    let mut lines: Vec<Vec<String>> = Vec::new();
    let (mut line, mut cell, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted || cell.is_empty() => quoted = !quoted,
            ',' if !quoted => line.push(std::mem::take(&mut cell)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                line.push(std::mem::take(&mut cell));
                lines.push(std::mem::take(&mut line));
            }
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !line.is_empty() {
        line.push(cell);
        lines.push(line);
    }
    let mut lines = lines.into_iter().filter(|l| l.len() > 1 || !l[0].is_empty());
    let Some(names) = lines.next() else {
        return Vec::new();
    };
    lines
        .map(|l| {
            names
                .iter()
                .cloned()
                .zip(l.into_iter().chain(std::iter::repeat(String::new())))
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_come_back() {
        let row = |a: &str, b: &str| Row::from_iter([("a".into(), a.into()), ("b".into(), b.into())]);
        let rows = [row("x, \"y\"", "z"), row("", "line\nbreak"), row("é", "")];
        let text = write(&["a", "b"], &rows);
        assert_eq!(text, "a,b\r\n\"x, \"\"y\"\"\",z\r\n,\"line\nbreak\"\r\né,\r\n");
        assert_eq!(read(&text), rows);
        assert_eq!(read("a,b\n1\n"), [row("1", "")]);
    }
}
