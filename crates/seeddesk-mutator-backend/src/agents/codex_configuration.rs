//! Parses TOML 1.0 plus Codex TOML 1.1 extensions (\e, \xHH, multiline/trailing-comma inline
//! tables, BOM) to disable config.toml MCP servers Codex would otherwise merge.

use anyhow::{anyhow, Result};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// The largest configuration file read. Codex's own configuration is a few
/// kilobytes; a larger one is refused rather than read without bound.
pub const MAX_CODEX_CONFIGURATION_BYTES: u64 = 1024 * 1024;

const MAX_VALUE_NESTING: usize = 64;

#[cfg(test)]
pub fn declared_mcp_servers_in(path: &Path) -> Result<Vec<String>> {
    declared_mcp_servers_at(path, path)
}

/// Refuses symlinks via O_NOFOLLOW; host reads outside the sandbox where a link could resolve
/// differently than inside.
pub fn declared_mcp_servers_at(path: &Path, named: &Path) -> Result<Vec<String>> {
    let refused = |reason: &str, remedy: &str| {
        anyhow!(
            "Codex was not started, because SeedDesk could not read which MCP servers {} \
             declares and so could not switch them off for this chat: {reason}. {remedy}",
            named.display()
        )
    };
    let not_ordinary = || {
        refused(
            "it is not an ordinary file",
            "Replace it with an ordinary file, then try again.",
        )
    };
    let symbolic_link = || {
        refused(
            "it is a symbolic link",
            "Replace the link with a copy of the file it points to, then try again.",
        )
    };
    let unopenable = |error: io::Error| {
        refused(
            &format!("it could not be read ({})", error.kind()),
            "Make it readable, then try again.",
        )
    };
    let too_large = || refused("it is larger than 1 MiB", "Shorten it, then try again.");
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unopenable(error)),
        Ok(metadata) if metadata.file_type().is_symlink() => return Err(symbolic_link()),
        Ok(metadata) if !metadata.is_file() => return Err(not_ordinary()),
        Ok(_) => {}
    }
    // The name can be replaced between the look above and this open; the
    // flags keep a link or a pipe put there from being followed or waited on.
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Err(symbolic_link()),
        Err(error) => return Err(unopenable(error)),
    };
    let metadata = file.metadata().map_err(unopenable)?;
    if !metadata.is_file() {
        return Err(not_ordinary());
    }
    if metadata.len() > MAX_CODEX_CONFIGURATION_BYTES {
        return Err(too_large());
    }
    let bytes = read_bounded(file).map_err(unopenable)?;
    if bytes.len() as u64 > MAX_CODEX_CONFIGURATION_BYTES {
        return Err(too_large());
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Err(refused(
            "it is not UTF-8 text",
            "Save it as UTF-8, then try again.",
        ));
    };
    declared_mcp_servers(&text)
        .map_err(|problem| refused(&problem.to_string(), "Correct that line, then try again."))
}

fn read_bounded(file: File) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_CODEX_CONFIGURATION_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Where and why a configuration could not be read, worded to follow
/// "could not switch them off for this chat:".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableConfiguration {
    pub line: usize,
    pub problem: String,
}

impl fmt::Display for UnreadableConfiguration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {} {}", self.line, self.problem)
    }
}

