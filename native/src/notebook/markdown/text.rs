//! jupytext 1.19.6 `md:markdown` cells: `MarkdownCellReader` and `MarkdownCellExporter`.
use super::{R, Unsupported, filter_metadata, unsupported, yaml};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

const JUPYTER_LANGUAGES: &[&str] = &[
    "R",
    "bash",
    "c#",
    "c++",
    "clojure",
    "coconut",
    "cs",
    "csharp",
    "cython",
    "f#",
    "fs",
    "fsharp",
    "gnuplot",
    "go",
    "groovy",
    "haskell",
    "html",
    "idl",
    "java",
    "javascript",
    "jenner",
    "js",
    "julia",
    "latex",
    "logtalk",
    "lua",
    "markdown",
    "matlab",
    "maxima",
    "ocaml",
    "octave",
    "perl",
    "powershell",
    "pypy",
    "python",
    "python2",
    "python3",
    "q",
    "robotframework",
    "ruby",
    "rust",
    "sage",
    "sas",
    "scala",
    "scheme",
    "script",
    "sh",
    "sos",
    "spark",
    "sql",
    "stata",
    "svg",
    "tcl",
    "typescript",
    "wolfram language",
    "xonsh",
];
const COMMENTS: &[(&str, &str)] = &[
    ("python", "#"),
    ("coconut", "#"),
    ("R", "#"),
    ("julia", "#"),
    ("c++", "//"),
    ("scheme", ";;"),
    ("clojure", ";;"),
    ("bash", "#"),
    ("powershell", "#"),
    ("q", "/"),
    ("matlab", "%"),
    ("wolfram language", "(*"),
    ("idl", ";"),
    ("javascript", "//"),
    ("typescript", "//"),
    ("scala", "//"),
    ("rust", "//"),
    ("robotframework", "#"),
    ("csharp", "//"),
    ("fsharp", "//"),
    ("sos", "#"),
    ("java", "//"),
    ("groovy", "//"),
    ("sage", "#"),
    ("ocaml", "(*"),
    ("haskell", "--"),
    ("tcl", "#"),
    ("maxima", "/*"),
    ("gnuplot", "#"),
    ("stata", "//"),
    ("sas", "/*"),
    ("jenner", "/*"),
    ("xonsh", "#"),
    ("logtalk", "%"),
    ("lua", "--"),
    ("go", "//"),
];
pub(super) const IGNORE_CELL_METADATA: &str = "-autoscroll,-collapsed,-scrolled,-trusted,-execution,-ExecuteTime,-skipline,-noskipline,-cell_marker,-lines_to_next_cell,-lines_to_end_of_cell_marker";
pub(super) const JUPYTEXT_CELL_METADATA: &[&str] = &[
    "skipline",
    "noskipline",
    "cell_marker",
    "lines_to_next_cell",
    "lines_to_end_of_cell_marker",
];

