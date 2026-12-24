// SPDX-License-Identifier: GPL-3.0-or-later
//! Lossless editor for LARP's `NAME=value` files: `user.env`, `options.ini` and
//! `controls.ini`, and on Linux `launch.ini` and `linux.env`. Lines that are not
//! touched are written back byte for byte: comments, blank lines, spacing, the BOM
//! and each line's own line ending (CRLF or LF) are kept.

use super::replaced::KeptLine;
use std::collections::BTreeMap;

/// How a file treats comments and values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// `user.env`: a line starting with `#` or `;` is a comment, everything after
    /// `=` is the value, taken as written.
    Env,
    /// `options.ini` / `controls.ini`: `;` or `#` starts a comment anywhere on a
    /// line; keys are case-insensitive.
    Ini,
    /// Linux `launch.ini`, as `linux/run.sh` reads it: `;` starts a comment anywhere
    /// on a line (`#` does not), a key is `LARP_` and capitals, and one pair of
    /// quotes around a value is taken off.
    LaunchIni,
    /// Linux `linux.env`, a file the shell reads: `NAME=value` or `export NAME=value`
    /// with the shell's quoting, `#` for comments.
    Shell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyValueFile {
    dialect: Dialect,
    /// Number of leading UTF-8 markers retained verbatim on save.
    bom: usize,
    /// Each line with its own ending.
    lines: Vec<String>,
}

