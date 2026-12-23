//! Reads and edits UCI files. Everything outside the edited sections, comments
//! included, is kept byte for byte. Syntax we do not fully understand is an
//! error: refusing to edit beats corrupting a router's config.

use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Scalar(String),
    List(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub kind: String,
    pub options: BTreeMap<String, Value>,
}

impl Section {
    pub fn fingerprint(&self) -> Vec<u8> {
        let text = format!("{} {:?}", self.kind, self.options);
        ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
            .as_ref()
            .into()
    }
}

#[derive(Debug)]
struct Entry {
    name: Option<String>,
    section: Section,
    /// From the `config` line to the end of the last option.
    span: Range<usize>,
}

#[derive(Debug)]
pub struct Document {
    text: String,
    entries: Vec<Entry>,
}

impl Document {
    pub fn parse(text: String) -> Result<Self, String> {
        let mut entries: Vec<Entry> = Vec::new();
        let mut pos = 0;
        while pos < text.len() {
            let start = pos;
            let (words, end) = read_line(&text, pos)?;
            pos = end;
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            match (words.as_slice(), entries.last_mut()) {
                ([], _) => {}
                (["config", kind, name @ ..], _) if name.len() <= 1 => entries.push(Entry {
                    name: name
                        .first()
                        .filter(|n| !n.is_empty())
                        .map(|n| n.to_string()),
                    section: Section {
                        kind: kind.to_string(),
                        options: BTreeMap::new(),
                    },
                    span: start..end,
                }),
                (["option", key, value], Some(entry)) => {
                    let value = Value::Scalar(value.to_string());
                    entry.section.options.insert(key.to_string(), value);
                    entry.span.end = end;
                }
                (["list", key, value], Some(entry)) => {
                    let slot = entry
                        .section
                        .options
                        .entry(key.to_string())
                        .or_insert_with(|| Value::List(Vec::new()));
                    if let Value::Scalar(first) = slot {
                        *slot = Value::List(vec![std::mem::take(first)]);
                    }
                    if let Value::List(values) = slot {
                        values.push(value.to_string());
                    }
                    entry.span.end = end;
                }
                _ => {
                    let line = text[..start].matches('\n').count() + 1;
                    return Err(format!("unsupported syntax on line {line}"));
                }
            }
        }
        Ok(Self { text, entries })
    }

    /// Fails if the name is used twice: libuci merges those, we do not.
    pub fn get(&self, name: &str) -> Result<Option<&Section>, String> {
        Ok(self.find(name)?.map(|e| &e.section))
    }

    /// All sections. The name is empty for those without one.
    pub fn sections(&self) -> impl Iterator<Item = (&str, &Section)> {
        let entries = self.entries.iter();
        entries.map(|e| (e.name.as_deref().unwrap_or_default(), &e.section))
    }

    /// Gives a name to the first section of this type without one that has this
    /// fingerprint. False if there is none.
    pub fn name_unnamed(
        &mut self,
        kind: &str,
        fingerprint: &[u8],
        name: &str,
    ) -> Result<bool, String> {
        let found = self.entries.iter().find(|e| {
            e.name.is_none() && e.section.kind == kind && e.section.fingerprint() == fingerprint
        });
        let Some(entry) = found else {
            return Ok(false);
        };
        let mut text = self.text.clone();
        text.replace_range(entry.span.clone(), &render(name, &entry.section));
        *self = Self::parse(text)?;
        Ok(true)
    }

    /// All sections of a type. The name is empty for those without one.
    pub fn of_kind<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = (&'a str, &'a Section)> {
        self.entries
            .iter()
            .filter(move |e| e.section.kind == kind)
            .map(|e| (e.name.as_deref().unwrap_or_default(), &e.section))
    }

    fn find(&self, name: &str) -> Result<Option<&Entry>, String> {
        let mut found = self
            .entries
            .iter()
            .filter(|e| e.name.as_deref() == Some(name));
        match (found.next(), found.next()) {
            (_, Some(_)) => Err(format!("section '{name}' is defined twice")),
            (entry, None) => Ok(entry),
        }
    }

    /// Replaces, adds (`Some`) or removes (`None`) a named section.
    pub fn set(&mut self, name: &str, section: Option<&Section>) -> Result<(), String> {
        let new = section.map(|s| render(name, s)).unwrap_or_default();
        let mut text = std::mem::take(&mut self.text);
        match self.find(name) {
            Ok(Some(entry)) => {
                let mut span = entry.span.clone();
                // Together with the empty line that came with it.
                if section.is_none() && text[..span.start].ends_with("\n\n") {
                    span.start -= 1;
                }
                text.replace_range(span, &new);
            }
            Ok(None) if section.is_some() => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push('\n');
                text.push_str(&new);
            }
            Ok(None) => {}
            Err(e) => {
                self.text = text;
                return Err(e);
            }
        }
        *self = Self::parse(text)?;
        Ok(())
    }

    pub fn into_text(self) -> String {
        self.text
    }
}

