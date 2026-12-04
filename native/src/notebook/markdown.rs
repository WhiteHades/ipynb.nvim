//! jupytext `md:markdown` conversion without starting Python.
//!
//! Requests inside the subset below produce the same JSON as `jupytext_adapter.py` with
//! jupytext 1.19.6. Anything else returns `Unsupported`, and the caller asks Python.
mod text;
mod yaml;

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use text::{IGNORE_CELL_METADATA, JUPYTEXT_CELL_METADATA, Kind};

/// Where the request left the verified subset.
#[derive(Debug)]
pub(crate) struct Unsupported(#[allow(dead_code)] &'static str);
macro_rules! unsupported {
    () => {
        Unsupported(concat!(file!(), ":", line!()))
    };
}
use unsupported;
type R<T> = Result<T, Unsupported>;

const VERIFIED_JUPYTEXT: &str = "1.19.6";
const DEFAULT_NOTEBOOK_METADATA: &str = "jupytext,kernelspec,kernel_info,orphan,tocdepth";
const LEGACY_METADATA: &[&str] = &[
    "nbrmd_formats",
    "nbrmd_format_version",
    "jupytext_formats",
    "jupytext_format_version",
    "main_language",
    "encoding",
    "executable",
];
const CONFIG_FILES: &[&str] = &[
    "jupytext",
    "jupytext.toml",
    "jupytext.yml",
    "jupytext.yaml",
    "jupytext.json",
    ".jupytext",
    ".jupytext.toml",
    ".jupytext.yml",
    ".jupytext.yaml",
    ".jupytext.json",
    ".jupytext.py",
];

static HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^---\s*$").unwrap());
static JUPYTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^jupyter\s*:\s*$").unwrap());
static ENCODING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t\x0c]*.*?coding[:=][ \t]*([-_.a-zA-Z0-9]+)").unwrap());

pub(crate) struct Fast {
    version: String,
    /// Cell ids of the last full parse, so repeated conversions of one text keep them.
    ids: Option<(String, Vec<String>)>,
}

impl Fast {
    /// The fast path serves only a virtual environment whose jupytext it has been checked against.
    pub(crate) fn detect(python: &str) -> Option<Self> {
        if ["PYTHONPATH", "PYTHONHOME", "IPYNB_PYTHON_MARKDOWN"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
        {
            return None;
        }
        let python = if python.contains('/') {
            PathBuf::from(python)
        } else {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|dir| dir.join(python))
                .find(|path| path.is_file())?
        };
        let root = python.parent()?.parent()?;
        if !root.join("pyvenv.cfg").is_file() {
            return None;
        }
        // With several interpreter directories, the one Python imports from is not certain.
        let mut sites = std::fs::read_dir(root.join("lib"))
            .ok()?
            .flatten()
            .map(|entry| entry.path().join("site-packages"))
            .filter(|site| site.join("jupytext").is_dir());
        let site = sites.next()?;
        if sites.next().is_some() {
            return None;
        }
        let version = std::fs::read_to_string(site.join("jupytext/version.py")).ok()?;
        let version = version.lines().find_map(|line| {
            let value = line.strip_prefix("__version__ = ")?.trim();
            Some(value.trim_matches(|c| c == '"' || c == '\'').to_string())
        })?;
        let nbformat = std::fs::read_dir(&site).ok()?.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("nbformat-5.") && name.ends_with(".dist-info"))
        });
        (version == VERIFIED_JUPYTEXT && nbformat).then_some(Self { version, ids: None })
    }

    /// The result Python would return, or `None` when Python must answer.
    pub(crate) fn handle(&mut self, request: &Value) -> Option<Value> {
        let op = request["op"].as_str()?;
        let mut answer = || match op {
            "read" => self.read(request),
            "convert" => self.convert(request),
            _ => self.save(request),
        };
        if !matches!(op, "read" | "convert" | "jupytext_action") {
            return None;
        }
        let answer = if cfg!(test) {
            answer()
        } else {
            // A defect here must cost only speed: Python answers instead.
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(answer))
                .unwrap_or_else(|_| Err(unsupported!()))
        };
        if answer.is_err() {
            self.ids = None;
        }
        answer
            .inspect_err(|reason| {
                if cfg!(test) {
                    eprintln!("fallback {} at {}", request["op"], reason.0);
                }
            })
            .ok()
    }

    fn read(&self, request: &Value) -> R<Value> {
        let path = notebook_path(&request["path"])?;
        let data = std::fs::read(&path).map_err(|_| unsupported!())?;
        if data.is_empty() {
            return Err(unsupported!());
        }
        let mut notebook: Value = serde_json::from_slice(&data).map_err(|_| unsupported!())?;
        normalize(&mut notebook)?;
        repair_cell_ids(&mut notebook)?;
        let text = self.write_text(&notebook)?;
        let path = path.to_string_lossy();
        let digest = format!("{:x}", Sha256::digest(&data));
        let metadata = notebook["metadata"].clone();
        Ok(json!({
            "notebook": notebook, "metadata": metadata,
            "pairs": [{"path": path, "fmt": {"extension": ".ipynb"}, "digest": digest}],
            "config": null, "version": self.version, "text": text, "divergent": [],
        }))
    }

    fn save(&self, request: &Value) -> R<Value> {
        if request["action"] != "save" || !request["source"].is_null() {
            return Err(unsupported!());
        }
        let path = notebook_path(&request["path"])?;
        let mut notebook = request["notebook"].clone();
        normalize(&mut notebook)?;
        unpaired(&notebook["metadata"])?;
        let path = path.to_string_lossy();
        let metadata = notebook["metadata"].clone();
        Ok(json!({
            "metadata": metadata, "pairs": [{"path": path, "fmt": {"extension": ".ipynb"}}],
            "config": null, "version": self.version, "writes": [{"path": path, "notebook": notebook}],
        }))
    }

    fn convert(&mut self, request: &Value) -> R<Value> {
        let path = match &request["path"] {
            Value::Null => None,
            value => Some(config_free(value)?),
        };
        let text = request["text"].as_str().ok_or(unsupported!())?;
        let (mut notebook, ranges) = parse_text(text)?;
        if let Some(positions) = request.get("positions") {
            return positioned(&notebook, &ranges, positions);
        }
        self.assign_ids(
            &mut notebook,
            path.as_deref(),
            text,
            request["cache"] != false,
        );
        if !request["existing"].is_null() {
            let mut existing = request["existing"].clone();
            normalize(&mut existing)?;
            notebook = combine_anchored(&notebook, &existing, &request["identities"])?;
        }
        if path.is_some() {
            drop_text_representation(&mut notebook);
        }
        Ok(notebook)
    }

    fn assign_ids(&mut self, notebook: &mut Value, path: Option<&Path>, text: &str, cache: bool) {
        let cells = notebook["cells"].as_array_mut().unwrap();
        let key = format!(
            "{}\0{text}",
            path.map(|p| p.to_string_lossy()).unwrap_or_default()
        );
        let reuse = cache
            && self
                .ids
                .as_ref()
                .is_some_and(|(cached, ids)| *cached == key && ids.len() == cells.len());
        let ids: Vec<String> = if reuse {
            self.ids.as_ref().unwrap().1.clone()
        } else {
            cells.iter().map(|_| new_cell_id()).collect()
        };
        for (cell, id) in cells.iter_mut().zip(&ids) {
            cell["id"] = json!(id);
        }
        if cache && text.len() <= 1_000_000 && cells.len() <= 4096 {
            self.ids = Some((key, ids));
        }
    }

    /// `jupytext.writes(notebook, "md:markdown")` without its final newline.
    fn write_text(&self, notebook: &Value) -> R<String> {
        let metadata = notebook["metadata"].as_object().ok_or(unsupported!())?;
        check_metadata(&notebook["metadata"])?;
        let default_language = default_language(metadata)?.unwrap_or_else(|| "python".into());
        if matches!(default_language.as_str(), "csharp" | "go") {
            return Err(unsupported!());
        }
        let mut header_metadata = metadata.clone();
        header_metadata.insert(
            "jupytext".into(),
            json!({"text_representation": {"extension": ".md", "format_name": "markdown",
                "format_version": "1.3", "jupytext_version": self.version}}),
        );
        let mut root = Map::new();
        root.insert(
            "jupyter".into(),
            Value::Object(filter_metadata(
                &header_metadata,
                None,
                DEFAULT_NOTEBOOK_METADATA,
            )?),
        );
        let mut lines = vec!["---".to_string()];
        yaml::dump(&root, 0, &mut lines)?;
        lines.push("---".into());
        lines.push(String::new());
        let cells = notebook["cells"].as_array().ok_or(unsupported!())?;
        let mut exported = Vec::with_capacity(cells.len());
        for cell in cells {
            if cell["source"].as_str().is_some_and(splits_differently) {
                return Err(unsupported!());
            }
            exported.push(text::export_cell(cell, &default_language)?);
        }
        for (i, cell) in exported.iter().enumerate() {
            lines.extend(cell.lines.iter().cloned());
            lines.extend(std::iter::repeat_n(
                String::new(),
                cell.lines_to_next.unwrap_or(1),
            ));
            if let Some(next) = exported.get(i + 1)
                && !cell.code
                && !next.code
                && !cell.lines[0].starts_with("<!-- #")
                && !next.lines[0].starts_with("<!-- #")
            {
                lines.push(String::new());
            }
        }
        let mut text = lines.join("\n");
        if text.ends_with('\n') {
            text.pop();
        }
        Ok(text)
    }
}