fn split_ending(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

impl KeyValueFile {
    pub fn parse(text: &str, dialect: Dialect) -> Self {
        // The INI readers accept repeated leading markers. Keep the existing
        // single-marker interpretation for files consumed as environment or
        // shell syntax; changing their runtime parsers is not part of this edit.
        let source = match dialect {
            Dialect::Ini | Dialect::LaunchIni => text.trim_start_matches('\u{feff}'),
            Dialect::Env | Dialect::Shell => text.strip_prefix('\u{feff}').unwrap_or(text),
        };
        let bom = (text.len() - source.len()) / '\u{feff}'.len_utf8();
        let lines = source.split_inclusive('\n').map(str::to_owned).collect();
        Self {
            dialect,
            bom,
            lines,
        }
    }

    pub fn load(path: &std::path::Path, dialect: Dialect) -> std::io::Result<Self> {
        match std::fs::read(path) {
            // A file in another encoding (UTF-16, a legacy code page) is not guessed at:
            // the caller must leave it alone rather than write it back damaged.
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Ok(Self::parse(&text, dialect)),
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the file is not UTF-8 text",
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::parse("", dialect)),
            Err(e) => Err(e),
        }
    }

    /// Writes through a temporary file beside the target, then renames it into place.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("launcher-tmp");
        std::fs::write(&tmp, self.to_string())
            .and_then(|_| std::fs::rename(&tmp, path))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&tmp);
            })
    }

    fn same_key(&self, a: &str, b: &str) -> bool {
        match self.dialect {
            Dialect::Ini => a.eq_ignore_ascii_case(b),
            Dialect::Env | Dialect::LaunchIni | Dialect::Shell => a == b,
        }
    }

    /// The value a line's text stands for.
    fn decode(&self, raw: &str) -> String {
        match self.dialect {
            Dialect::Env | Dialect::Ini => unquote(raw).to_owned(),
            // run.sh takes one pair of quotes off and trims what is left.
            Dialect::LaunchIni => unquote(raw).trim().to_owned(),
            Dialect::Shell => {
                shell::word(raw).map_or_else(|| raw.to_owned(), |(_, pieces)| shell::shown(&pieces))
            }
        }
    }

    /// The text to write for a value.
    fn encode(&self, value: &str) -> String {
        match self.dialect {
            // In single quotes the shell takes every character as it is.
            Dialect::Shell => format!("'{}'", value.replace('\'', "'\\''")),
            Dialect::Env | Dialect::Ini | Dialect::LaunchIni => value.to_owned(),
        }
    }

    /// Whether a line of this file can hold `value`: where a `;` or `#` starts a
    /// comment anywhere, a value cannot have one in it.
    pub fn can_hold(&self, value: &str) -> bool {
        !value.contains(['\n', '\r'])
            && match self.dialect {
                Dialect::Ini => !value.contains([';', '#']),
                Dialect::LaunchIni => !value.contains(';'),
                Dialect::Env | Dialect::Shell => true,
            }
    }

    /// For an active `key = value` line: (key, value, byte range of the value in the body).
    fn split_line<'a>(&self, body: &'a str) -> Option<(&'a str, &'a str, std::ops::Range<usize>)> {
        let trimmed = body.trim_start();
        let comment: &[char] = match self.dialect {
            Dialect::Env | Dialect::Ini => &['#', ';'],
            Dialect::LaunchIni => &[';'],
            Dialect::Shell => &['#'],
        };
        if trimmed.is_empty() || trimmed.starts_with(comment) {
            return None;
        }
        if self.dialect == Dialect::Shell {
            return shell_line(body);
        }
        let code_end = match self.dialect {
            Dialect::Env | Dialect::Shell => body.len(),
            Dialect::Ini => body.find([';', '#']).unwrap_or(body.len()),
            Dialect::LaunchIni => body.find(';').unwrap_or(body.len()),
        };
        let eq = body[..code_end].find('=')?;
        let key = body[..eq].trim();
        let named = match self.dialect {
            // Any other name run.sh skips with a warning, so it is not a setting.
            Dialect::LaunchIni => {
                key.starts_with("LARP_")
                    && key
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            }
            Dialect::Env | Dialect::Ini | Dialect::Shell => {
                !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            }
        };
        if !named {
            return None;
        }
        let raw = &body[eq + 1..code_end];
        let lead = raw.len() - raw.trim_start().len();
        let value = raw.trim();
        let start = eq + 1 + lead;
        Some((key, value, start..start + value.len()))
    }

    /// The value of the last active line for `key` (later lines win, as in LARP's launchers).
    pub fn get(&self, key: &str) -> Option<String> {
        self.lines.iter().rev().find_map(|line| {
            let (body, _) = split_ending(line);
            let (k, v, _) = self.split_line(body)?;
            self.same_key(k, key).then(|| self.decode(v))
        })
    }

    /// Every active line for `key` as it is, with its place.
    pub(crate) fn lines_of(&self, key: &str) -> Vec<KeptLine> {
        KeptLine::find(&self.lines, |line| {
            self.split_line(split_ending(line).0)
                .is_some_and(|(k, _, _)| self.same_key(k, key))
        })
    }

    /// Makes `kept` the active lines for `key`.
    pub(crate) fn put_lines(&mut self, key: &str, kept: &[KeptLine]) {
        let now = self.lines_of(key);
        let nl = self.newline();
        KeptLine::put(&mut self.lines, &now, kept, nl);
    }

    pub fn keys(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for line in &self.lines {
            if let Some((k, _, _)) = self.split_line(split_ending(line).0) {
                if !out.iter().any(|o| self.same_key(o, k)) {
                    out.push(k.to_owned());
                }
            }
        }
        out
    }

    fn newline(&self) -> &'static str {
        let crlf = self.lines.iter().filter(|l| l.ends_with("\r\n")).count();
        let lf = self.lines.iter().filter(|l| l.ends_with('\n')).count() - crlf;
        // A file with no line ending yet gets the system's; the Linux files get LF.
        let for_windows = matches!(self.dialect, Dialect::Env | Dialect::Ini) && cfg!(windows);
        if crlf > lf || (crlf == 0 && lf == 0 && for_windows) {
            "\r\n"
        } else {
            "\n"
        }
    }

    /// Sets `key`. An existing line keeps its place, spacing and trailing comment; a new
    /// key goes after a commented-out example of itself when there is one, else at the end.
    pub fn set(&mut self, key: &str, value: &str) {
        assert!(!value.contains(['\n', '\r']), "a value is one line");
        let value = &self.encode(value);
        let mut last = None;
        for (i, line) in self.lines.iter().enumerate() {
            if let Some((k, _, range)) = self.split_line(split_ending(line).0) {
                if self.same_key(k, key) {
                    last = Some((i, range));
                }
            }
        }
        if let Some((i, range)) = last {
            let line = &mut self.lines[i];
            if range.is_empty() && !line[..range.start].ends_with(['=', ' ']) {
                line.insert_str(range.start, value);
            } else {
                line.replace_range(range, value);
            }
            return;
        }
        let nl = self.newline();
        let new_line = match self.dialect {
            Dialect::Env | Dialect::Shell => format!("{key}={value}{nl}"),
            Dialect::Ini | Dialect::LaunchIni => format!("{key} = {value}{nl}"),
        };
        let example = self.lines.iter().rposition(|line| {
            let t = line
                .trim_start()
                .trim_start_matches(['#', ';'])
                .trim_start();
            t.split('=')
                .next()
                .is_some_and(|k| self.same_key(k.trim(), key))
                && t.contains('=')
        });
        match example {
            Some(i) => {
                if !self.lines[i].ends_with('\n') {
                    self.lines[i].push_str(nl);
                }
                self.lines.insert(i + 1, new_line);
            }
            None => {
                if let Some(tail) = self.lines.last_mut() {
                    if !tail.ends_with('\n') {
                        tail.push_str(nl);
                    }
                }
                self.lines.push(new_line);
            }
        }
    }

    /// Removes every active line for `key`. Returns whether anything changed.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.lines.len();
        let dialect_self = self.clone();
        self.lines.retain(|line| {
            dialect_self
                .split_line(split_ending(line).0)
                .is_none_or(|(k, _, _)| !dialect_self.same_key(k, key))
        });
        before != self.lines.len()
    }

    /// `Some(value)` sets, `None` removes: the editor's "back to LARP's default".
    pub fn set_or_remove(&mut self, key: &str, value: Option<&str>) {
        match value {
            Some(v) => self.set(key, v),
            None => {
                self.remove(key);
            }
        }
    }
}