fn render(name: &str, section: &Section) -> String {
    let mut out = format!("config {} {}\n", section.kind, quote(name));
    for (key, value) in &section.options {
        match value {
            Value::Scalar(v) => out.push_str(&format!("\toption {key} {}\n", quote(v))),
            Value::List(vs) => {
                for v in vs {
                    out.push_str(&format!("\tlist {key} {}\n", quote(v)));
                }
            }
        }
    }
    out
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Splits one logical line into words. Returns them and the start of the next
/// line. Quoted words may span lines.
fn read_line(text: &str, start: usize) -> Result<(Vec<String>, usize), String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut comment = false;
    let mut chars = text[start..].char_indices();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (None, '\n') => {
                words.extend(word);
                return Ok((words, start + i + 1));
            }
            _ if comment => {}
            (Some('\''), c) if c != '\'' => word.get_or_insert_default().push(c),
            (Some(q), c) if q == c => quote = None,
            (_, '\\') => {
                let (_, escaped) = chars.next().ok_or("file ends in a backslash")?;
                word.get_or_insert_default().push(escaped);
            }
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '#') if word.is_none() => comment = true,
            (None, '#' | ';') => return Err(format!("unsupported unquoted '{c}'")),
            (None, c) if c.is_ascii_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    words.extend(word);
    Ok((words, text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETWORK: &str = "# keep me\nconfig interface 'lan'\n\toption device 'br-lan'\n\tlist dns 1.1.1.1\n\tlist dns \"8.8.8.8\"\n\n# about wan\nconfig interface wan\n\toption proto 'dhcp' # why\n\nconfig device\n\toption name 'br-lan'\n";

    fn section(options: &[(&str, &str)]) -> Section {
        Section {
            kind: "interface".into(),
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), Value::Scalar(v.to_string())))
                .collect(),
        }
    }

    #[test]
    fn parses_quotes_lists_and_comments() {
        let doc = Document::parse(NETWORK.into()).unwrap();
        let lan = doc.get("lan").unwrap().unwrap();
        assert_eq!(lan.kind, "interface");
        assert_eq!(
            lan.options["dns"],
            Value::List(vec!["1.1.1.1".into(), "8.8.8.8".into()])
        );
        assert_eq!(
            doc.get("wan").unwrap(),
            Some(&section(&[("proto", "dhcp")]))
        );
        assert_eq!(doc.get("nope").unwrap(), None);
    }

    #[test]
    fn edits_leave_the_rest_alone() {
        let mut doc = Document::parse(NETWORK.into()).unwrap();
        doc.set("wan", Some(&section(&[("proto", "none")])))
            .unwrap();
        assert_eq!(
            doc.into_text(),
            NETWORK.replace(
                "config interface wan\n\toption proto 'dhcp' # why\n",
                "config interface 'wan'\n\toption proto 'none'\n"
            )
        );
        let mut doc = Document::parse(NETWORK.into()).unwrap();
        doc.set("wan", None).unwrap();
        assert!(doc.get("wan").unwrap().is_none());
        assert!(doc.into_text().contains("# about wan\n\nconfig device"));

        let mut doc = Document::parse(NETWORK.into()).unwrap();
        for new in [Some(section(&[("proto", "none")])), None] {
            for name in ["one", "two"] {
                doc.set(name, new.as_ref()).unwrap();
            }
        }
        assert_eq!(doc.into_text(), NETWORK);
    }

    #[test]
    fn awkward_values_round_trip() {
        let s = section(&[("a", "it's; #1 \\ \"q\""), ("b", ""), ("c", "Wi-Fi ☕")]);
        let mut doc = Document::parse("config x 'y'".into()).unwrap();
        doc.set("new", Some(&s)).unwrap();
        assert_eq!(doc.get("new").unwrap(), Some(&s));
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        for text in [
            "package x\n",
            "option a b\n",
            "config a 'b\n",
            "config a b; option c d\n",
        ] {
            assert!(Document::parse(text.into()).is_err(), "{text}");
        }
        let twice = Document::parse("config a b\nconfig a b\n".into()).unwrap();
        assert!(twice.get("b").is_err());
    }
}
