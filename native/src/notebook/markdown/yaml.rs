//! The YAML subset that PyYAML `safe_dump` writes for ordinary notebook headers.
use super::{R, Unsupported, unsupported};
use regex::Regex;
use serde_json::{Map, Number, Value};
use std::sync::LazyLock;

static BOOL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF)$")
        .unwrap()
});
static INT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)$").unwrap()
});
static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))$").unwrap()
});
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?)$").unwrap()
});

/// Text PyYAML both writes unquoted and reads back as the same string in block context.
fn plain(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '('))
        && chars.all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '(' | ')' | '+' | '-' | ' ')
        })
        && !text.ends_with(' ')
        && !text.contains("  ")
}

fn implicit(text: &str) -> bool {
    BOOL.is_match(text)
        || INT.is_match(text)
        || FLOAT.is_match(text)
        || TIMESTAMP.is_match(text)
        || matches!(text, "null" | "Null" | "NULL")
}

fn scalar(value: &Value) -> R<String> {
    Ok(match value {
        Value::Null => "null".into(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => integer(number)?.to_string(),
        Value::String(text) if text.is_empty() => "''".into(),
        Value::String(text) if plain(text) && implicit(text) => format!("'{text}'"),
        Value::String(text) if plain(text) => text.clone(),
        Value::Object(map) if map.is_empty() => "{}".into(),
        _ => return Err(unsupported!()),
    })
}

/// Only integers keep one spelling through Python; floats print with `repr`.
pub(super) fn integer(number: &Number) -> R<&str> {
    let text = number.as_str();
    let digits = text.strip_prefix('-').unwrap_or(text);
    let canonical = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
        && text != "-0";
    if canonical {
        Ok(text)
    } else {
        Err(unsupported!())
    }
}

/// Python's `repr(float(text))`: shortest round-trip digits, exponent outside 1e-4..1e16.
pub(super) fn float_repr(number: &Number) -> R<String> {
    let value = number
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or(unsupported!())?;
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let point = exponent.parse::<i32>().unwrap() + 1;
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let body = if value == 0.0 {
        "0.0".to_string()
    } else if point <= -4 || point > 16 {
        let tail = if digits.len() > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        let e = point - 1;
        format!(
            "{}{tail}e{}{:02}",
            &digits[..1],
            if e < 0 { '-' } else { '+' },
            e.abs()
        )
    } else if point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else if digits.len() as i32 <= point {
        format!(
            "{digits}{}.0",
            "0".repeat((point - digits.len() as i32) as usize)
        )
    } else {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    };
    Ok(format!("{sign}{body}"))
}

/// The JSON spelling Python's `json.dumps` gives this number.
pub(super) fn python_number(number: &Number) -> R<String> {
    let text = number.as_str();
    let integral = text
        .bytes()
        .enumerate()
        .all(|(i, b)| b.is_ascii_digit() || (i == 0 && b == b'-'));
    if integral && text != "-" {
        let digits = text.strip_prefix('-').unwrap_or(text);
        let digits = digits.trim_start_matches('0');
        let digits = if digits.is_empty() { "0" } else { digits };
        let negative = text.starts_with('-') && digits != "0";
        return Ok(format!("{}{digits}", if negative { "-" } else { "" }));
    }
    float_repr(number)
}

/// `yaml.safe_dump(value, default_flow_style=False).splitlines()` for a mapping.
pub(super) fn dump(map: &Map<String, Value>, indent: usize, lines: &mut Vec<String>) -> R<()> {
    let mut keys: Vec<_> = map.keys().collect();
    keys.sort();
    for key in keys {
        if !plain(key) || implicit(key) {
            return Err(unsupported!());
        }
        let pad = " ".repeat(indent);
        match &map[key] {
            Value::Object(child) if !child.is_empty() => {
                lines.push(format!("{pad}{key}:"));
                dump(child, indent + 2, lines)?;
            }
            value => {
                let text = scalar(value)?;
                let line = format!("{pad}{key}: {text}");
                // PyYAML folds long scalars at spaces past column 80.
                if line.chars().count() > 80 && text.contains(' ') {
                    return Err(unsupported!());
                }
                lines.push(line);
            }
        }
    }
    Ok(())
}

fn parse_scalar(text: &str) -> R<Value> {
    if text == "''" {
        return Ok(Value::String(String::new()));
    }
    if text == "{}" {
        return Ok(Value::Object(Map::new()));
    }
    if let Some(inner) = text.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')) {
        return if plain(inner) {
            Ok(Value::String(inner.into()))
        } else {
            Err(unsupported!())
        };
    }
    if !plain(text) {
        return Err(unsupported!());
    }
    if BOOL.is_match(text) {
        return Ok(Value::Bool(matches!(
            text,
            "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON"
        )));
    }
    if matches!(text, "null" | "Null" | "NULL") {
        return Ok(Value::Null);
    }
    if INT.is_match(text) {
        let number: Number = text.parse().map_err(|_| unsupported!())?;
        integer(&number)?;
        return Ok(Value::Number(number));
    }
    if FLOAT.is_match(text) || TIMESTAMP.is_match(text) {
        return Err(unsupported!());
    }
    Ok(Value::String(text.into()))
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn blank(line: &str) -> bool {
    line.trim_matches(' ').is_empty()
}

fn block(lines: &[&str], at: &mut usize, indent: usize) -> R<Map<String, Value>> {
    let mut map = Map::new();
    while *at < lines.len() {
        let line = lines[*at];
        if blank(line) {
            *at += 1;
            continue;
        }
        let depth = indentation(line);
        if depth < indent {
            break;
        }
        if depth > indent || line.contains('\t') || line.contains('#') {
            return Err(unsupported!());
        }
        let content = line[depth..].trim_end_matches(' ');
        let (key, rest) = content.split_once(':').ok_or(unsupported!())?;
        if !plain(key) || implicit(key) || !(rest.is_empty() || rest.starts_with(' ')) {
            return Err(unsupported!());
        }
        *at += 1;
        let rest = rest.trim_start_matches(' ');
        let value = if rest.is_empty() {
            let next = lines[*at..].iter().find(|line| !blank(line));
            match next.map(|line| indentation(line)) {
                Some(child) if child > indent => Value::Object(block(lines, at, child)?),
                _ => Value::Null,
            }
        } else {
            parse_scalar(rest)?
        };
        if map.insert(key.into(), value).is_some() {
            return Err(unsupported!());
        }
    }
    Ok(map)
}

/// `yaml.safe_load("\n".join(lines))["jupyter"]` for the header's `jupyter:` section.
pub(super) fn load_jupyter(lines: &[&str]) -> R<Map<String, Value>> {
    let mut at = 0;
    let root = block(lines, &mut at, 0)?;
    if at != lines.len() || root.len() != 1 {
        return Err(unsupported!());
    }
    match root.into_iter().next() {
        Some((key, Value::Object(map))) if key == "jupyter" => Ok(map),
        _ => Err(unsupported!()),
    }
}