/// Characters that Python's `str.splitlines` treats as line ends, or `\s` treats differently.
fn splits_differently(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1f' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    })
}

/// `os.path.abspath`: absolute and lexically normalized, without resolving links.
fn absolute(path: &str) -> R<PathBuf> {
    if path.is_empty() {
        return Err(unsupported!());
    }
    let joined = std::env::current_dir()
        .map_err(|_| unsupported!())?
        .join(path);
    let mut out = PathBuf::from("/");
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            _ => {}
        }
    }
    Ok(out)
}

fn notebook_path(value: &Value) -> R<PathBuf> {
    let path = config_free(value)?;
    if path.extension().is_some_and(|e| e == "ipynb") {
        Ok(path)
    } else {
        Err(unsupported!())
    }
}

/// The absolute notebook path, when no jupytext configuration file applies to it.
fn config_free(value: &Value) -> R<PathBuf> {
    let path = absolute(value.as_str().ok_or(unsupported!())?)?;
    let configured = |dir: &Path| {
        CONFIG_FILES.iter().any(|name| dir.join(name).is_file()) || {
            let pyproject = dir.join("pyproject.toml");
            pyproject.is_file()
                && std::fs::read_to_string(pyproject).map_or(true, |text| text.contains("jupytext"))
        }
    };
    if path.ancestors().skip(1).any(configured) {
        return Err(unsupported!());
    }
    // Python still searches a directory whose name is not UTF-8.
    let env = |name| match std::env::var_os(name) {
        None => Ok(None),
        Some(value) => value.into_string().map(Some).map_err(|_| unsupported!()),
    };
    let (home, profile) = (env("XDG_CONFIG_HOME")?, env("USERPROFILE")?);
    let (dirs_value, all_users, home_dir) = (
        env("XDG_CONFIG_DIRS")?,
        env("ALLUSERSPROFILE")?,
        env("HOME")?,
    );
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(value) = home {
        dirs.extend(value.split(':').map(PathBuf::from));
    } else if let Some(value) = profile {
        dirs.push(value.into());
    } else if let Some(home) = home_dir {
        dirs.push(Path::new(&home).join(".config"));
        dirs.push(home.into());
    }
    if let Some(value) = dirs_value {
        dirs.extend(value.split(':').map(PathBuf::from));
    } else if let Some(value) = all_users {
        dirs.push(value.into());
    } else {
        dirs.extend(["/usr/local/share/", "/usr/share/"].map(PathBuf::from));
    }
    if dirs
        .iter()
        .any(|dir| configured(&dir.join("jupytext")) || configured(dir))
    {
        return Err(unsupported!());
    }
    Ok(path)
}

/// `notebook_formats` resolves to the notebook alone: no pairing and no ipynb text representation.
fn unpaired(metadata: &Value) -> R<()> {
    if metadata.get("jupytext_formats").is_some() {
        return Err(unsupported!());
    }
    match metadata.get("jupytext") {
        None => Ok(()),
        Some(Value::Object(jupytext))
            if jupytext.get("formats").is_none()
                && jupytext
                    .get("text_representation")
                    .is_none_or(|r| r.is_object() && r["extension"] != ".ipynb") =>
        {
            Ok(())
        }
        Some(_) => Err(unsupported!()),
    }
}

/// Notebook metadata that jupytext would rearrange or that selects pairs and options.
fn check_metadata(metadata: &Value) -> R<()> {
    let metadata = metadata.as_object().ok_or(unsupported!())?;
    if metadata.contains_key("jupytext")
        || LEGACY_METADATA.iter().any(|k| metadata.contains_key(*k))
    {
        return Err(unsupported!());
    }
    Ok(())
}