impl std::fmt::Display for KeyValueFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for _ in 0..self.bom {
            f.write_str("\u{feff}")?;
        }
        self.lines.iter().try_for_each(|l| f.write_str(l))
    }
}

fn unquote(v: &str) -> &str {
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return &v[1..v.len() - 1];
        }
    }
    v
}

/// An assignment line of a shell file: (name, the value as written, where it is).
fn shell_line(body: &str) -> Option<(&str, &str, std::ops::Range<usize>)> {
    let mut at = body.len() - body.trim_start().len();
    if let Some(rest) = body[at..].strip_prefix("export") {
        let gap = rest.len() - rest.trim_start().len();
        if gap > 0 {
            at += "export".len() + gap;
        }
    }
    let eq = at + body[at..].find('=')?;
    let key = &body[at..eq];
    let named = !key.is_empty()
        && !key.as_bytes()[0].is_ascii_digit()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !named {
        return None;
    }
    let start = eq + 1;
    let end = match shell::word(&body[start..]) {
        Some((used, _)) => start + used,
        None => body.trim_end().len().max(start),
    };
    Some((key, &body[start..end], start..end))
}

/// What a shell file of `NAME=value` lines (LARP's `linux.env`) sets, as far as that
/// can be told without running it. `$NAME`, `${NAME}`, `${NAME:-other}` and a leading
/// `~` are filled in from the lines above and then from `lookup`. A line may set
/// several names. A value only a shell can work out (a command) is left out, and so
/// is what stands behind another command on its line.
pub fn shell_assignments(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let file = KeyValueFile::parse(text, Dialect::Shell);
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for line in &file.lines {
        let mut rest = split_ending(line).0;
        while let Some((key, raw, range)) = file.split_line(rest) {
            match shell::word(raw) {
                Some((_, pieces)) => {
                    let value =
                        shell::value(&pieces, &|n| out.get(n).cloned().or_else(|| lookup(n)));
                    out.insert(key.to_owned(), value);
                }
                None => {
                    out.remove(key);
                }
            }
            rest = rest[range.end..].trim_start_matches([' ', '\t', ';']);
        }
    }
    out
}

/// Just enough of a shell's rules for one word to read `linux.env` without running it.
mod shell {
    #[derive(Debug, PartialEq, Eq)]
    pub enum Piece {
        Text(String),
        Var(String),
        /// `${name:-other}`: `other` where the name is not set or empty.
        VarOr(String, Vec<Piece>),
    }