/// Decodes declared MCP server names from [mcp_servers] headers, keys, and root inline tables in
/// first-seen order; on ambiguity errs toward over-reporting so Codex refuses to start rather than
/// running an undeclared server.
pub fn declared_mcp_servers(text: &str) -> Result<Vec<String>, UnreadableConfiguration> {
    let mut scanner = Scanner {
        text,
        position: text
            .strip_prefix('\u{feff}')
            .map_or(0, |_| '\u{feff}'.len_utf8()),
    };
    let mut names = Vec::new();
    let mut table = Table::Root;
    loop {
        scanner.skip_whitespace();
        match scanner.peek() {
            None => return Ok(names),
            Some('\n' | '\r') => scanner.newline()?,
            Some('#') => scanner.skip_comment(),
            Some('[') => {
                table = scanner.header(&mut names)?;
                scanner.end_of_line()?;
            }
            Some(_) => {
                scanner.key_value(table, &mut names)?;
                scanner.end_of_line()?;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    Root,
    Servers,
    Other,
}

const SERVERS: &str = "mcp_servers";

struct Scanner<'a> {
    text: &'a str,
    position: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn peek_second(&self) -> Option<char> {
        self.text[self.position..].chars().nth(1)
    }

    fn rest_starts_with(&self, prefix: &str) -> bool {
        self.text[self.position..].starts_with(prefix)
    }

    fn next(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.position += character.len_utf8();
        Some(character)
    }

    /// The next character, unless the line or the text ends first; then the
    /// problem, reported on the line that ended rather than the next one.
    fn next_on_this_line(&mut self, problem: &str) -> Result<char, UnreadableConfiguration> {
        match self.peek() {
            Some('\n' | '\r') | None => Err(self.problem(problem)),
            Some(character) => {
                self.position += character.len_utf8();
                Ok(character)
            }
        }
    }

    fn problem(&self, problem: impl Into<String>) -> UnreadableConfiguration {
        UnreadableConfiguration {
            line: self.text[..self.position].matches('\n').count() + 1,
            problem: problem.into(),
        }
    }

    fn expect(&mut self, expected: char, problem: &str) -> Result<(), UnreadableConfiguration> {
        if self.peek() == Some(expected) {
            self.position += 1;
            Ok(())
        } else {
            Err(self.problem(problem))
        }
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.position += 1;
        }
    }

    fn newline(&mut self) -> Result<(), UnreadableConfiguration> {
        if self.rest_starts_with("\r\n") {
            self.position += 2;
        } else if self.rest_starts_with("\n") {
            self.position += 1;
        } else {
            return Err(self.problem("has a carriage return that does not end the line"));
        }
        Ok(())
    }

    fn skip_comment(&mut self) {
        let rest = &self.text[self.position..];
        self.position += rest.find('\n').unwrap_or(rest.len());
        if self.text[..self.position].ends_with('\r') {
            self.position -= 1;
        }
    }

    fn skip_blank(&mut self) -> Result<(), UnreadableConfiguration> {
        loop {
            self.skip_whitespace();
            match self.peek() {
                Some('\n' | '\r') => self.newline()?,
                Some('#') => self.skip_comment(),
                _ => return Ok(()),
            }
        }
    }

    fn end_of_line(&mut self) -> Result<(), UnreadableConfiguration> {
        self.skip_whitespace();
        if self.peek() == Some('#') {
            self.skip_comment();
        }
        match self.peek() {
            None => Ok(()),
            Some('\n' | '\r') => self.newline(),
            Some(_) => {
                Err(self.problem("has more after its value or header where the line should end"))
            }
        }
    }

    fn header(&mut self, names: &mut Vec<String>) -> Result<Table, UnreadableConfiguration> {
        self.position += 1;
        let list = self.peek() == Some('[');
        if list {
            self.position += 1;
        }
        self.skip_whitespace();
        let key = self.key()?;
        self.expect(']', "has a table header that is not closed with `]`")?;
        if list {
            self.expect(']', "has a table header that is not closed with `]]`")?;
        }
        if key[0] != SERVERS {
            return Ok(Table::Other);
        }
        match key.get(1) {
            Some(name) => {
                push_unique(names, name);
                Ok(Table::Other)
            }
            None if list => Err(self.problem(
                "declares `[[mcp_servers]]`, a list, where Codex expects a table of servers",
            )),
            None => Ok(Table::Servers),
        }
    }

    fn key_value(
        &mut self,
        table: Table,
        names: &mut Vec<String>,
    ) -> Result<(), UnreadableConfiguration> {
        let key = self.key()?;
        self.expect('=', "has a name that is not followed by `=`")?;
        self.skip_whitespace();
        match table {
            Table::Servers => push_unique(names, &key[0]),
            Table::Root if key[0] == SERVERS => match key.get(1) {
                Some(name) => push_unique(names, name),
                None if self.peek() == Some('{') => return self.inline_table(1, Some(names)),
                None => {
                    return Err(self
                        .problem("sets `mcp_servers` to something other than a table of servers"))
                }
            },
            Table::Root | Table::Other => {}
        }
        self.value(1)
    }

    /// One key, bare or quoted, dotted or not, each segment decoded. Leaves
    /// the position after the whitespace that follows it.
    fn key(&mut self) -> Result<Vec<String>, UnreadableConfiguration> {
        let mut segments = Vec::new();
        loop {
            let segment = match self.peek() {
                Some('"') if self.rest_starts_with("\"\"\"") => {
                    return Err(self.problem("uses a multi-line text as a name"))
                }
                Some('\'') if self.rest_starts_with("'''") => {
                    return Err(self.problem("uses a multi-line text as a name"))
                }
                Some('"') => self.basic_string()?,
                Some('\'') => self.literal_string()?,
                Some(character) if is_bare_key_character(character) => {
                    let start = self.position;
                    while self.peek().is_some_and(is_bare_key_character) {
                        self.position += 1;
                    }
                    self.text[start..self.position].to_owned()
                }
                Some(_) | None => {
                    return Err(self.problem(
                        "has a name with a character outside quotes other than letters, \
                         digits, `-` and `_`",
                    ))
                }
            };
            segments.push(segment);
            self.skip_whitespace();
            if self.peek() != Some('.') {
                return Ok(segments);
            }
            self.position += 1;
            self.skip_whitespace();
        }
    }

    /// One value, stepped over: only its extent matters.
    fn value(&mut self, depth: usize) -> Result<(), UnreadableConfiguration> {
        if depth > MAX_VALUE_NESTING {
            return Err(self.problem(format!(
                "nests lists and tables more than {MAX_VALUE_NESTING} deep"
            )));
        }
        match self.peek() {
            Some('"') if self.rest_starts_with("\"\"\"") => self.multi_line_string('"'),
            Some('\'') if self.rest_starts_with("'''") => self.multi_line_string('\''),
            Some('"') => self.basic_string().map(drop),
            Some('\'') => self.literal_string().map(drop),
            Some('[') => self.array(depth),
            Some('{') => self.inline_table(depth, None),
            _ => self.scalar(),
        }
    }

    /// A number, boolean or date, whose characters never include anything
    /// that delimits a value. A date and its time may be separated by a space.
    fn scalar(&mut self) -> Result<(), UnreadableConfiguration> {
        let start = self.position;
        self.scalar_run();
        if self.position == start {
            return Err(self.problem("has no value where one is expected"));
        }
        let token = &self.text[start..self.position];
        let is_date = token.len() == 10
            && token.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 4 | 7) {
                    byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            });
        if is_date
            && self.peek() == Some(' ')
            && self.peek_second().is_some_and(|c| c.is_ascii_digit())
        {
            self.position += 1;
            self.scalar_run();
        }
        Ok(())
    }

    fn scalar_run(&mut self) {
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '.' | ':'))
        {
            self.position += 1;
        }
    }

    fn array(&mut self, depth: usize) -> Result<(), UnreadableConfiguration> {
        self.position += 1;
        loop {
            self.skip_blank()?;
            if self.peek() == Some(']') {
                self.position += 1;
                return Ok(());
            }
            self.value(depth + 1)?;
            self.skip_blank()?;
            match self.next() {
                Some(',') => {}
                Some(']') => return Ok(()),
                _ => return Err(self.problem("has a list whose values are not separated by `,`")),
            }
        }
    }

    fn inline_table(
        &mut self,
        depth: usize,
        mut names: Option<&mut Vec<String>>,
    ) -> Result<(), UnreadableConfiguration> {
        if depth > MAX_VALUE_NESTING {
            return Err(self.problem(format!(
                "nests lists and tables more than {MAX_VALUE_NESTING} deep"
            )));
        }
        self.position += 1;
        loop {
            self.skip_blank()?;
            if self.peek() == Some('}') {
                self.position += 1;
                return Ok(());
            }
            let key = self.key()?;
            if let Some(names) = names.as_deref_mut() {
                push_unique(names, &key[0]);
            }
            self.expect('=', "has a name that is not followed by `=`")?;
            self.skip_whitespace();
            self.value(depth + 1)?;
            self.skip_blank()?;
            match self.next() {
                Some(',') => {}
                Some('}') => return Ok(()),
                _ => {
                    return Err(
                        self.problem("has an inline table whose entries are not separated by `,`")
                    )
                }
            }
        }
    }

    fn basic_string(&mut self) -> Result<String, UnreadableConfiguration> {
        self.position += 1;
        let mut decoded = String::new();
        loop {
            match self.next_on_this_line("has a quoted text that is not closed on its line")? {
                '"' => return Ok(decoded),
                '\\' => decoded.push(self.escape()?),
                character if is_forbidden_control(character) => {
                    return Err(self.problem("has a control character inside quotes"))
                }
                character => decoded.push(character),
            }
        }
    }

    fn literal_string(&mut self) -> Result<String, UnreadableConfiguration> {
        self.position += 1;
        let mut literal = String::new();
        loop {
            match self.next_on_this_line("has a quoted text that is not closed on its line")? {
                '\'' => return Ok(literal),
                character if is_forbidden_control(character) => {
                    return Err(self.problem("has a control character inside quotes"))
                }
                character => literal.push(character),
            }
        }
    }

    /// The character one escape inside a basic string stands for; the
    /// backslash is already consumed.
    fn escape(&mut self) -> Result<char, UnreadableConfiguration> {
        let hexadecimal = |scanner: &mut Self, digits: usize| {
            let start = scanner.position;
            let code = scanner
                .text
                .get(start..start + digits)
                .filter(|code| code.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .ok_or_else(|| {
                    scanner.problem(format!(
                        "has an escape that needs {digits} hexadecimal digits"
                    ))
                })?;
            scanner.position += digits;
            u32::from_str_radix(code, 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| scanner.problem("has an escape for a code that is not a character"))
        };
        match self
            .next_on_this_line("has a backslash that does not start an escape TOML defines")?
        {
            'b' => Ok('\u{8}'),
            't' => Ok('\t'),
            'n' => Ok('\n'),
            'f' => Ok('\u{c}'),
            'r' => Ok('\r'),
            'e' => Ok('\u{1b}'),
            '"' => Ok('"'),
            '\\' => Ok('\\'),
            'x' => hexadecimal(self, 2),
            'u' => hexadecimal(self, 4),
            'U' => hexadecimal(self, 8),
            other if !other.is_control() => Err(self.problem(format!(
                "uses the escape `\\{other}`, which TOML does not define"
            ))),
            _ => Err(self.problem("has a backslash that does not start an escape TOML defines")),
        }
    }

    /// A `"""…"""` or `'''…'''` string, stepped over. Its closing delimiter
    /// may carry up to two more quotes, which belong to the text.
    fn multi_line_string(&mut self, quote: char) -> Result<(), UnreadableConfiguration> {
        let delimiter = if quote == '"' { "\"\"\"" } else { "'''" };
        self.position += 3;
        loop {
            if self.rest_starts_with(delimiter) {
                self.position += 3;
                for _ in 0..2 {
                    if self.peek() == Some(quote) {
                        self.position += 1;
                    }
                }
                return Ok(());
            }
            match self.peek() {
                None => return Err(self.problem("has a multi-line text that is never closed")),
                Some('\n' | '\r') => self.newline()?,
                Some('\\') if quote == '"' => {
                    self.position += 1;
                    if matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                        // A line-ending backslash, which joins the next line.
                        self.skip_whitespace();
                        if !matches!(self.peek(), Some('\n' | '\r')) {
                            return Err(self.problem(
                                "has a backslash that does not start an escape TOML defines",
                            ));
                        }
                        self.newline()?;
                    } else {
                        self.escape()?;
                    }
                }
                Some(character) if is_forbidden_control(character) => {
                    return Err(self.problem("has a control character inside quotes"))
                }
                Some(character) => self.position += character.len_utf8(),
            }
        }
    }
}

fn is_bare_key_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
}

/// The control characters TOML forbids unescaped inside a quoted text: every
/// one except the tab.
fn is_forbidden_control(character: char) -> bool {
    character != '\t' && (character < ' ' || character == '\u{7f}')
}

fn push_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|known| known == name) {
        names.push(name.to_owned());
    }
}