/// `default_language_from_metadata_and_ext(metadata, ".md")`.
fn default_language(metadata: &Map<String, Value>) -> R<Option<String>> {
    let language = match metadata.get("kernelspec") {
        None => None,
        Some(Value::Object(spec)) => match spec.get("language") {
            None | Some(Value::Null) => None,
            Some(Value::String(language)) if language.is_empty() => None,
            Some(Value::String(language)) => Some(language.clone()),
            Some(_) => return Err(unsupported!()),
        },
        Some(_) => return Err(unsupported!()),
    };
    Ok(language.map(|language| match language.as_str() {
        "R" | "sas" => language,
        l if l.starts_with("C++") => "c++".into(),
        l => l.to_lowercase().replace('#', "sharp"),
    }))
}

/// nbformat's v4 JSON reader: rejoin split text and drop transient fields.
fn normalize(notebook: &mut Value) -> R<()> {
    if notebook["nbformat"] != 4 || !notebook["nbformat_minor"].is_u64() {
        return Err(unsupported!());
    }
    let join = |value: &mut Value| -> R<()> {
        if let Value::Array(parts) = value {
            let mut text = String::new();
            for part in parts.iter() {
                text.push_str(part.as_str().ok_or(unsupported!())?);
            }
            *value = Value::String(text);
        }
        Ok(())
    };
    let rejoin_bundle = |bundle: &mut Value| -> R<()> {
        for (mime, value) in bundle.as_object_mut().ok_or(unsupported!())? {
            let json_mime = mime == "application/json"
                || (mime.starts_with("application/") && mime.ends_with("+json"));
            if !json_mime
                && value
                    .as_array()
                    .is_some_and(|parts| parts.iter().all(Value::is_string))
            {
                join(value)?;
            }
        }
        Ok(())
    };
    let metadata = notebook
        .get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or(unsupported!())?;
    for key in ["orig_nbformat", "orig_nbformat_minor", "signature"] {
        metadata.shift_remove(key);
    }
    for cell in notebook
        .get_mut("cells")
        .and_then(Value::as_array_mut)
        .ok_or(unsupported!())?
    {
        let cell = cell.as_object_mut().ok_or(unsupported!())?;
        if let Some(source) = cell.get_mut("source") {
            join(source)?;
        }
        if let Some(attachments) = cell.get_mut("attachments") {
            for bundle in attachments
                .as_object_mut()
                .ok_or(unsupported!())?
                .values_mut()
            {
                rejoin_bundle(bundle)?;
            }
        }
        if cell.get("cell_type").and_then(Value::as_str) == Some("code") {
            for output in cell
                .get_mut("outputs")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                match output["output_type"].as_str() {
                    Some("execute_result" | "display_data") => {
                        if let Some(data) = output.get_mut("data") {
                            rejoin_bundle(data)?;
                        }
                    }
                    Some(kind) if !kind.is_empty() => {
                        if let Some(text) = output.get_mut("text") {
                            join(text)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        cell.get_mut("metadata")
            .and_then(Value::as_object_mut)
            .ok_or(unsupported!())?
            .shift_remove("trusted");
        if !cell.get("source").is_some_and(Value::is_string)
            || !cell.get("cell_type").is_some_and(Value::is_string)
        {
            return Err(unsupported!());
        }
    }
    Ok(())
}

fn new_cell_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// nbformat 4.5 validation gives missing and repeated cell ids fresh random ids.
fn repair_cell_ids(notebook: &mut Value) -> R<()> {
    if notebook["nbformat_minor"].as_u64().unwrap() < 5 {
        return Ok(());
    }
    let cells = notebook["cells"].as_array_mut().unwrap();
    for cell in cells.iter_mut() {
        let cell = cell.as_object_mut().ok_or(unsupported!())?;
        if !cell.contains_key("id") {
            cell.insert("id".into(), json!(new_cell_id()));
        }
    }
    let mut seen = BTreeSet::new();
    for cell in cells.iter_mut() {
        let id = cell["id"].as_str().ok_or(unsupported!())?.to_string();
        if !seen.insert(id) {
            let id = new_cell_id();
            seen.insert(id.clone());
            cell["id"] = json!(id);
        }
    }
    Ok(())
}

#[derive(Clone, PartialEq)]
enum Selection {
    All,
    Keys(Vec<String>),
}

impl Selection {
    fn keys(&self) -> R<&[String]> {
        match self {
            Selection::Keys(keys) => Ok(keys),
            Selection::All => Err(unsupported!()),
        }
    }
}

/// `metadata_filter_as_dict` for a filter string: (additional, excluded).
fn filter_sections(filter: Option<&str>) -> R<(Selection, Selection)> {
    let mut additional = Vec::new();
    let mut excluded = Vec::new();
    for key in filter.into_iter().flat_map(|f| f.split(',')) {
        let key = key.trim();
        if let Some(key) = key.strip_prefix('-') {
            excluded.push(key.trim().to_string());
        } else if let Some(key) = key.strip_prefix('+') {
            additional.push(key.trim().to_string());
        } else {
            additional.push(key.to_string());
        }
    }
    let section = |keys: Vec<String>| -> R<Selection> {
        if keys.iter().any(|k| k == "all") {
            return Ok(Selection::All);
        }
        let keys: Vec<String> = keys.into_iter().filter(|k| !k.is_empty()).collect();
        if keys.iter().any(|k| k.contains('.')) {
            return Err(unsupported!());
        }
        Ok(Selection::Keys(keys))
    };
    Ok((section(additional)?, section(excluded)?))
}

fn subset(
    metadata: &Map<String, Value>,
    keep_only: Option<&[String]>,
    exclude: &[String],
) -> Map<String, Value> {
    metadata
        .iter()
        .filter(|(key, _)| text::valid_key(key))
        .filter(|(key, _)| keep_only.is_none_or(|keep| keep.contains(key)))
        .filter(|(key, _)| !exclude.contains(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// `jupytext.metadata_filter.filter_metadata` for undotted filters.
fn filter_metadata(
    metadata: &Map<String, Value>,
    user: Option<&str>,
    default: &str,
) -> R<Map<String, Value>> {
    let (default_include, mut default_exclude) = filter_sections(Some(default))?;
    let (user_include, user_exclude) = filter_sections(user)?;
    if matches!(&default_include, Selection::Keys(k) if !k.is_empty())
        && default_exclude == Selection::Keys(Vec::new())
    {
        default_exclude = Selection::All;
    }
    if user_include == Selection::All && user_exclude == Selection::All {
        return Err(unsupported!());
    }
    if user_include == Selection::All {
        return Ok(subset(metadata, None, user_exclude.keys()?));
    }
    if user_exclude == Selection::All {
        return Ok(subset(metadata, Some(user_include.keys()?), &[]));
    }
    if default_exclude == Selection::All {
        let mut keep = user_include.keys()?.to_vec();
        keep.extend(default_include.keys()?.iter().cloned());
        return Ok(subset(metadata, Some(&keep), user_exclude.keys()?));
    }
    let mut exclude = user_exclude.keys()?.to_vec();
    let include = user_include.keys()?;
    exclude.extend(
        default_exclude
            .keys()?
            .iter()
            .filter(|k| !include.contains(k))
            .cloned(),
    );
    let empty_tags = metadata.get("tags").is_some_and(|tags| match tags {
        Value::Null | Value::Bool(false) => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::String(s) => s.is_empty(),
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    });
    if empty_tags {
        let mut metadata = metadata.clone();
        metadata.shift_remove("tags");
        return Ok(subset(&metadata, None, &exclude));
    }
    Ok(subset(metadata, None, &exclude))
}

/// `restore_filtered_metadata`.
fn restore_metadata(
    filtered: &Value,
    unfiltered: &Value,
    user: Option<&str>,
    default: &str,
) -> R<Value> {
    let unfiltered = unfiltered.as_object().ok_or(unsupported!())?;
    let kept = filter_metadata(unfiltered, user, default)?;
    let mut metadata = filtered.as_object().ok_or(unsupported!())?.clone();
    for (key, value) in unfiltered {
        if !kept.contains_key(key) && !JUPYTEXT_CELL_METADATA.contains(&key.as_str()) {
            metadata.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Object(metadata))
}

type Point = (usize, usize);

/// `jupytext.reads(text, "md:markdown")`, plus where each code cell's body sits in `text`.
fn parse_text(text: &str) -> R<(Value, Vec<(Point, Point)>)> {
    if splits_differently(text) {
        return Err(unsupported!());
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.is_empty() || text.ends_with('\n') {
        lines.pop();
    }
    let (mut metadata, jupyter_md, start) = read_header(&lines)?;
    // `read_metadata` loads the whole text as YAML documents when a leading `---` yields no header.
    if metadata.is_empty() && text.starts_with("---") {
        return Err(unsupported!());
    }
    check_header_metadata(&metadata)?;
    let main = default_language(&metadata)?;
    let cells = text::read_cells(&lines[start..], main.as_deref().unwrap_or("python"))?;
    let line_count = lines.len();
    let point = |line: usize| -> Point {
        if line < line_count || text.ends_with('\n') || line_count == 0 {
            (line, 0)
        } else {
            (line_count - 1, lines[line_count - 1].len())
        }
    };
    let mut ranges = Vec::new();
    let mut parsed = Vec::with_capacity(cells.len());
    for (cell, at) in cells {
        if let Some((first, length)) = cell.body {
            let first = start + at + first;
            ranges.push((point(first), point(first + length)));
        }
        parsed.push(cell);
    }
    set_main_and_cell_language(&mut metadata, &mut parsed, main)?;
    update_metadata_filters(&mut metadata, jupyter_md, &parsed)?;
    check_schema(&metadata, &parsed)?;
    let jupytext = metadata.entry("jupytext").or_insert_with(|| json!({}));
    let representation = jupytext
        .as_object_mut()
        .unwrap()
        .entry("text_representation")
        .or_insert_with(|| json!({}));
    let representation = representation.as_object_mut().ok_or(unsupported!())?;
    representation.insert("extension".into(), json!(".md"));
    representation.insert("format_name".into(), json!("markdown"));
    let cells: Vec<Value> = parsed
        .into_iter()
        .map(|cell| match cell.kind {
            Kind::Code => json!({"id": "", "cell_type": "code", "metadata": cell.metadata,
                "execution_count": null, "source": cell.source, "outputs": []}),
            Kind::Markdown => json!({"id": "", "cell_type": "markdown", "source": cell.source, "metadata": cell.metadata}),
            Kind::Raw => json!({"id": "", "cell_type": "raw", "source": cell.source, "metadata": cell.metadata}),
        })
        .collect();
    let notebook =
        json!({"nbformat": 4, "nbformat_minor": 5, "metadata": metadata, "cells": cells});
    Ok((notebook, ranges))
}

/// The nbformat 4.5 schema rules that `new_notebook` and `new_*_cell` enforce on parsed metadata.
fn check_schema(metadata: &Map<String, Value>, cells: &[text::ParsedCell]) -> R<()> {
    let string = |value: Option<&Value>| value.is_none_or(Value::is_string);
    let object = |value: Option<&Value>| value.is_none_or(Value::is_object);
    if let Some(spec) = metadata.get("kernelspec") {
        let spec = spec.as_object().ok_or(unsupported!())?;
        if !spec.get("name").is_some_and(Value::is_string)
            || !spec.get("display_name").is_some_and(Value::is_string)
        {
            return Err(unsupported!());
        }
    }
    if let Some(info) = metadata.get("language_info") {
        let info = info.as_object().ok_or(unsupported!())?;
        let fields_ok = info.get("name").is_some_and(Value::is_string)
            && ["file_extension", "mimetype", "pygments_lexer"]
                .iter()
                .all(|k| string(info.get(*k)))
            && info
                .get("codemirror_mode")
                .is_none_or(|m| m.is_string() || m.is_object());
        if !fields_ok {
            return Err(unsupported!());
        }
    }
    let orig_ok = metadata
        .get("orig_nbformat")
        .is_none_or(|v| v.as_u64().is_some_and(|n| n >= 1));
    if !orig_ok
        || !string(metadata.get("title"))
        || !metadata.get("authors").is_none_or(Value::is_array)
    {
        return Err(unsupported!());
    }
    for cell in cells {
        let m = &cell.metadata;
        let name_ok = m.get("name").is_none_or(|n| {
            n.as_str()
                .is_some_and(|n| !n.is_empty() && !n.contains('\n'))
        });
        let tags_ok = m.get("tags").is_none_or(|tags| {
            tags.as_array().is_some_and(|tags| {
                tags.iter().enumerate().all(|(i, tag)| {
                    tag.as_str()
                        .is_some_and(|t| !t.is_empty() && !t.contains([',', '\n']))
                        && !tags[..i].contains(tag)
                })
            })
        });
        let kind_ok = match cell.kind {
            Kind::Code => {
                m.get("execution").is_none_or(|e| {
                    e.as_object()
                        .is_some_and(|e| e.values().all(Value::is_string))
                }) && m.get("collapsed").is_none_or(Value::is_boolean)
                    && m.get("scrolled")
                        .is_none_or(|s| s.is_boolean() || s == "auto")
            }
            Kind::Markdown => true,
            Kind::Raw => string(m.get("format")),
        };
        if !name_ok || !tags_ok || !kind_ok || !object(m.get("jupyter")) {
            return Err(unsupported!());
        }
    }
    Ok(())
}

/// `header_to_metadata_and_cell` for Markdown: (metadata, has a jupyter section, first cell line).
fn read_header(lines: &[&str]) -> R<(Map<String, Value>, bool, usize)> {
    let mut header = Vec::new();
    let mut jupyter = Vec::new();
    let mut in_jupyter = false;
    let mut started = false;
    let mut end = None;
    for (i, line) in lines.iter().enumerate() {
        if i == 0 && line.starts_with("#!") {
            return Err(unsupported!());
        }
        if (i == 0 || (i == 1 && !ENCODING.is_match(lines[0]))) && ENCODING.is_match(line) {
            return Err(unsupported!());
        }
        if line.trim().starts_with("<!--") {
            return Err(unsupported!());
        }
        if HEADER.is_match(line) {
            if !started {
                started = true;
                continue;
            }
            end = Some(i);
            break;
        }
        if !started && !line.trim().is_empty() {
            break;
        }
        if JUPYTER.is_match(line) {
            in_jupyter = true;
        } else if !line.is_empty() && !line.starts_with(char::is_whitespace) {
            in_jupyter = false;
        }
        if in_jupyter {
            jupyter.push(*line);
        } else {
            header.push(*line);
        }
    }
    let Some(mut i) = end else {
        return Ok((Map::new(), false, 0));
    };
    if !header.is_empty() {
        return Err(unsupported!());
    }
    let metadata = if jupyter.is_empty() {
        Map::new()
    } else {
        yaml::load_jupyter(&jupyter)?
    };
    if lines.len() > i + 1 && lines[i + 1].chars().all(char::is_whitespace) {
        i += 1;
    }
    Ok((metadata, !jupyter.is_empty(), i + 1))
}

fn check_header_metadata(metadata: &Map<String, Value>) -> R<()> {
    if LEGACY_METADATA.iter().any(|k| metadata.contains_key(*k)) {
        return Err(unsupported!());
    }
    if let Some(jupytext) = metadata.get("jupytext") {
        let jupytext = jupytext.as_object().ok_or(unsupported!())?;
        if jupytext.keys().any(|k| k != "text_representation") {
            return Err(unsupported!());
        }
        if let Some(representation) = jupytext.get("text_representation") {
            let representation = representation.as_object().ok_or(unsupported!())?;
            for (key, value) in representation {
                let ok = match key.as_str() {
                    "extension" => value == ".md",
                    "format_name" => value == "markdown",
                    "format_version" => value.is_string() && value != "1.0" && value != "1.1",
                    "jupytext_version" => value.is_string(),
                    _ => false,
                };
                if !ok {
                    return Err(unsupported!());
                }
            }
        }
    }
    Ok(())
}

/// `set_main_and_cell_language` for `.md`.
fn set_main_and_cell_language(
    metadata: &mut Map<String, Value>,
    cells: &mut [text::ParsedCell],
    main: Option<String>,
) -> R<()> {
    let main = match main {
        Some(main) => main,
        None => {
            let mut counts: Vec<(String, f64)> = vec![("python".into(), 0.5)];
            for cell in cells.iter() {
                if let Some(language) = cell.metadata.get("language") {
                    let language =
                        text::usual_language_name(language.as_str().ok_or(unsupported!())?);
                    match counts.iter_mut().find(|(l, _)| *l == language) {
                        Some((_, count)) => *count += 1.0,
                        None => counts.push((language, 1.0)),
                    }
                }
            }
            let best = counts.iter().map(|(_, c)| *c).fold(f64::MIN, f64::max);
            counts.into_iter().find(|(_, c)| *c == best).unwrap().0
        }
    };
    let kernel_language = metadata
        .get("kernelspec")
        .and_then(Value::as_object)
        .is_some_and(|spec| spec.contains_key("language"));
    if !kernel_language && !cells.is_empty() {
        let jupytext = metadata.entry("jupytext").or_insert_with(|| json!({}));
        jupytext
            .as_object_mut()
            .ok_or(unsupported!())?
            .insert("main_language".into(), json!(main));
    }
    for cell in cells.iter_mut() {
        let Some(language) = cell.metadata.get("language") else {
            continue;
        };
        let language = language.as_str().ok_or(unsupported!())?.to_string();
        if language == main {
            cell.metadata.shift_remove("language");
            continue;
        }
        if text::usual_language_name(&language) == main {
            continue;
        }
        if language.is_empty()
            || (text::is_jupyter_language(&language) && is_listed_language(&language))
        {
            if main == "csharp" {
                return Err(unsupported!());
            }
            cell.metadata.shift_remove("language");
            let header = match cell.metadata.shift_remove("magic_args") {
                Some(args) => format!("%%{language} {}\n", args.as_str().ok_or(unsupported!())?),
                None => format!("%%{language}\n"),
            };
            cell.source.insert_str(0, &header);
        }
    }
    Ok(())
}

/// Membership in `_JUPYTER_LANGUAGES` itself, which is case-sensitive.
fn is_listed_language(language: &str) -> bool {
    text::is_jupyter_language(language)
        && [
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
        ]
        .contains(&language)
}

/// `update_metadata_filters`.
fn update_metadata_filters(
    metadata: &mut Map<String, Value>,
    jupyter_md: bool,
    cells: &[text::ParsedCell],
) -> R<()> {
    if !jupyter_md {
        let mut keys: Vec<&String> = Vec::new();
        for cell in cells {
            for key in cell.metadata.keys() {
                if !JUPYTEXT_CELL_METADATA.contains(&key.as_str()) && !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        // Python builds this list from a set, whose order is not stable for two or more keys.
        if keys.len() > 1 {
            return Err(unsupported!());
        }
        let cell_filter = match keys.first() {
            Some(key) => format!("{key},-all"),
            None => "-all".into(),
        };
        let jupytext = metadata.entry("jupytext").or_insert_with(|| json!({}));
        let jupytext = jupytext.as_object_mut().ok_or(unsupported!())?;
        jupytext.insert("notebook_metadata_filter".into(), json!("-all"));
        jupytext
            .entry("cell_metadata_filter")
            .or_insert(json!(cell_filter));
        return Ok(());
    }
    let defaults: Vec<&str> = DEFAULT_NOTEBOOK_METADATA.split(',').collect();
    let extra: Vec<String> = metadata
        .keys()
        .filter(|k| !defaults.contains(&k.as_str()))
        .cloned()
        .collect();
    if !extra.is_empty() {
        let jupytext = metadata.entry("jupytext").or_insert_with(|| json!({}));
        jupytext
            .as_object_mut()
            .ok_or(unsupported!())?
            .insert("notebook_metadata_filter".into(), json!(extra.join(",")));
    }
    Ok(())
}

fn drop_text_representation(notebook: &mut Value) {
    let metadata = notebook["metadata"].as_object_mut().unwrap();
    if let Some(Value::Object(jupytext)) = metadata.get_mut("jupytext") {
        jupytext.shift_remove("text_representation");
        if jupytext.is_empty() {
            metadata.shift_remove("jupytext");
        }
    }
}

/// The source and ordinal of each requested editor position, as `convert_request` returns them.
fn positioned(notebook: &Value, ranges: &[(Point, Point)], positions: &Value) -> R<Value> {
    let starts: Vec<Point> = ranges.iter().map(|(first, _)| *first).collect();
    let mut found: Vec<(Value, usize)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for entry in positions.as_array().ok_or(unsupported!())? {
        let entry = entry
            .as_array()
            .filter(|e| e.len() == 2)
            .ok_or(unsupported!())?;
        let point = entry[1]
            .as_array()
            .filter(|p| p.len() == 2)
            .ok_or(unsupported!())?;
        let point: Point = (
            point[0].as_u64().ok_or(unsupported!())? as usize,
            point[1].as_u64().ok_or(unsupported!())? as usize,
        );
        let ordinal = starts.partition_point(|start| *start <= point);
        if ordinal == 0 {
            continue;
        }
        let ordinal = ordinal - 1;
        let (first, stop) = ranges[ordinal];
        if point >= stop && !(point == first && first == stop) {
            continue;
        }
        let identity = &entry[0];
        if !(identity.is_number() || identity.is_string()) {
            return Err(unsupported!());
        }
        let key = identity.to_string();
        match index.get(&key) {
            Some(&at) if found[at].1 != ordinal => return Err(unsupported!()),
            Some(_) => {}
            None => {
                index.insert(key, found.len());
                found.push((identity.clone(), ordinal));
            }
        }
    }
    let sources: Vec<&Value> = notebook["cells"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|cell| cell["cell_type"] == "code")
        .map(|cell| &cell["source"])
        .collect();
    let positions: Vec<Value> = found
        .into_iter()
        .map(|(identity, ordinal)| json!([identity, ordinal]))
        .collect();
    Ok(json!({"sources": sources, "positions": positions}))
}

/// `black_invariant`.
fn invariant(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '\n' | ',' | '\'' | '"' | '(' | ')' | '\\'))
        .collect()
}

/// `map_outputs_to_inputs`. Its second and third rules scan a Python set, whose order
/// depends on the interpreter's hash table; a choice between candidates falls back.
fn map_outputs(inputs: &[Value], outputs: &[Value]) -> R<Vec<Option<usize>>> {
    let kind = |cell: &Value| cell["cell_type"].as_str().unwrap_or("").to_string();
    let source = |cell: &Value| cell["source"].as_str().unwrap_or("").to_string();
    let input_text: Vec<String> = inputs.iter().map(|c| invariant(&source(c))).collect();
    let output_text: Vec<String> = outputs.iter().map(|c| invariant(&source(c))).collect();
    let mut map = vec![None; inputs.len()];
    let mut first_unmatched: HashMap<String, usize> = HashMap::new();
    for (i, cell) in inputs.iter().enumerate() {
        let k = kind(cell);
        let from = first_unmatched.get(&k).copied().unwrap_or(0);
        for j in from..outputs.len() {
            if kind(&outputs[j]) == k && input_text[i] == output_text[j] {
                map[i] = Some(j);
                first_unmatched.insert(k, j + 1);
                break;
            }
        }
    }
    let mut unused: BTreeSet<usize> = (0..outputs.len())
        .filter(|j| !map.contains(&Some(*j)))
        .collect();
    for endswith in [false, true] {
        if unused.is_empty() {
            return Ok(map);
        }
        for i in 0..inputs.len() {
            if map[i].is_some() {
                continue;
            }
            let mut found = unused.iter().copied().filter(|&j| {
                kind(&outputs[j]) == kind(&inputs[i]) && {
                    let (reference, test) = (&output_text[j], &input_text[i]);
                    if endswith && !test.is_empty() {
                        reference.ends_with(test.as_str())
                    } else {
                        reference == test
                    }
                }
            });
            let first = found.next();
            if found.next().is_some() {
                return Err(unsupported!());
            }
            if let Some(j) = first {
                map[i] = Some(j);
                unused.remove(&j);
            }
        }
    }
    if unused.is_empty() {
        return Ok(map);
    }
    let mut previous: isize = -1;
    for i in 0..inputs.len() {
        if let Some(j) = map[i] {
            previous = j as isize;
            continue;
        }
        let j = (previous + 1) as usize;
        if !unused.contains(&j) {
            continue;
        }
        if kind(&inputs[i]) == kind(&outputs[j]) && !source(&inputs[i]).trim().is_empty() {
            map[i] = Some(j);
            unused.remove(&j);
            previous = j as isize;
        }
    }
    Ok(map)
}

fn jupytext_string<'a>(metadata: &'a Value, key: &str) -> R<Option<&'a str>> {
    match &metadata["jupytext"][key] {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(unsupported!()),
    }
}

/// `combine_inputs_with_outputs(inputs, existing, fmt="md:markdown")`.
fn combine(inputs: &Value, existing: &Value) -> R<Value> {
    let notebook_filter = jupytext_string(&inputs["metadata"], "notebook_metadata_filter")?;
    let mut metadata = if notebook_filter == Some("-all") {
        existing["metadata"].clone()
    } else {
        restore_metadata(
            &inputs["metadata"],
            &existing["metadata"],
            notebook_filter,
            DEFAULT_NOTEBOOK_METADATA,
        )?
    };
    let metadata_map = metadata.as_object_mut().ok_or(unsupported!())?;
    match metadata_map.get_mut("jupytext") {
        Some(Value::Object(jupytext)) => {
            jupytext.shift_remove("text_representation");
            if jupytext.is_empty() {
                metadata_map.shift_remove("jupytext");
            }
        }
        Some(_) => return Err(unsupported!()),
        None => {}
    }
    let cell_filter = jupytext_string(&metadata, "cell_metadata_filter")?.map(String::from);
    let inputs_cells = inputs["cells"].as_array().unwrap();
    let outputs = existing["cells"].as_array().ok_or(unsupported!())?;
    let map = map_outputs(inputs_cells, outputs)?;
    let mut cells = Vec::with_capacity(inputs_cells.len());
    for (cell, j) in inputs_cells.iter().zip(map) {
        let Some(j) = j else {
            cells.push(cell.clone());
            continue;
        };
        let mut combined = outputs[j].clone();
        combined["source"] = cell["source"].clone();
        combined["metadata"] = restore_metadata(
            &cell["metadata"],
            &outputs[j]["metadata"],
            cell_filter.as_deref(),
            IGNORE_CELL_METADATA,
        )?;
        cells.push(combined);
    }
    Ok(
        json!({"cells": cells, "metadata": metadata, "nbformat": existing["nbformat"],
        "nbformat_minor": existing["nbformat_minor"]}),
    )
}

/// The editor-anchored part of `convert_request`: cells keep the ids the editor knows.
fn combine_anchored(inputs: &Value, existing: &Value, identities: &Value) -> R<Value> {
    let mut source = combine(inputs, existing)?;
    let originals: HashMap<&str, &Value> = existing["cells"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|cell| cell["cell_type"] == "code")
        .filter_map(|cell| Some((cell["id"].as_str()?, cell)))
        .collect();
    let cell_filter =
        jupytext_string(&source["metadata"], "cell_metadata_filter")?.map(String::from);
    let mut anchored = BTreeSet::new();
    let mut reserved: BTreeSet<String> = BTreeSet::new();
    let mut ordinal = 0;
    let input_cells = inputs["cells"].as_array().unwrap();
    for (index, cell) in input_cells.iter().enumerate() {
        if cell["cell_type"] != "code" {
            continue;
        }
        let identity = &identities[ordinal.to_string()];
        ordinal += 1;
        if identity.is_null() {
            continue;
        }
        let id = identity["id"].as_str().ok_or(unsupported!())?;
        let Some(previous) = originals.get(id) else {
            continue;
        };
        if cell["source"] != identity["source"] || reserved.contains(id) {
            return Err(unsupported!());
        }
        let mut combined = (*previous).clone();
        combined["source"] = cell["source"].clone();
        combined["metadata"] = restore_metadata(
            &cell["metadata"],
            &previous["metadata"],
            cell_filter.as_deref(),
            IGNORE_CELL_METADATA,
        )?;
        source["cells"][index] = combined;
        anchored.insert(index);
        reserved.insert(id.to_string());
    }
    let cells = source["cells"].as_array_mut().unwrap();
    for (index, cell) in cells.iter_mut().enumerate() {
        if !anchored.contains(&index) && cell["id"].as_str().is_some_and(|id| reserved.contains(id))
        {
            *cell = input_cells[index].clone();
        }
    }
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notebook::Converter;

    fn python() -> Option<String> {
        std::env::var("IPYNB_TEST_PYTHON").ok()
    }

    fn reference(python: &str) -> Converter {
        Converter::new(
            python,
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("converter.py"),
        )
        .without_markdown()
    }

    /// Equal JSON with equal key order; numbers compare by value, as Python reprints them.
    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
            }
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .zip(y)
                        .all(|((kx, vx), (ky, vy))| kx == ky && same(vx, vy))
            }
            _ => a == b,
        }
    }

    /// New cells get random ids on both sides.
    fn mask_new_ids(mut notebook: Value, known: &BTreeSet<String>) -> Value {
        for cell in notebook["cells"].as_array_mut().into_iter().flatten() {
            if cell["id"].as_str().is_some_and(|id| !known.contains(id)) {
                cell["id"] = json!("new");
            }
        }
        notebook
    }

    struct Tally {
        compared: usize,
        fallback: usize,
        mismatches: Vec<String>,
    }

    impl Tally {
        fn check(
            &mut self,
            label: &str,
            fast: Option<Value>,
            python: &mut Converter,
            request: &Value,
            known: &BTreeSet<String>,
        ) -> Option<Value> {
            let Some(fast) = fast else {
                self.fallback += 1;
                return None;
            };
            self.compared += 1;
            let expected = match python.call(request) {
                Ok(value) => value,
                Err(error) => {
                    self.mismatches
                        .push(format!("{label}: rust answered, python failed: {error}"));
                    return None;
                }
            };
            let (left, right) = if request["op"] == "read" {
                let mut left = fast.clone();
                let mut right = expected.clone();
                left["notebook"] = mask_new_ids(left["notebook"].take(), known);
                right["notebook"] = mask_new_ids(right["notebook"].take(), known);
                (left, right)
            } else if request["op"] == "convert" && request.get("positions").is_none() {
                (
                    mask_new_ids(fast.clone(), known),
                    mask_new_ids(expected.clone(), known),
                )
            } else {
                (fast.clone(), expected.clone())
            };
            if !same(&left, &right) {
                let (left, right) = (left.to_string(), right.to_string());
                let at = left
                    .bytes()
                    .zip(right.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                let from = at.saturating_sub(120);
                self.mismatches.push(format!(
                    "{label}\n  rust:   {}\n  python: {}",
                    &left[from..(at + 200).min(left.len())],
                    &right[from..(at + 200).min(right.len())]
                ));
            }
            Some(expected)
        }
    }

    const SNIPPETS: &[&str] = &[
        "",
        "",
        "```",
        "```python",
        "```bash",
        "```text",
        "````python",
        "~~~",
        "    indented code",
        "<!-- #region -->",
        "<!-- #endregion -->",
        "<!-- #raw -->",
        "<!-- #endraw -->",
        "<!-- #md -->",
        "<!-- #endmd -->",
        "<!-- #region tags=[\"x\"] -->",
        "<!-- #region Some title key=1 -->",
        "%%bash",
        "%%time",
        "%%bash -s arg",
        "%matplotlib inline",
        "'''",
        "\"\"\"",
        "x = '''",
        "# heading",
        "---",
        "jupyter:",
        "```python tags=[\"a\"] key=1",
        "```python active=\"md\"",
        "```python .noeval",
        "```{python}",
        "text with = and {curly}",
        "```R",
        "```PYTHON",
        "```c++",
        "  ",
        "λ unicode ✓",
        "```python a=1.25 b=null",
        "```python magic_args=\"-s x\"",
        "<!-- comment -->",
        "%%",
        "%% x",
        "```python {\"json\": 1}",
        "```python key=value",
        "print('```')",
        "s = \"\"\"",
        "```  ",
    ];

    /// A deterministic sequence of small edits, as a person might type them.
    fn mutate(text: &str, seed: u64) -> String {
        let mut state = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407)
            | 1;
        let mut next = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound.max(1) as u64) as usize
        };
        let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
        for _ in 0..1 + next(5) {
            let at = next(lines.len() + 1);
            match next(4) {
                0 | 1 => lines.insert(at, SNIPPETS[next(SNIPPETS.len())].to_string()),
                2 if at < lines.len() => {
                    lines.remove(at);
                }
                _ if at < lines.len() => {
                    let line = lines[at].clone();
                    lines.insert(at, line);
                }
                _ => lines.push(SNIPPETS[next(SNIPPETS.len())].to_string()),
            }
        }
        let mut text = lines.join("\n");
        match next(3) {
            0 => text.push('\n'),
            1 => text.push_str("\n\n"),
            _ => {}
        }
        text
    }

    fn edited(text: &str) -> String {
        let mut text = text.replacen("\n```python\n", "\n```python\nedited = 1\n", 1);
        text.push_str("\n\n```python\nprint('new cell')\n```\n\nA new paragraph.\n");
        text
    }

    #[test]
    fn floats_print_like_python_repr() {
        for (text, expected) in [
            ("0.1", "0.1"),
            ("1e-05", "1e-05"),
            ("0.0001", "0.0001"),
            ("123.0", "123.0"),
            ("1e16", "1e+16"),
            ("1e15", "1000000000000000.0"),
            ("-2.5e-7", "-2.5e-07"),
            ("1.50", "1.5"),
            ("0.0", "0.0"),
            ("-0.0", "-0.0"),
            ("12345678901234567890.0", "1.2345678901234567e+19"),
            ("7", "7"),
            ("-0", "0"),
        ] {
            let number: serde_json::Number = serde_json::from_str(text).unwrap();
            assert_eq!(yaml::python_number(&number).unwrap(), expected, "{text}");
        }
    }

    /// Run with IPYNB_DIFF_CORPUS=<file listing .ipynb paths> to compare every request type with jupytext.
    #[test]
    fn output_matches_that_depend_on_set_order_fall_back() {
        let md = |source: &str| json!({"cell_type": "markdown", "source": source});
        let inputs = [md("x"), md("<hr />")];
        assert!(map_outputs(&inputs, &[md("a\n<hr />"), md("b\n<hr />")]).is_err());
        assert_eq!(
            map_outputs(&inputs, &[md("a\n<hr />"), md("b")]).unwrap(),
            [None, Some(0)]
        );
    }

    #[test]
    fn edge_texts_match_jupytext() {
        let Some(python) = python() else { return };
        let mut fast = Fast::detect(&python).expect("verified jupytext");
        let mut reference = reference(&python);
        let mut tally = Tally {
            compared: 0,
            fallback: 0,
            mismatches: Vec::new(),
        };
        for text in [
            "``` key=1\nprint(1)",
            "```key=1\nprint(1)\n",
            "``` {\"key\": 1}\nx",
            "```python\nx",
            "```\nx",
            "text\n\n```",
            "```python .noeval\nx",
            "```python .noeval\nx\n```\n\nmore",
        ] {
            let request = json!({"op": "convert", "text": text, "existing": null, "path": null});
            tally.check(
                text,
                fast.handle(&request),
                &mut reference,
                &request,
                &BTreeSet::new(),
            );
        }
        for mismatch in &tally.mismatches {
            eprintln!("{mismatch}");
        }
        assert!(tally.mismatches.is_empty());
        eprintln!("compared {} fallback {}", tally.compared, tally.fallback);
    }

    #[test]
    #[ignore]
    fn matches_jupytext_over_a_corpus() {
        let (Some(python), Ok(list)) = (python(), std::env::var("IPYNB_DIFF_CORPUS")) else {
            return;
        };
        let list = std::fs::read_to_string(list).unwrap();
        let mut fast = Fast::detect(&python).expect("verified jupytext");
        let mut reference = reference(&python);
        let mut tally = Tally {
            compared: 0,
            fallback: 0,
            mismatches: Vec::new(),
        };
        let mut notebooks = 0;
        for path in list.lines().filter(|l| !l.is_empty()) {
            notebooks += 1;
            let read = json!({"op": "read", "path": path});
            let on_disk: BTreeSet<String> = std::fs::read(path)
                .ok()
                .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
                .map(|nb| {
                    nb["cells"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c["id"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let Some(opened) = tally.check(
                &format!("read {path}"),
                fast.handle(&read),
                &mut reference,
                &read,
                &on_disk,
            ) else {
                continue;
            };
            let existing = opened["notebook"].clone();
            let known: BTreeSet<String> = existing["cells"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|c| c["id"].as_str().map(String::from))
                .collect();
            let original = opened["text"].as_str().unwrap();
            let variants: u64 = std::env::var("IPYNB_DIFF_VARIANTS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4);
            let mut texts = vec![
                ("same".to_string(), original.to_string()),
                ("edited".to_string(), edited(original)),
            ];
            texts.extend((0..variants).map(|seed| {
                (
                    format!("mutated {seed}"),
                    mutate(original, seed + notebooks as u64 * 1000),
                )
            }));
            for (kind, text) in texts {
                let lines = text.split('\n').count();
                let positions: Vec<Value> = (0..lines).map(|row| json!([row, [row, 0]])).collect();
                let request = json!({"op": "convert", "text": text, "existing": null, "path": path,
                    "cache": "positions", "positions": positions});
                let Some(positioned) = tally.check(
                    &format!(
                        "positions {kind} {path}\n{}",
                        if kind.starts_with("mutated") {
                            text.as_str()
                        } else {
                            ""
                        }
                    ),
                    fast.handle(&request),
                    &mut reference,
                    &request,
                    &known,
                ) else {
                    continue;
                };
                let code_ids: Vec<&Value> = existing["cells"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|c| c["cell_type"] == "code")
                    .map(|c| &c["id"])
                    .collect();
                let mut identities = Map::new();
                for (ordinal, source) in
                    positioned["sources"].as_array().unwrap().iter().enumerate()
                {
                    if let Some(id) = code_ids.get(ordinal).filter(|id| id.is_string()) {
                        identities.insert(ordinal.to_string(), json!({"id": id, "source": source}));
                    }
                }
                let anchored = kind == "same";
                if kind.starts_with("mutated") {
                    let request =
                        json!({"op": "convert", "text": text, "existing": null, "path": path});
                    tally.check(
                        &format!("plain {kind} {path}\n{text}"),
                        fast.handle(&request),
                        &mut reference,
                        &request,
                        &known,
                    );
                }
                let request = json!({"op": "convert", "text": text, "existing": existing, "path": path,
                    "identities": if anchored { Value::Object(identities) } else { json!({}) }});
                let Some(converted) = tally.check(
                    &format!(
                        "convert {kind} {path}\n{}",
                        if kind.starts_with("mutated") {
                            text.as_str()
                        } else {
                            ""
                        }
                    ),
                    fast.handle(&request),
                    &mut reference,
                    &request,
                    &known,
                ) else {
                    continue;
                };
                let request = json!({"op": "jupytext_action", "path": path, "action": "save", "notebook": converted});
                tally.check(
                    &format!("save {kind} {path}"),
                    fast.handle(&request),
                    &mut reference,
                    &request,
                    &known,
                );
            }
        }
        eprintln!(
            "notebooks {notebooks}, compared requests {}, python fallbacks {}, mismatches {}",
            tally.compared,
            tally.fallback,
            tally.mismatches.len()
        );
        for mismatch in tally.mismatches.iter().take(15) {
            eprintln!("{mismatch}");
        }
        assert!(tally.mismatches.is_empty());
    }
}
