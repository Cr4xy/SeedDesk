//! Lexical views shared by the deployment walk, without interpreting macros.

use super::{include_trivia, module_character_literal_end};
use anyhow::{ensure, Context, Result};
use std::{borrow::Cow, ops::Range, rc::Rc};

struct Literal {
    span: Range<usize>,
    // An unknown macro or attribute may interpret literal text as code. Keep
    // the old reference approximation there, rather than guessing its meaning.
    opaque: bool,
    module_path: bool,
    comment: bool,
}

#[derive(Clone, Copy, Default)]
struct Delimiter {
    opaque: bool,
    module_path: bool,
}

pub(super) struct RustSource {
    source: Rc<str>,
    code: String,
    literals: Vec<Literal>,
}

impl RustSource {
    pub(super) fn new(source: Rc<str>) -> Result<Self> {
        let mut code = source.as_bytes().to_vec();
        let mut literals = Vec::new();
        let mut delimiters = Vec::<Delimiter>::new();
        let mut position = 0;
        let mut macro_pending = false;
        let mut attribute_pending = false;
        let mut item_generator = false;
        while position < source.len() {
            let start = position;
            let rest = &source[position..];
            if rest.starts_with("//") || rest.starts_with("/*") {
                include_trivia(&source, &mut position)?;
                // Doc comments are macro attribute tokens; retain the whole trivia span
                // conservatively if any doc marker appears.
                let trivia = &source[start..position];
                if ["///", "//!", "/**", "/*!"]
                    .iter()
                    .any(|marker| trivia.contains(marker))
                {
                    literals.push(Literal {
                        span: start..position,
                        opaque: delimiters.last().is_some_and(|context| context.opaque),
                        module_path: false,
                        comment: true,
                    });
                }
                mask(&mut code[start..position]);
                continue;
            }
            if let Some(end) = literal_end(&source, position)? {
                let context = delimiters.last().copied().unwrap_or_default();
                literals.push(Literal {
                    span: start..end,
                    opaque: context.opaque,
                    module_path: context.module_path,
                    comment: false,
                });
                mask(&mut code[start..end]);
                position = end;
                continue;
            }
            let c = rest.chars().next().unwrap();
            position += c.len_utf8();
            match c {
                '#' => attribute_pending = true,
                '!' => macro_pending = !attribute_pending,
                '(' | '[' | '{' => {
                    let parent = delimiters.last().copied().unwrap_or_default();
                    let attribute = attribute_pending && c == '[';
                    let mut name = position;
                    if attribute {
                        include_trivia(&source, &mut name)?;
                    }
                    let attribute_name = super::leading_identifier(&source[name..]).unwrap_or("");
                    // Non-builtin attribute/derive macros receive the following item, so treat
                    // subsequent literals as non-inert.
                    if attribute && !builtin_attribute(attribute_name) {
                        item_generator = true;
                    }
                    delimiters.push(Delimiter {
                        opaque: parent.opaque
                            || macro_pending
                            || (attribute && attribute_name != "doc"),
                        module_path: attribute && attribute_name == "path",
                    });
                    macro_pending = false;
                    attribute_pending = false;
                }
                ')' | ']' | '}' => {
                    delimiters.pop();
                    macro_pending = false;
                }
                ';' | '=' | ',' => {
                    macro_pending = false;
                    attribute_pending = false;
                }
                _ if c.is_whitespace() => {}
                _ if c.is_alphanumeric() || c == '_' => {
                    // Consume full identifiers so trailing `r`/`b`/`c` in a word cannot trigger
                    // raw/byte string lexing.
                    while source[position..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    {
                        position += source[position..].chars().next().unwrap().len_utf8();
                    }
                }
                _ => {}
            }
        }
        if item_generator {
            for literal in &mut literals {
                literal.opaque = true;
            }
        }
        Ok(Self {
            source,
            code: String::from_utf8(code).expect("masking preserves UTF-8"),
            literals,
        })
    }

    /// Offsets and line breaks agree with the source. Comments, character
    /// literals and string contents cannot become declarations or macros.
    pub(super) fn code(&self) -> &str {
        &self.code
    }

    pub(super) fn references(&self) -> Cow<'_, str> {
        self.with_literals(|literal| literal.opaque)
    }

    pub(super) fn declarations(&self) -> Cow<'_, str> {
        // Exclude comments even when opaque to generators, so doc/block comments aren't read as
        // `mod`s.
        self.with_literals(|literal| !literal.comment && (literal.module_path || literal.opaque))
    }

    fn with_literals(&self, keep: impl Fn(&Literal) -> bool) -> Cow<'_, str> {
        let mut text = None;
        for literal in self.literals.iter().filter(|literal| keep(literal)) {
            let bytes = text.get_or_insert_with(|| self.code.as_bytes().to_vec());
            bytes[literal.span.clone()]
                .copy_from_slice(&self.source.as_bytes()[literal.span.clone()]);
        }
        text.map_or(Cow::Borrowed(&self.code), |bytes| {
            Cow::Owned(String::from_utf8(bytes).expect("restoring literals preserves UTF-8"))
        })
    }

    pub(super) fn literals(&self) -> impl Iterator<Item = &str> {
        self.literals
            .iter()
            .map(|literal| &self.source[literal.span.clone()])
    }
}

