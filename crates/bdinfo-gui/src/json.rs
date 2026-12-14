//! A tiny JSON value tree and writer.
//!
//! The workspace builds offline with no third-party crates, so the documents
//! this server emits are assembled here rather than through a serialisation
//! framework. Everything the GUI needs fits in the small enum below.

use std::fmt::Write as _;

/// A JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    /// An object from `(key, value)` pairs, preserving insertion order.
    #[must_use]
    pub fn obj(fields: Vec<(&str, Json)>) -> Self {
        Self::Obj(
            fields
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    /// A string value.
    #[must_use]
    pub fn str(value: impl Into<String>) -> Self {
        Self::Str(value.into())
    }

    /// A string value, or `null` for `None`.
    #[must_use]
    pub fn opt_str(value: Option<&str>) -> Self {
        value.map_or(Self::Null, Self::str)
    }

    /// Render compactly; the payloads here are small enough that readability of
    /// the wire format does not matter and no trailing newline is wanted.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Int(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Uint(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Float(value) => {
                if value.is_finite() {
                    let _ = write!(out, "{value}");
                } else {
                    // NaN and infinities have no JSON spelling.
                    out.push_str("null");
                }
            }
            Self::Str(value) => write_string(out, value),
            Self::Arr(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Self::Obj(fields) => {
                out.push('{');
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_string(out, key);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

/// Write a quoted, escaped JSON string.
///
/// `<` is escaped as well so the payload can be dropped into HTML without
/// closing a script block by accident.
fn write_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_nested_objects_and_escapes() {
        let value = Json::obj(vec![
            ("name", Json::str("a \"quoted\" \\ path")),
            ("size", Json::Uint(4_270_162_784)),
            ("ok", Json::Bool(true)),
            ("none", Json::Null),
            (
                "list",
                Json::Arr(vec![Json::Float(1.5), Json::Int(-3), Json::str("x")]),
            ),
            ("tab", Json::str("a\tb\nc")),
        ]);

        assert_eq!(
            value.render(),
            r#"{"name":"a \"quoted\" \\ path","size":4270162784,"ok":true,"none":null,"list":[1.5,-3,"x"],"tab":"a\tb\nc"}"#
        );
    }

    #[test]
    fn non_finite_floats_become_null() {
        let value = Json::Arr(vec![Json::Float(f64::NAN), Json::Float(f64::INFINITY)]);
        assert_eq!(value.render(), "[null,null]");
    }

    #[test]
    fn angle_brackets_survive_script_embedding() {
        let value = Json::str("</script>");
        assert_eq!(value.render(), "\"\\u003c/script\\u003e\"");
    }
}