static START_CODE: LazyLock<Regex> = LazyLock::new(|| {
    let mut languages: Vec<String> = JUPYTER_LANGUAGES.iter().map(|l| l.to_string()).collect();
    languages.extend(JUPYTER_LANGUAGES.iter().map(|l| l.to_uppercase()));
    languages.sort();
    languages.dedup();
    let alternatives: Vec<_> = languages.iter().map(|l| regex::escape(l)).collect();
    Regex::new(&format!(
        r"^```(`*)(\s*)({})($|\s.*$)",
        alternatives.join("|")
    ))
    .unwrap()
});
static START_REGION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^<!--\s*#(region|markdown|md|raw)(.*)-->\s*$").unwrap());
static END_REGIONS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    ["region", "markdown", "md", "raw"]
        .map(|name| Regex::new(&format!(r"^<!--\s*#end{name}\s*-->\s*$")).unwrap())
});
static DEFAULT_END_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^```\s*$").unwrap());
static IDENTIFIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z_\.]+[a-zA-Z0-9_\.]*$").unwrap());
static METADATA_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_\.@/-]+$").unwrap());
/// `_MAGIC_FORCE_ESC_RE`; jupytext overwrites the rust and csharp entries with their `noescape` form.
/// Compiled once per language: notebooks repeat one language across many cells.
fn force_escape(language: &str) -> Option<Regex> {
    static COMPILED: LazyLock<Mutex<HashMap<String, Option<Regex>>>> =
        LazyLock::new(Default::default);
    let mut compiled = COMPILED.lock().unwrap_or_else(|poison| poison.into_inner());
    if compiled.len() >= 64 && !compiled.contains_key(language) {
        compiled.clear();
    }
    compiled
        .entry(language.to_string())
        .or_insert_with(|| compile_force_escape(language))
        .clone()
}

fn compile_force_escape(language: &str) -> Option<Regex> {
    if matches!(language, "octave" | "matlab" | "sas" | "jenner" | "logtalk") {
        return None;
    }
    let pattern = match language {
        "rust" => r"^(// |//)*:[a-zA-Z](.*)//\s*noescape".to_string(),
        "csharp" => r"^(// |//)*#![a-zA-Z](.*)//\s*noescape".to_string(),
        _ => {
            let comment = regex::escape(comment(language)?);
            format!(r"^\s*({comment} |{comment})*(%|%%|%%%)[a-zA-Z](.*){comment}\s*escape")
        }
    };
    Some(Regex::new(&pattern).unwrap())
}

pub(super) fn valid_key(key: &str) -> bool {
    METADATA_KEY.is_match(key)
}

pub(super) fn is_jupyter_language(language: &str) -> bool {
    let lower = language.to_lowercase();
    JUPYTER_LANGUAGES.iter().any(|l| l.to_lowercase() == lower)
}

fn comment(language: &str) -> Option<&'static str> {
    COMMENTS
        .iter()
        .find(|(l, _)| *l == language)
        .map(|(_, c)| *c)
}

pub(super) fn usual_language_name(language: &str) -> String {
    let language = language.to_lowercase();
    match language.as_str() {
        "r" => "R".into(),
        l if l.starts_with("c++") => "c++".into(),
        "octave" => "matlab".into(),
        "cs" | "c#" => "csharp".into(),
        "fs" | "f#" => "fsharp".into(),
        "sas" => "SAS".into(),
        _ => language,
    }
}

fn blank(line: &str) -> bool {
    line.chars().all(char::is_whitespace)
}

/// `jupytext.stringparser.StringParser`: is the next line inside a string?
struct StringParser {
    python: bool,
    comment: Option<&'static str>,
    single: Option<char>,
    triple: Option<char>,
}

impl StringParser {
    fn new(language: &str) -> Self {
        Self {
            python: language != "R",
            comment: comment(language),
            single: None,
            triple: None,
        }
    }

    fn quoted(&self) -> bool {
        self.single.is_some() || self.triple.is_some()
    }

    fn read_line(&mut self, line: &str) {
        if !self.quoted()
            && self
                .comment
                .is_some_and(|c| line.trim_start().starts_with(c))
        {
            return;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut triple_start: isize = -1;
        for (i, &c) in chars.iter().enumerate() {
            if self.single.is_none()
                && self.triple.is_none()
                && let Some(comment) = self.comment
                && comment.starts_with(c)
                && chars[i..].iter().collect::<String>().starts_with(comment)
            {
                break;
            }
            if c != '"' && c != '\'' {
                continue;
            }
            if i > 0 && chars[i - 1] == '\\' {
                continue;
            }
            if self.single == Some(c) {
                self.single = None;
                continue;
            }
            if self.single.is_some() || !self.python {
                continue;
            }
            if i >= 2 && chars[i - 2] == c && chars[i - 1] == c && i as isize >= triple_start + 3 {
                if self.triple == Some(c) {
                    self.triple = None;
                    triple_start = i as isize;
                    continue;
                }
                if self.triple.is_some() {
                    continue;
                }
                self.triple = Some(c);
                triple_start = i as isize;
                continue;
            }
            if self.triple.is_some() {
                continue;
            }
            self.single = Some(c);
        }
        if self.python {
            self.single = None;
        }
    }
}

/// `parse_key_equal_value`, with JSON values only; anything else needs Python's `literal_eval`.
fn parse_key_equal_value(text: &str) -> R<Map<String, Value>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Map::new());
    }
    let last_space = text.rfind(' ');
    let tail = &text[last_space.map_or(0, |p| p + 1)..];
    if !text.starts_with("--") && IDENTIFIER.is_match(tail) {
        let mut result = Map::new();
        result.insert(tail.into(), Value::Null);
        if let Some(p) = last_space.filter(|p| *p > 0) {
            for (key, value) in parse_key_equal_value(&text[..p])? {
                result.insert(key, value);
            }
        }
        return Ok(result);
    }
    let mut end = text.len();
    loop {
        let Some(equal) = text[..end].rfind('=') else {
            let mut result = Map::new();
            result.insert("incorrectly_encoded_metadata".into(), json!(text));
            return Ok(result);
        };
        end = equal;
        let before = text[..equal].trim_end();
        let previous = before.rfind(' ');
        let key = text[previous.map_or(0, |p| p + 1)..equal].trim();
        if !valid_key(key) {
            continue;
        }
        let mut value: Value =
            serde_json::from_str(text[equal + 1..].trim()).map_err(|_| unsupported!())?;
        python_numbers(&mut value)?;
        let mut metadata = match previous.filter(|p| *p > 0) {
            Some(p) => parse_key_equal_value(&text[..p])?,
            None => Map::new(),
        };
        metadata.insert(key.into(), value);
        return Ok(metadata);
    }
}

/// Respell numbers as Python's `json.dumps` writes them after `json.loads`.
fn python_numbers(value: &mut Value) -> R<()> {
    match value {
        Value::Number(number) => {
            *number =
                serde_json::from_str(&yaml::python_number(number)?).map_err(|_| unsupported!())?;
            Ok(())
        }
        Value::Array(items) => items.iter_mut().try_for_each(python_numbers),
        Value::Object(map) => map.values_mut().try_for_each(python_numbers),
        _ => Ok(()),
    }
}

/// `text_to_metadata`; JSON-style `{...}` metadata stays with Python.
fn text_to_metadata(text: &str, allow_title: bool) -> R<(String, Map<String, Value>)> {
    let text = text.trim();
    let curly = text.find('{');
    let equal = text.find('=');
    if curly.is_some_and(|c| equal.is_none_or(|e| c < e)) {
        return Err(unsupported!());
    }
    if !allow_title {
        if is_jupyter_language(text) {
            return Ok((text.into(), Map::new()));
        }
        let Some((language, options)) = text.split_once(' ') else {
            return Ok((String::new(), parse_key_equal_value(text)?));
        };
        if is_jupyter_language(language) {
            return Ok((language.into(), parse_key_equal_value(options)?));
        }
        return Ok((String::new(), parse_key_equal_value(text)?));
    }
    let mut words: Vec<&str> = match equal {
        Some(e) => {
            let mut words: Vec<&str> = text[..e].split(' ').collect();
            while words.last().is_some_and(|w| w.is_empty()) {
                words.pop();
            }
            words.pop();
            words
        }
        None => text.split(' ').collect(),
    };
    while words
        .last()
        .is_some_and(|w| w.trim().is_empty() || w.starts_with('.'))
    {
        words.pop();
    }
    let title = words.join(" ");
    let metadata = parse_key_equal_value(&text[title.len()..])?;
    Ok((title, metadata))
}

/// Python `json.dumps` with default separators and `ensure_ascii`.
pub(super) fn dumps(value: &Value, out: &mut String) -> R<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&yaml::python_number(n)?),
        Value::String(s) => {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\x08' => out.push_str("\\b"),
                    '\x0c' => out.push_str("\\f"),
                    ' '..='~' => out.push(c),
                    _ => {
                        let mut units = [0u16; 2];
                        for unit in c.encode_utf16(&mut units) {
                            out.push_str(&format!("\\u{unit:04x}"));
                        }
                    }
                }
            }
            out.push('"');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dumps(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dumps(&Value::String(key.clone()), out)?;
                out.push_str(": ");
                dumps(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// `metadata_to_text(language_or_title, metadata)`.
fn metadata_to_text(language: Option<&str>, metadata: &Map<String, Value>) -> R<String> {
    let mut metadata: Map<String, Value> = metadata
        .iter()
        .filter(|(k, _)| !JUPYTEXT_CELL_METADATA.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut text: Vec<String> = language
        .filter(|l| !l.is_empty())
        .map(String::from)
        .into_iter()
        .collect();
    if language.is_none()
        && let Some(title) = metadata.get("title")
    {
        let title = title.as_str().ok_or(unsupported!())?;
        if !title.contains('{') && !title.contains('=') {
            text.push(title.into());
            metadata.shift_remove("title");
        }
    }
    for (key, value) in &metadata {
        if key == "incorrectly_encoded_metadata" {
            text.push(value.as_str().ok_or(unsupported!())?.into());
        } else if value.is_null() {
            text.push(key.clone());
        } else {
            let mut item = format!("{key}=");
            dumps(value, &mut item)?;
            text.push(item);
        }
    }
    Ok(text.join(" "))
}

fn is_active(ext: &str, metadata: &Map<String, Value>, default: bool) -> R<bool> {
    let ext = ext.replace('.', "");
    if let Some(control) = metadata.get("run_control")
        && control.as_object().ok_or(unsupported!())?.get("frozen") == Some(&Value::Bool(true))
    {
        return Ok(ext == "ipynb");
    }
    if let Some(tags) = metadata.get("tags") {
        for tag in tags.as_array().ok_or(unsupported!())? {
            let tag = tag.as_str().ok_or(unsupported!())?;
            if tag.starts_with("active-") {
                return Ok(tag.split('-').any(|part| part == ext));
            }
        }
    }
    match metadata.get("active") {
        None => Ok(default),
        Some(active) => Ok(active
            .as_str()
            .ok_or(unsupported!())?
            .split(['.', ','])
            .any(|p| p == ext)),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kind {
    Code,
    Markdown,
    Raw,
}

pub(super) struct ParsedCell {
    pub kind: Kind,
    pub source: String,
    pub metadata: Map<String, Value>,
    /// Lines of the code cell body, counted from its first line; only code cells.
    pub body: Option<(usize, usize)>,
}

enum EndCode {
    Default,
    Prefix(String),
}

impl EndCode {
    fn matches(&self, line: &str) -> bool {
        match self {
            EndCode::Default => DEFAULT_END_CODE.is_match(line),
            EndCode::Prefix(prefix) => line.starts_with(prefix.as_str()),
        }
    }
}

/// One `MarkdownCellReader` instance; each reads exactly one cell.
struct Reader<'a> {
    default_language: &'a str,
    metadata: Option<Map<String, Value>>,
    language: Option<String>,
    kind: Option<Kind>,
    region: Option<usize>,
    end_code: EndCode,
    explicit_eoc: bool,
}

fn region_index(name: &str) -> usize {
    ["region", "markdown", "md", "raw"]
        .iter()
        .position(|n| *n == name)
        .unwrap()
}

impl<'a> Reader<'a> {
    fn options_to_metadata(&mut self, line: &str) -> R<(String, Map<String, Value>)> {
        let caps = START_CODE.captures(line).unwrap();
        self.end_code = EndCode::Prefix(format!("```{}", &caps[1]));
        let options = format!("{} {} {}", &caps[2], &caps[3], &caps[4]);
        text_to_metadata(&options, false)
    }

    fn option_line(&mut self, line: &str) -> R<()> {
        if let Some(caps) = START_REGION.captures(line) {
            self.region = Some(region_index(&caps[1]));
            let (title, mut metadata) = text_to_metadata(&caps[2], true)?;
            self.kind = Some(if &caps[1] == "raw" {
                Kind::Raw
            } else {
                Kind::Markdown
            });
            if !title.is_empty() {
                metadata.insert("title".into(), json!(title));
            }
            if matches!(&caps[1], "markdown" | "md") {
                metadata.insert("region_name".into(), json!(&caps[1]));
            }
            self.metadata = Some(metadata);
        } else if START_CODE.is_match(line) {
            let (language, metadata) = self.options_to_metadata(line)?;
            if metadata.get(".noeval") == Some(&Value::Null) {
                self.kind = Some(Kind::Markdown);
                self.metadata = Some(Map::new());
                self.language = None;
            } else {
                self.language = Some(language);
                self.metadata = Some(metadata);
            }
        }
        Ok(())
    }

    /// `find_cell_end`: (end-of-cell marker, next cell start, explicit end of cell).
    fn find_cell_end(&mut self, lines: &[&str]) -> R<(usize, usize, bool)> {
        if let Some(region) = self.region {
            for (i, line) in lines.iter().enumerate() {
                if END_REGIONS[region].is_match(line) {
                    return Ok((i, i + 1, true));
                }
            }
        } else if self.metadata.is_none() {
            self.kind = Some(Kind::Markdown);
            let mut prev_blank = 0;
            let mut in_explicit = false;
            let mut in_indented = false;
            for (i, line) in lines.iter().enumerate() {
                if in_explicit && self.end_code.matches(line) {
                    in_explicit = false;
                    continue;
                }
                if prev_blank > 0 && line.starts_with("    ") && !blank(line) {
                    in_indented = true;
                    prev_blank = 0;
                    continue;
                }
                if in_indented && !blank(line) && !line.starts_with("    ") {
                    in_indented = false;
                }
                if in_indented || in_explicit {
                    continue;
                }
                if START_REGION.is_match(line) {
                    if i > 1 && prev_blank > 0 {
                        return Ok((i - 1, i, false));
                    }
                    return Ok((i, i, false));
                }
                if START_CODE.is_match(line) {
                    let (language, metadata) = self.options_to_metadata(line)?;
                    let known = JUPYTER_LANGUAGES
                        .iter()
                        .any(|l| *l == language || l.to_uppercase() == language);
                    if !known || metadata.get(".noeval") == Some(&Value::Null) {
                        in_explicit = true;
                        prev_blank = 0;
                        continue;
                    }
                    if i > 1 && prev_blank > 0 {
                        return Ok((i - 1, i, false));
                    }
                    return Ok((i, i, false));
                } else if line.starts_with("```{") {
                    in_explicit = true;
                    prev_blank = 0;
                    continue;
                }
                if line.starts_with("```") {
                    if prev_blank >= 2 {
                        return Ok((i - 2, i, true));
                    }
                    in_explicit = true;
                    prev_blank = 0;
                    continue;
                }
                if blank(line) {
                    prev_blank += 1;
                } else if prev_blank >= 2 {
                    return Ok((i - 2, i, true));
                } else {
                    prev_blank = 0;
                }
            }
        } else {
            self.kind = Some(Kind::Code);
            let language = self
                .language
                .as_deref()
                .filter(|l| !l.is_empty())
                .unwrap_or(self.default_language);
            let mut parser = StringParser::new(language);
            for (i, line) in lines.iter().enumerate().skip(1) {
                if parser.quoted() {
                    parser.read_line(line);
                    continue;
                }
                parser.read_line(line);
                if self.end_code.matches(line) {
                    return Ok((i, i + 1, true));
                }
            }
        }
        Ok((lines.len(), lines.len(), false))
    }

    fn read(mut self, lines: &[&str]) -> R<(ParsedCell, usize)> {
        self.option_line(lines[0])?;
        if let Some(language) = self
            .metadata
            .as_mut()
            .and_then(|m| m.shift_remove("language"))
        {
            self.language = Some(language.as_str().ok_or(unsupported!())?.into());
        }
        let (mut end, mut next, explicit_eoc) = self.find_cell_end(lines)?;
        self.explicit_eoc = explicit_eoc;
        let start = if self.metadata.is_none() {
            self.metadata = Some(Map::new());
            0
        } else {
            1
        };
        let mut metadata = self.metadata.take().unwrap();
        let mut content: Vec<&str> = lines[start..end].to_vec();
        let mut body = None;
        let mut kind = self.kind.unwrap();
        if kind == Kind::Code {
            body = Some((start, end - start));
            if !is_active(".ipynb", &metadata, true)? {
                if metadata.get("active") == Some(&json!("")) {
                    metadata.shift_remove("active");
                }
                kind = Kind::Raw;
            } else if self.language.as_deref().is_none_or(str::is_empty) {
                kind = Kind::Markdown;
                self.explicit_eoc = false;
                end += 1;
                content = lines[..end.min(lines.len())].to_vec();
            }
        }
        if next + 1 < lines.len() && blank(lines[next]) && !blank(lines[next + 1]) {
            next += 1;
        } else if self.explicit_eoc
            && next + 2 < lines.len()
            && blank(lines[next])
            && blank(lines[next + 1])
            && !blank(lines[next + 2])
        {
            next += 2;
        }
        let lines_to_next = if end < lines.len() {
            let mut count = next as i64 - end as i64;
            if self.explicit_eoc {
                count -= 1;
            }
            if next >= lines.len() {
                count += 1;
            }
            count
        } else {
            1
        };
        if lines_to_next != 1 {
            metadata.insert("lines_to_next_cell".into(), json!(lines_to_next));
        }
        if let Some(language) = self.language.filter(|l| !l.is_empty()) {
            metadata.insert("language".into(), json!(language));
        }
        let code = kind == Kind::Code;
        Ok((
            ParsedCell {
                kind,
                source: content.join("\n"),
                metadata,
                body: body.filter(|_| code),
            },
            next,
        ))
    }
}