fn builtin_attribute(name: &str) -> bool {
    // Omit `cfg_attr` intentionally: unexpanded, it can apply an arbitrary procedural attribute.
    matches!(
        name,
        "doc"
            | "path"
            | "cfg"
            | "allow"
            | "expect"
            | "warn"
            | "deny"
            | "forbid"
            | "inline"
            | "cold"
            | "must_use"
            | "macro_export"
            | "macro_use"
            | "test"
            | "ignore"
            | "should_panic"
            | "repr"
            | "non_exhaustive"
            | "deprecated"
            | "track_caller"
            | "no_mangle"
            | "export_name"
            | "link"
            | "link_name"
            | "link_section"
            | "used"
    )
}

fn mask(bytes: &mut [u8]) {
    for byte in bytes {
        if !matches!(*byte, b'\n' | b'\r') {
            *byte = b' ';
        }
    }
}

fn literal_end(source: &str, start: usize) -> Result<Option<usize>> {
    let bytes = source.as_bytes();
    let mut position = start;
    if matches!(bytes[position], b'b' | b'c') {
        position += 1;
    }
    if bytes.get(position) == Some(&b'r')
        && source[position + 1..]
            .trim_start_matches('#')
            .starts_with('"')
    {
        position += 1;
        let hashes = source[position..]
            .bytes()
            .take_while(|byte| *byte == b'#')
            .count();
        ensure!(hashes <= 255, "raw source literal has too many delimiters");
        position += hashes + 1;
        let closing = format!("\"{}", "#".repeat(hashes));
        let length = source[position..]
            .find(&closing)
            .context("unterminated raw source literal")?;
        return Ok(Some(position + length + closing.len()));
    }
    if bytes.get(position) == Some(&b'\'') {
        return Ok(module_character_literal_end(source, position));
    }
    if bytes.get(position) != Some(&b'"') {
        return Ok(None);
    }
    position += 1;
    while position < source.len() {
        let c = source[position..].chars().next().unwrap();
        position += c.len_utf8();
        match c {
            '"' => return Ok(Some(position)),
            '\\' => {
                let escaped = source[position..]
                    .chars()
                    .next()
                    .context("unterminated source escape")?;
                position += escaped.len_utf8();
            }
            _ => {}
        }
    }
    anyhow::bail!("unterminated source literal")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_separate_inert_text_from_code_and_opaque_macro_inputs() {
        let source = RustSource::new(
            r###"// fixture_ghost::run();
/* outer /* nested */ fixture_ghost::run(); */
const TEXT: &str = r#"fixture_ghost::run();
mod fixture_ghost;
include!(unknown);"#;
#[doc = "fixture_ghost::run()"]
#[path = "fixture_leaf.rs"] mod fixture_leaf;
fn run<'a>() { let c = '"'; fixture_leaf /* gap */ ::run(); }
fixture_generate!("fixture_generated::run()");
macro_rules! fixture_macro { () => { fixture_generate!(r"fixture_nested::run()"); }; }
"###
            .into(),
        )
        .unwrap();
        assert!(!source.references().contains("fixture_ghost"));
        assert!(!source.declarations().contains("fixture_ghost"));
        assert!(source.declarations().contains("\"fixture_leaf.rs\""));
        assert!(source.references().contains("fixture_generated::run()"));
        assert!(source.references().contains("fixture_nested::run()"));
        assert!(source.code().contains("fixture_leaf           ::run()"));
        assert!(!source.code().contains("include!"));
    }

    #[test]
    fn raw_byte_c_and_character_literals_share_one_boundary_reader() {
        for text in [
            "r\"/*\"",
            "br#\"/*\"#",
            "cr##\"/*\"##",
            "b\"\\xFF\"",
            "c\"/*\"",
            "'\\u{22}'",
            "b'\\x22'",
            "'\"'",
        ] {
            let original = format!("const A = {text};\nmod fixture_leaf;");
            let source = RustSource::new(original.clone().into()).unwrap();
            assert_eq!(source.code().len(), original.len());
            assert!(source.code().ends_with("mod fixture_leaf;"));
            assert!(!source.code().contains("/*"));
        }
        for text in ["/* unfinished", "r#\"unfinished", "\"unfinished"] {
            assert!(RustSource::new(text.into()).is_err());
        }
    }

    #[test]
    fn item_generators_keep_literals_outside_their_attribute_arguments() {
        for attribute in [
            "#[fixture_generate]",
            "#[derive(Fixture)]",
            "#[cfg_attr(feature = \"fixture\", fixture_generate)]",
        ] {
            let source = RustSource::new(
                format!("{attribute}\nconst VALUE: &str = \"fixture_generated::run()\";").into(),
            )
            .unwrap();
            assert!(source.references().contains("fixture_generated::run()"));
        }
        let source = RustSource::new(
            "#[derive(Fixture)]\n/// fixture_generated::run()\nstruct Item;".into(),
        )
        .unwrap();
        assert!(source.references().contains("fixture_generated::run()"));
    }

    #[test]
    fn generator_doc_inputs_do_not_restore_comments_as_declarations() {
        let source = RustSource::new(
            "#[derive(Fixture)]\n/* ordinary\n * comment\n */\n/// fixture_generated::run()\n/**\nmod fixture_ghost;\n*/\nstruct Item;\nmod fixture_leaf;".into(),
        )
        .unwrap();
        assert!(source.references().contains("fixture_generated::run()"));
        assert!(!source.declarations().contains("/*"));
        assert!(!source.declarations().contains("mod fixture_ghost;"));
        assert_eq!(
            super::super::parse_declarations(
                &source,
                &super::super::ModuleFile::beside_file("src/lib.rs"),
            )
            .unwrap()
            .into_iter()
            .map(|declaration| declaration.name)
            .collect::<Vec<_>>(),
            ["fixture_leaf"]
        );
    }
}