    type Chars<'a> = std::iter::Peekable<std::str::CharIndices<'a>>;

    fn push(out: &mut Vec<Piece>, c: char) {
        match out.last_mut() {
            Some(Piece::Text(text)) => text.push(c),
            _ => out.push(Piece::Text(c.to_string())),
        }
    }

    /// After a `'`: everything up to the next one, as it is.
    fn single_quoted(chars: &mut Chars, out: &mut Vec<Piece>) -> Option<()> {
        loop {
            match chars.next()?.1 {
                '\'' => return Some(()),
                c => push(out, c),
            }
        }
    }

    /// After a `"`: up to the next one, with variables and the escapes that count there.
    fn double_quoted(chars: &mut Chars, out: &mut Vec<Piece>) -> Option<()> {
        loop {
            match chars.next()?.1 {
                '"' => return Some(()),
                '\\' => match chars.next()?.1 {
                    c @ ('"' | '\\' | '$' | '`') => push(out, c),
                    c => {
                        push(out, '\\');
                        push(out, c);
                    }
                },
                '$' => var(chars, out, true)?,
                '`' => return None,
                c => push(out, c),
            }
        }
    }

    /// After `${name:-`: what stands for the name, up to the `}` that ends it.
    /// `quoted`: the whole is inside double quotes, where a `~` is just that.
    fn other(chars: &mut Chars, quoted: bool) -> Option<Vec<Piece>> {
        let mut out = Vec::new();
        let mut first = true;
        loop {
            match chars.next()?.1 {
                '}' => return Some(out),
                '$' => var(chars, &mut out, quoted)?,
                '`' => return None,
                // Quotes inside quotes, and an escape there, are rare: left to a shell.
                '"' | '\'' | '\\' if quoted => return None,
                '"' => double_quoted(chars, &mut out)?,
                '\'' => single_quoted(chars, &mut out)?,
                '\\' => push(&mut out, chars.next()?.1),
                '~' if first
                    && !quoted
                    && chars.peek().is_some_and(|(_, next)| "/}".contains(*next)) =>
                {
                    out.push(Piece::Var("HOME".to_owned()));
                }
                c => push(&mut out, c),
            }
            first = false;
        }
    }