/// Read the cells that follow the header. Each code cell records its body lines.
pub(super) fn read_cells(lines: &[&str], default_language: &str) -> R<Vec<(ParsedCell, usize)>> {
    let mut cells = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let reader = Reader {
            default_language,
            metadata: None,
            language: None,
            kind: None,
            region: None,
            end_code: EndCode::Default,
            explicit_eoc: false,
        };
        let (cell, consumed) = reader.read(&lines[at..])?;
        if consumed == 0 {
            return Err(unsupported!());
        }
        cells.push((cell, at));
        at += consumed;
    }
    Ok(cells)
}

/// One `MarkdownCellExporter`; returns the cell's lines and whether it counts as code.
pub(super) struct Exported {
    pub lines: Vec<String>,
    pub code: bool,
    pub lines_to_next: Option<usize>,
}

pub(super) fn export_cell(cell: &Value, default_language: &str) -> R<Exported> {
    let kind = match cell["cell_type"].as_str() {
        Some("code") => Kind::Code,
        Some("markdown") => Kind::Markdown,
        _ => return Err(unsupported!()),
    };
    let unfiltered = cell["metadata"].as_object().ok_or(unsupported!())?;
    if unfiltered.contains_key("hide_input") || unfiltered.contains_key("hide_output") {
        return Err(unsupported!());
    }
    let source = cell["source"].as_str().ok_or(unsupported!())?;
    // `cell_source`: `splitlines()`, plus one empty line after a final newline.
    let mut lines: Vec<String> = source.split('\n').map(String::from).collect();
    let mut metadata = filter_metadata(unfiltered, None, IGNORE_CELL_METADATA)?;
    // `cell_language`: a leading `%%lang` magic becomes the fence language.
    let mut language: Option<String> = None;
    if let Some(magic) = lines[0].strip_prefix("%%") {
        let (lang, args) = magic.split_once(' ').unwrap_or((magic, ""));
        if lang.is_empty() || JUPYTER_LANGUAGES.contains(&lang) {
            let (lang, args) = (lang.to_string(), args.to_string());
            lines.remove(0);
            if !args.is_empty() {
                metadata.insert("magic_args".into(), json!(args));
            }
            if !lang.is_empty() {
                metadata.insert("language".into(), json!(lang));
                language = Some(lang);
            }
        }
    }
    let language = match language {
        Some(language) => language,
        None => match unfiltered.get("language") {
            Some(value) => value.as_str().ok_or(unsupported!())?.into(),
            None => default_language.into(),
        },
    };
    let lines_to_next = match unfiltered.get("lines_to_next_cell") {
        None => None,
        Some(value) => Some(value.as_u64().ok_or(unsupported!())? as usize),
    };
    if kind == Kind::Markdown {
        if metadata.is_empty() && lines.is_empty() {
            return Err(unsupported!());
        }
        let protect = !metadata.is_empty() || {
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            let reader = Reader {
                default_language: "python",
                metadata: None,
                language: None,
                kind: None,
                region: None,
                end_code: EndCode::Default,
                explicit_eoc: false,
            };
            let (cell, consumed) = reader.read(&refs)?;
            consumed < refs.len() || cell.kind != Kind::Markdown
        };
        let lines = if protect {
            let name = match metadata.shift_remove("region_name") {
                Some(name) => name.as_str().ok_or(unsupported!())?.to_string(),
                None => "region".into(),
            };
            let start = if metadata.is_empty() {
                format!("<!-- #{name} -->")
            } else {
                format!("<!-- #{name} {} -->", metadata_to_text(None, &metadata)?)
            };
            let mut out = vec![start];
            out.extend(lines);
            out.push(format!("<!-- #end{name} -->"));
            out
        } else {
            lines
        };
        return Ok(Exported {
            lines,
            code: false,
            lines_to_next,
        });
    }
    // `comment_magic` with magics off still comments lines that ask for it; Python handles those.
    if let Some(escape) = force_escape(&usual_language_name(&language))
        && lines.iter().any(|line| escape.is_match(line))
    {
        return Err(unsupported!());
    }
    if metadata.get("active") == Some(&json!("")) {
        metadata.shift_remove("active");
    }
    let language = match metadata.shift_remove("language") {
        Some(value) => value.as_str().ok_or(unsupported!())?.to_string(),
        None => language,
    };
    let options = metadata_to_text(Some(&language), &metadata)?;
    let mut fence = String::from("```");
    for line in &lines {
        if let Some(rest) = line.strip_prefix(fence.as_str()) {
            let extra = rest.chars().take_while(|c| *c == '`').count();
            fence.push_str(&"`".repeat(extra + 1));
        }
    }
    let mut out = vec![format!("{fence}{options}")];
    out.extend(lines);
    out.push(fence);
    Ok(Exported {
        lines: out,
        code: true,
        lines_to_next,
    })
}
