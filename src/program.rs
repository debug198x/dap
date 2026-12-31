//! What the assembler recorded about the program: where each source line and
//! each name is.

use std::collections::BTreeMap;
use std::path::Path;

use debug198x::{DebugInfo, FORMAT, FORMAT_VERSION, SymbolKind};

#[derive(Debug)]
pub struct Program {
    info: DebugInfo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub file: String,
    pub line: u32,
    /// The first address and the length of the bytes that this line made.
    pub start: u16,
    pub length: u64,
}

impl Program {
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("Cannot read the symbols {}: {error}", path.display()))?;
        Self::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let info = DebugInfo::read(text).map_err(|error| error.to_string())?;
        if info.header.tool.is_empty()
            || info.header.format != FORMAT
            || info.header.format_version != FORMAT_VERSION
        {
            return Err(format!("not a {FORMAT} {FORMAT_VERSION} file"));
        }
        if info.header.cpu != "z80" {
            return Err(format!(
                "this version debugs only the z80, and the program is for the {}",
                info.header.cpu
            ));
        }
        if let Some(section) = info
            .sections
            .iter()
            .find(|section| section.base.is_none() || section.space.is_some())
        {
            return Err(format!(
                "this version needs every section at a fixed address, and {} is not",
                section.name
            ));
        }
        Ok(Self { info })
    }

    fn address(&self, section: u32, offset: u64) -> Option<u16> {
        let section = self.info.sections.iter().find(|s| s.id == section)?;
        u16::try_from(section.base?.checked_add(offset)?).ok()
    }

    /// The source line at an address. The ROM and the screen have none.
    pub fn place(&self, address: u16) -> Option<Place> {
        let span = self.info.line_at(address.into(), None)?;
        Some(Place {
            file: span.file.clone(),
            line: span.line,
            start: self.address(span.section, span.offset)?,
            length: span.length,
        })
    }

    /// The source files, as the assembler was given them.
    pub fn files(&self) -> &[String] {
        &self.info.header.sources
    }

    /// Where to stop for a breakpoint on `line`: the line itself or, if it made
    /// no bytes, the next that did. A line used more than once, such as one in a
    /// macro, has an address for each use.
    pub fn stops(&self, file: &str, line: u32) -> Option<(u32, Vec<u16>)> {
        let mut lines: BTreeMap<u32, Vec<(u16, u64)>> = BTreeMap::new();
        for span in &self.info.lines {
            if span.file == file
                && span.line >= line
                && span.length > 0
                && let Some(start) = self.address(span.section, span.offset)
            {
                lines
                    .entry(span.line)
                    .or_default()
                    .push((start, span.length));
            }
        }
        let (line, mut spans) = lines.pop_first()?;
        spans.sort_unstable();
        let mut end = None;
        let mut starts = Vec::new();
        for (start, length) in spans {
            // Spans that touch are one use of the line.
            if end != Some(u64::from(start)) {
                starts.push(start);
            }
            end = Some(u64::from(start) + length);
        }
        Some((line, starts))
    }

    pub fn symbol(&self, name: &str) -> Option<Symbol> {
        let symbol = self.info.symbols.iter().find(|s| s.name == name)?;
        Some(match symbol.kind {
            SymbolKind::Const { value } => Symbol::Constant(value),
            SymbolKind::Label {
                section, offset, ..
            }
            | SymbolKind::Entry {
                section, offset, ..
            } => Symbol::Address(self.address(section, offset)?),
        })
    }

    /// The nearest label at or before an address that has source.
    pub fn routine(&self, address: u16) -> Option<&str> {
        self.place(address)?;
        self.info
            .symbols
            .iter()
            .filter_map(|symbol| match symbol.kind {
                SymbolKind::Label {
                    section, offset, ..
                } => Some((self.address(section, offset)?, symbol.name.as_str())),
                _ => None,
            })
            .filter(|(start, _)| *start <= address)
            .max_by_key(|(start, _)| *start)
            .map(|(_, name)| name)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Symbol {
    Address(u16),
    Constant(u64),
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"t":"header","format":"debug198x","format_version":"0.1","tool":"asm198x","tool_version":"0","cpu":"z80","dialect":"pasmonext","sources":["a.asm","b.inc"]}"#;
    const SECTION: &str = r#"{"t":"section","id":0,"name":"code","base":32768}"#;

    fn program(rows: &[&str]) -> Program {
        Program::parse(&[&[HEADER, SECTION], rows].concat().join("\n")).unwrap()
    }

    fn span(file: &str, line: u32, offset: u64, length: u64) -> String {
        format!(
            r#"{{"t":"line","file":"{file}","line":{line},"section":0,"offset":{offset},"length":{length}}}"#
        )
    }

    #[test]
    fn a_breakpoint_moves_to_the_next_line_with_code_in_its_own_file() {
        let rows = [
            span("a.asm", 3, 0, 2),
            span("a.asm", 7, 4, 1),
            span("b.inc", 4, 2, 2),
        ];
        let program = program(&rows.each_ref().map(String::as_str));
        assert_eq!(program.stops("a.asm", 3), Some((3, vec![0x8000])));
        assert_eq!(program.stops("a.asm", 4), Some((7, vec![0x8004])));
        assert_eq!(program.stops("a.asm", 8), None);
        assert_eq!(program.stops("c.asm", 1), None);
    }

    #[test]
    fn a_line_stops_once_for_each_use() {
        let rows = [
            span("a.asm", 3, 0, 1),
            span("a.asm", 3, 1, 2),
            span("a.asm", 3, 8, 1),
        ];
        let program = program(&rows.each_ref().map(String::as_str));
        assert_eq!(program.stops("a.asm", 3), Some((3, vec![0x8000, 0x8008])));
    }

    #[test]
    fn names_and_places() {
        let program = program(&[
            &span("a.asm", 3, 0, 2),
            r#"{"t":"symbol","name":"start","kind":"label","section":0,"offset":0}"#,
            r#"{"t":"symbol","name":"later","kind":"label","section":0,"offset":9}"#,
            r#"{"t":"symbol","name":"limit","kind":"const","value":16}"#,
        ]);
        assert_eq!(program.symbol("later"), Some(Symbol::Address(0x8009)));
        assert_eq!(program.symbol("limit"), Some(Symbol::Constant(16)));
        assert_eq!(program.symbol("nothing"), None);
        assert_eq!(program.routine(0x8001), Some("start"));
        assert_eq!(program.routine(0x0038), None);
        assert_eq!(program.place(0x8002), None);
    }

    #[test]
    fn programs_that_would_mislead_are_refused() {
        for (text, reason) in [
            (HEADER.replace("z80", "6502"), "only the z80"),
            (HEADER.replace("0.1", "9"), "not a debug198x"),
            ("{}".to_owned(), "not a debug198x"),
            (
                format!(r#"{HEADER}{}{{"t":"section","id":1,"name":"bank"}}"#, "\n"),
                "fixed address",
            ),
        ] {
            let error = Program::parse(&text).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }
}