    /// After a `$`: a variable's name, or the `$` itself when none follows. `None`
    /// for what only a shell can work out: `$(...)`, `${name:?}`, `$1`.
    fn var(chars: &mut Chars, out: &mut Vec<Piece>, quoted: bool) -> Option<()> {
        let in_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        match chars.peek().map(|(_, c)| *c) {
            Some('{') => {
                chars.next();
                let mut name = String::new();
                let instead = loop {
                    match chars.next()?.1 {
                        '}' => break None,
                        ':' if chars.next()?.1 == '-' => break Some(other(chars, quoted)?),
                        c if in_name(c) => name.push(c),
                        _ => return None,
                    }
                };
                if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
                    return None;
                }
                out.push(match instead {
                    Some(other) => Piece::VarOr(name, other),
                    None => Piece::Var(name),
                });
            }
            Some(c) if c.is_ascii_digit() || "(?$!#@*-".contains(c) => return None,
            Some(c) if in_name(c) => {
                let mut name = String::new();
                while let Some((_, c)) = chars.peek().copied().filter(|(_, c)| in_name(*c)) {
                    name.push(c);
                    chars.next();
                }
                out.push(Piece::Var(name));
            }
            _ => push(out, '$'),
        }
        Some(())
    }

    /// The word at the start of `s`: how many bytes it takes, and what it is made of.
    /// `None` when it holds something only a shell can work out or a quote is open.
    pub fn word(s: &str) -> Option<(usize, Vec<Piece>)> {
        let mut out = Vec::new();
        let mut chars: Chars = s.char_indices().peekable();
        let mut end = s.len();
        let mut first = true;
        while let Some((i, c)) = chars.next() {
            match c {
                c if c.is_whitespace() || ";&|<>()".contains(c) => {
                    end = i;
                    break;
                }
                '\'' => single_quoted(&mut chars, &mut out)?,
                '"' => double_quoted(&mut chars, &mut out)?,
                '\\' => push(&mut out, chars.next()?.1),
                '$' => var(&mut chars, &mut out, false)?,
                '`' => return None,
                '~' if first
                    && chars
                        .peek()
                        .is_none_or(|(_, next)| *next == '/' || next.is_whitespace()) =>
                {
                    out.push(Piece::Var("HOME".to_owned()));
                }
                c => push(&mut out, c),
            }
            first = false;
        }
        Some((end, out))
    }

    /// The word as it reads, each variable left as `$NAME`.
    pub fn shown(pieces: &[Piece]) -> String {
        pieces
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => text.clone(),
                Piece::Var(name) => format!("${name}"),
                Piece::VarOr(name, other) => format!("${{{name}:-{}}}", shown(other)),
            })
            .collect()
    }

    /// The word with each variable looked up; one that is not set is empty, as in a shell.
    pub fn value(pieces: &[Piece], lookup: &dyn Fn(&str) -> Option<String>) -> String {
        pieces
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => text.clone(),
                Piece::Var(name) => lookup(name).unwrap_or_default(),
                Piece::VarOr(name, other) => lookup(name)
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| value(other, lookup)),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: &str = "# My settings\r\n# LARP_HDR=1\r\nLARP_FRAME_GENERATION=2x\r\n\r\n; note\r\nLARP_REFLEX = boost\r\nLARP_DLSS_PATH=\"D:\\My Tools\\dlss\"\r\n";

    #[test]
    fn untouched_file_round_trips_byte_for_byte() {
        for text in [
            ENV,
            "a=1\nb=2",
            "\u{feff}x = 1 ; c\r\n\r\n",
            "\u{feff}\u{feff}x = 1 ; c\r\n\r\n",
            "",
            "\n\n",
            "mixed=1\r\nlf=2\n",
        ] {
            for d in [
                Dialect::Env,
                Dialect::Ini,
                Dialect::LaunchIni,
                Dialect::Shell,
            ] {
                assert_eq!(KeyValueFile::parse(text, d).to_string(), text);
            }
        }
    }

    #[test]
    fn editing_first_ini_key_keeps_every_leading_marker_and_embedded_content() {
        let raw = "\u{feff}\u{feff}LARP_FRAME_RATE = 30\r\nLARP_LANGUAGE = de\u{feff}\n";
        for dialect in [Dialect::Ini, Dialect::LaunchIni] {
            let mut file = KeyValueFile::parse(raw, dialect);
            assert_eq!(file.get("LARP_FRAME_RATE").as_deref(), Some("30"));
            assert_eq!(file.get("LARP_LANGUAGE").as_deref(), Some("de\u{feff}"));
            assert_eq!(file.to_string(), raw);
            file.set("LARP_FRAME_RATE", "60");
            assert_eq!(
                file.to_string(),
                "\u{feff}\u{feff}LARP_FRAME_RATE = 60\r\nLARP_LANGUAGE = de\u{feff}\n"
            );
            assert_eq!(file.get("LARP_FRAME_RATE").as_deref(), Some("60"));
            assert_eq!(
                file.keys()
                    .iter()
                    .filter(|k| *k == "LARP_FRAME_RATE")
                    .count(),
                1
            );
            file.remove("LARP_FRAME_RATE");
            assert_eq!(
                file.to_string(),
                "\u{feff}\u{feff}LARP_LANGUAGE = de\u{feff}\n"
            );
        }
    }

    #[test]
    fn reads_values_as_the_launch_script_does() {
        let f = KeyValueFile::parse(ENV, Dialect::Env);
        assert_eq!(f.get("LARP_FRAME_GENERATION").as_deref(), Some("2x"));
        assert_eq!(f.get("LARP_REFLEX").as_deref(), Some("boost"));
        assert_eq!(
            f.get("LARP_DLSS_PATH").as_deref(),
            Some("D:\\My Tools\\dlss")
        );
        assert_eq!(
            f.get("LARP_HDR"),
            None,
            "a commented-out line is not a setting"
        );
        assert_eq!(f.get("larp_reflex"), None, "env names are case-sensitive");
        assert_eq!(
            f.keys(),
            ["LARP_FRAME_GENERATION", "LARP_REFLEX", "LARP_DLSS_PATH"]
        );
        // In user.env a trailing "# cap" is part of the value, so the editor must not hide it.
        let odd = KeyValueFile::parse("LARP_FRAME_RATE=60 # cap\n", Dialect::Env);
        assert_eq!(odd.get("LARP_FRAME_RATE").as_deref(), Some("60 # cap"));
    }

    #[test]
    fn set_keeps_comments_spacing_and_crlf() {
        let mut f = KeyValueFile::parse(ENV, Dialect::Env);
        f.set("LARP_REFLEX", "on");
        f.set("LARP_HDR", "1");
        f.set("LARP_UPSCALER", "fsr");
        assert_eq!(
            f.to_string(),
            "# My settings\r\n# LARP_HDR=1\r\nLARP_HDR=1\r\nLARP_FRAME_GENERATION=2x\r\n\r\n; note\r\nLARP_REFLEX = on\r\nLARP_DLSS_PATH=\"D:\\My Tools\\dlss\"\r\nLARP_UPSCALER=fsr\r\n"
        );
        assert!(f.remove("LARP_HDR"));
        assert!(!f.remove("LARP_HDR"));
        f.set_or_remove("LARP_UPSCALER", None);
        f.set("LARP_REFLEX", "boost");
        assert_eq!(f.to_string(), ENV);
    }

    #[test]
    fn ini_keeps_inline_comments_and_ignores_case() {
        let text = "; cap\nframe_rate = 60   ; frames\nStream_Budget=default\n";
        let mut f = KeyValueFile::parse(text, Dialect::Ini);
        assert_eq!(f.get("FRAME_RATE").as_deref(), Some("60"));
        f.set("frame_rate", "40");
        f.set("stream_budget", "2000");
        f.set("new_key", "1");
        assert_eq!(
            f.to_string(),
            "; cap\nframe_rate = 40   ; frames\nStream_Budget=2000\nnew_key = 1\n"
        );
    }

    #[test]
    fn launch_ini_is_read_as_the_linux_start_script_reads_it() {
        let text = "\u{feff}; LARP_HDR = 1\n# LARP_REFLEX = on\nLARP_HDR = 1 ; note\r\nLARP_LANGUAGE = \"fr\"\nLARP_RESOLUTION=' 1440p '\nlarp_log = x\nNOT_LARP = 1\nLARP_UPSCALER = dlss\nLARP_UPSCALER = fsr\n";
        let mut f = KeyValueFile::parse(text, Dialect::LaunchIni);
        assert_eq!(
            f.get("LARP_HDR").as_deref(),
            Some("1"),
            "a ; ends the value"
        );
        assert_eq!(f.get("LARP_LANGUAGE").as_deref(), Some("fr"));
        assert_eq!(f.get("LARP_RESOLUTION").as_deref(), Some("1440p"));
        assert_eq!(f.get("LARP_UPSCALER").as_deref(), Some("fsr"));
        assert_eq!(f.get("LARP_REFLEX"), None, "a # line sets nothing");
        assert_eq!(f.get("larp_log"), None, "names are capitals");
        assert_eq!(f.get("NOT_LARP"), None, "only LARP_ names are read");
        assert_eq!(
            f.keys(),
            [
                "LARP_HDR",
                "LARP_LANGUAGE",
                "LARP_RESOLUTION",
                "LARP_UPSCALER"
            ]
        );
        assert!(f.can_hold("1440p") && !f.can_hold("a;b"));
        f.set("LARP_HDR", "0");
        f.set("LARP_LANGUAGE", "de");
        f.set("LARP_REFLEX", "boost");
        assert_eq!(
            f.to_string(),
            "\u{feff}; LARP_HDR = 1\n# LARP_REFLEX = on\nLARP_REFLEX = boost\nLARP_HDR = 0 ; note\r\nLARP_LANGUAGE = de\nLARP_RESOLUTION=' 1440p '\nlarp_log = x\nNOT_LARP = 1\nLARP_UPSCALER = dlss\nLARP_UPSCALER = fsr\n"
        );
        // A new file is written with LF on every system: a shell script reads it.
        let mut new = KeyValueFile::parse("", Dialect::LaunchIni);
        new.set("LARP_HDR", "1");
        assert_eq!(new.to_string(), "LARP_HDR = 1\n");
    }

    #[test]
    fn a_shell_file_is_read_without_running_it() {
        let text = "# folders\nexport LARP_HOME=\"$HOME/larp data\"  # mine\nLARP_LINUX_CACHE='/fast disk/cache'\nWINEPREFIX=~/prefix\nLARP_LINUX_LOG=$LARP_HOME/play.log\nPROTONPATH=$(find-proton)\nLARP_DLSS_PATH=${X:?}\nGAMEID=umu-1 other words\nif [ -n \"$A\" ]; then B=1; fi\n";
        let home = |name: &str| (name == "HOME").then(|| "/home/me".to_owned());
        let set = shell_assignments(text, &home);
        let get = |name: &str| set.get(name).map(String::as_str);
        assert_eq!(get("LARP_HOME"), Some("/home/me/larp data"));
        assert_eq!(get("LARP_LINUX_CACHE"), Some("/fast disk/cache"));
        assert_eq!(get("WINEPREFIX"), Some("/home/me/prefix"));
        assert_eq!(
            get("LARP_LINUX_LOG"),
            Some("/home/me/larp data/play.log"),
            "a name set higher up in the file is known"
        );
        assert_eq!(get("GAMEID"), Some("umu-1"), "a value is one word");
        assert_eq!(get("PROTONPATH"), None, "a command is not run");
        assert_eq!(get("LARP_DLSS_PATH"), None);
        assert_eq!(set.len(), 5, "{set:?}");

        // The editor changes one value and keeps the rest of the line.
        let mut f = KeyValueFile::parse(text, Dialect::Shell);
        assert_eq!(f.get("LARP_HOME").as_deref(), Some("$HOME/larp data"));
        assert_eq!(
            f.get("LARP_LINUX_CACHE").as_deref(),
            Some("/fast disk/cache")
        );
        f.set("LARP_HOME", "/games/it's here");
        f.set("LARP_DATA_DIR", "Z:\\home\\me\\saves");
        assert_eq!(
            f.to_string(),
            text.replace("\"$HOME/larp data\"", "'/games/it'\\''s here'")
                + "LARP_DATA_DIR='Z:\\home\\me\\saves'\n"
        );
        assert_eq!(f.get("LARP_HOME").as_deref(), Some("/games/it's here"));
        assert_eq!(
            f.get("LARP_DATA_DIR").as_deref(),
            Some("Z:\\home\\me\\saves")
        );
        assert!(f.remove("LARP_DATA_DIR") && !f.remove("LARP_DATA_DIR"));
    }

    /// A line of `linux.env`, and what a shell has for `A` and `B` after it.
    const SHELL_LINES: &[(&str, Option<&str>, Option<&str>)] = &[
        ("A=${NONE:-/opt}", Some("/opt"), None),
        (
            "A=\"${NONE:-$HOME/.cache}/larp\"",
            Some("/home/me/.cache/larp"),
            None,
        ),
        (
            "A=\"${NONE:-${NOR_THIS:-$HOME}/x}/y\"",
            Some("/home/me/x/y"),
            None,
        ),
        ("A=\"${SET:-/opt}/larp\"", Some("/set/larp"), None),
        ("A=${EMPTY:-/opt}", Some("/opt"), None),
        ("A=${NONE:-}", Some(""), None),
        ("A=${NONE:-~/x}", Some("/home/me/x"), None),
        ("A=\"${NONE:-~/x}\"", Some("~/x"), None),
        (
            "A=${NONE:-'/my games'/\"$SET\"}",
            Some("/my games//set"),
            None,
        ),
        ("A=${A:-/first}; A=${A:-/second}", Some("/first"), None),
        ("export A=/a B=/b", Some("/a"), Some("/b")),
        (
            "A=/a B=\"$HOME/b c\" # both",
            Some("/a"),
            Some("/home/me/b c"),
        ),
        ("A=/a; B=$A/b", Some("/a"), Some("/a/b")),
        ("A=/a # B=/b", Some("/a"), None),
        ("A='/a B=/b'", Some("/a B=/b"), None),
    ];

    #[test]
    fn a_shell_line_sets_what_a_shell_makes_of_it() {
        let env = [("HOME", "/home/me"), ("SET", "/set"), ("EMPTY", "")];
        let known = |name: &str| {
            let found = env.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        };
        for &(line, a, b) in SHELL_LINES {
            let set = shell_assignments(line, &known);
            let get = |name: &str| set.get(name).map(String::as_str);
            assert_eq!((get("A"), get("B")), (a, b), "{line}");
            // The table itself is checked where there is a shell to ask.
            if cfg!(target_os = "linux") {
                let script = format!("{line}\nprintf '%s|%s' \"${{A-unset}}\" \"${{B-unset}}\"");
                let out = std::process::Command::new("bash")
                    .args(["--norc", "-c", &script])
                    .env_clear()
                    .envs(env)
                    .output()
                    .unwrap();
                let want = format!("{}|{}", a.unwrap_or("unset"), b.unwrap_or("unset"));
                assert_eq!(String::from_utf8_lossy(&out.stdout), want, "bash: {line}");
            }
        }
        // What only a shell can work out is not guessed at, nor is what follows it.
        for line in [
            "A=$(pwd) B=/b",
            "A=${NONE:-$(pwd)}",
            "A=${NONE:-`pwd`}",
            "A=${NONE:=/opt}",
            "A=${NONE:-/open",
            "A=\"${NONE:-it's}\"",
            "true && A=/a",
        ] {
            assert!(shell_assignments(line, &known).is_empty(), "{line}");
        }
    }

    #[test]
    fn a_value_with_a_fallback_is_shown_and_replaced_as_a_whole() {
        let text = "A=\"${B:-$HOME/x}/y\" # mine\n";
        let mut f = KeyValueFile::parse(text, Dialect::Shell);
        assert_eq!(f.get("A").as_deref(), Some("${B:-$HOME/x}/y"));
        f.set("A", "/z");
        assert_eq!(f.to_string(), "A='/z' # mine\n");
    }

    #[test]
    fn appends_to_a_file_without_a_final_newline_and_fills_empty_values() {
        let mut f = KeyValueFile::parse("a=1", Dialect::Env);
        f.set("b", "2");
        // A file with no line ending at all gets the system's.
        let nl = if cfg!(windows) { "\r\n" } else { "\n" };
        assert_eq!(f.to_string(), format!("a=1{nl}b=2{nl}"));
        let mut g = KeyValueFile::parse("a=\r\nb = \r\n", Dialect::Env);
        g.set("a", "x");
        g.set("b", "y");
        assert_eq!(g.to_string(), "a=x\r\nb = y\r\n");
    }

    #[test]
    fn saves_and_loads_from_disk() {
        let dir = std::env::temp_dir().join(format!("lcl-ini-{}", std::process::id()));
        let path = dir.join("user.env");
        let mut f = KeyValueFile::load(&path, Dialect::Env).unwrap();
        f.set("LARP_HDR", "1");
        f.save(&path).unwrap();
        assert_eq!(
            KeyValueFile::load(&path, Dialect::Env)
                .unwrap()
                .get("LARP_HDR")
                .as_deref(),
            Some("1")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_in_another_encoding_is_refused_not_rewritten() {
        let dir = crate::core::ziputil::temp_dir("ini-enc");
        let path = dir.join("controls.ini");
        // UTF-16 with a byte-order mark, as some editors save.
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                "profile = classic\r\n"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        std::fs::write(&path, &utf16).unwrap();
        assert_eq!(
            KeyValueFile::load(&path, Dialect::Ini).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(&path).unwrap(), utf16);
        assert!(
            KeyValueFile::load(&dir.join("absent.ini"), Dialect::Ini)
                .unwrap()
                .keys()
                .is_empty(),
            "a missing file is an empty one"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
