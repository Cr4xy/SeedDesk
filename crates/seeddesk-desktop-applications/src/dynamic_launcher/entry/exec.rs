//! Two-stage Desktop Entry escaping, followed by one typed expansion.

use super::{
    clean_text, unescape, validate_executable, EntryError, ExecArgument, ExecPart, FieldCode,
};
#[cfg(test)]
use super::{validate_icon_path, validate_name, Expansion};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecTemplate {
    source: String,
    arguments: Vec<ExecArgument>,
    executable: String,
}

impl ExecTemplate {
    /// Syntax only, reusing the portal's strict two-stage parser.
    pub fn parse(source: &str) -> Result<Self, EntryError> {
        if source.len() > super::MAX_ENTRY_BYTES {
            return Err(EntryError::TooLarge);
        }
        parse_exec(source)
    }

    /// Replace only the command head after trusted policy has pinned it. This
    /// validates syntax; it neither resolves PATH nor authenticates an image.
    #[cfg(test)]
    pub fn with_executable(&self, executable: &str) -> Result<Self, EntryError> {
        validate_executable(executable)?;
        if !std::path::Path::new(executable).is_absolute()
            || !std::path::Path::new(executable).components().all(|part| {
                matches!(
                    part,
                    std::path::Component::RootDir | std::path::Component::Normal(_)
                )
            })
        {
            return Err(EntryError::InvalidExec(
                "The bound executable must be an absolute path without traversal.",
            ));
        }
        let mut arguments = self.arguments.clone();
        arguments[0] = ExecArgument {
            parts: vec![ExecPart::Literal(executable.to_owned())],
        };
        Self::from_arguments(arguments)
    }

    /// Construct a literal fixed helper command after policy chose its recipe.
    /// Arguments are never interpreted as field codes or shell syntax.
    pub fn from_literals(arguments: &[String]) -> Result<Self, EntryError> {
        if arguments.is_empty()
            || arguments.len() > 64
            || arguments
                .iter()
                .try_fold(0usize, |total, part| total.checked_add(part.len()))
                .is_none_or(|bytes| bytes > super::MAX_ENTRY_BYTES)
        {
            return Err(EntryError::InvalidExec(
                "The bound helper command is too large.",
            ));
        }
        let executable = &arguments[0];
        validate_executable(executable)?;
        if !std::path::Path::new(executable).is_absolute()
            || executable[1..]
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(EntryError::InvalidExec(
                "The bound helper executable must be absolute.",
            ));
        }
        Self::from_arguments(
            arguments
                .iter()
                .map(|value| ExecArgument {
                    parts: vec![ExecPart::Literal(value.clone())],
                })
                .collect(),
        )
    }

    fn from_arguments(arguments: Vec<ExecArgument>) -> Result<Self, EntryError> {
        let mut source = String::new();
        for (index, argument) in arguments.iter().enumerate() {
            if index != 0 {
                source.push(' ');
            }
            if let [ExecPart::Literal(literal)] = argument.parts.as_slice() {
                // First undo Desktop Entry string escaping, then Exec quoting.
                // Percent escapes are handled by the single later expansion.
                source.push('"');
                for character in literal.chars() {
                    match character {
                        '%' => source.push_str("%%"),
                        '"' | '`' | '$' | '\\' => {
                            source.push('\\');
                            source.push(character);
                        }
                        _ => source.push(character),
                    }
                }
                source.push('"');
            } else {
                // Parsed field-bearing arguments are unquoted. Their literals
                // cannot contain reserved characters, and remain unquoted.
                for part in &argument.parts {
                    match part {
                        ExecPart::Literal(literal) => source.push_str(&literal.replace('%', "%%")),
                        ExecPart::Field(code) => {
                            source.push('%');
                            source.push(match code {
                                FieldCode::File => 'f',
                                FieldCode::Files => 'F',
                                FieldCode::Uri => 'u',
                                FieldCode::Uris => 'U',
                                FieldCode::Icon => 'i',
                                FieldCode::Name => 'c',
                                FieldCode::DesktopFile => 'k',
                                FieldCode::Deprecated(code) => *code,
                            });
                        }
                    }
                }
            }
        }
        let source = source.replace('\\', "\\\\");
        if source.len() > super::MAX_ENTRY_BYTES {
            return Err(EntryError::TooLarge);
        }
        let bound = parse_exec(&source)?;
        if bound.arguments != arguments {
            return Err(EntryError::InvalidExec(
                "The bound command could not preserve its argument boundaries.",
            ));
        }
        Ok(bound)
    }

    pub fn command_source(&self) -> &str {
        &self.source
    }

    pub fn executable(&self) -> &str {
        &self.executable
    }

    pub fn arguments(&self) -> &[ExecArgument] {
        &self.arguments
    }

    #[cfg(test)]
    pub fn expand(&self, values: Expansion<'_>) -> Result<Vec<String>, EntryError> {
        validate_name(values.name)?;
        let icon = validate_icon_path(values.icon_path)?;
        let desktop_file = values
            .desktop_file
            .map(|path| {
                path.to_str()
                    .filter(|value| path.is_absolute() && !value.chars().any(char::is_control))
                    .ok_or(EntryError::ApprovedMetadata(
                        "The desktop file substitution must be an absolute UTF-8 path.",
                    ))
            })
            .transpose()?;
        if values
            .files
            .iter()
            .chain(values.uris.iter())
            .any(|value| value.contains('\0'))
        {
            return Err(EntryError::ApprovedMetadata(
                "A launch resource contains a NUL character.",
            ));
        }
        let mut argv = Vec::new();
        for argument in &self.arguments {
            match argument.parts.as_slice() {
                [ExecPart::Field(FieldCode::Files)] => {
                    argv.extend(values.files.iter().map(|value| (*value).to_owned()));
                    continue;
                }
                [ExecPart::Field(FieldCode::Uris)] => {
                    argv.extend(values.uris.iter().map(|value| (*value).to_owned()));
                    continue;
                }
                [ExecPart::Field(FieldCode::Icon)] => {
                    argv.push("--icon".to_owned());
                    argv.push(icon.to_owned());
                    continue;
                }
                _ => {}
            }
            let mut expanded = String::new();
            // Empty literal "" stays an argv element; missing resource or deprecated field code
            // alone is dropped.
            let mut present = false;
            for part in &argument.parts {
                let value = match part {
                    ExecPart::Literal(value) => Some(value.as_str()),
                    ExecPart::Field(FieldCode::File) => values.files.first().copied(),
                    ExecPart::Field(FieldCode::Uri) => values.uris.first().copied(),
                    ExecPart::Field(FieldCode::Name) => Some(values.name),
                    ExecPart::Field(FieldCode::DesktopFile) => desktop_file,
                    ExecPart::Field(FieldCode::Deprecated(_)) => None,
                    ExecPart::Field(FieldCode::Files | FieldCode::Uris | FieldCode::Icon) => {
                        unreachable!("multi-argument codes were validated as standalone")
                    }
                };
                if let Some(value) = value {
                    expanded.push_str(value);
                    present = true;
                }
            }
            if present {
                argv.push(expanded);
            }
        }
        Ok(argv)
    }
}

pub fn parse_exec(source: &str) -> Result<ExecTemplate, EntryError> {
    let decoded = unescape(source, false)?;
    clean_text(&decoded, true)?;
    let mut chars = decoded.chars().peekable();
    let mut arguments = Vec::new();
    let mut resource_codes = 0;
    while chars.peek().is_some() {
        if chars.peek() == Some(&' ') {
            chars.next();
            continue;
        }
        let quoted = chars.peek() == Some(&'"');
        if quoted {
            chars.next();
        }
        let mut literal = String::new();
        let mut parts = Vec::new();
        let mut closed = !quoted;
        while let Some(c) = chars.next() {
            match c {
                '"' if quoted => {
                    closed = true;
                    if chars.peek().is_some_and(|c| *c != ' ') {
                        return Err(EntryError::InvalidExec(
                            "Exec arguments must be quoted in whole.",
                        ));
                    }
                    break;
                }
                ' ' if !quoted => break,
                '\\' if quoted => match chars.next() {
                    Some(c @ ('"' | '`' | '$' | '\\')) => literal.push(c),
                    _ => {
                        return Err(EntryError::InvalidExec(
                            "Exec has an invalid quoted escape.",
                        ))
                    }
                },
                '%' => match chars.next() {
                    Some('%') => literal.push('%'),
                    Some(c) => {
                        if quoted {
                            return Err(EntryError::InvalidExec(
                                "Field codes inside quoted Exec arguments are undefined.",
                            ));
                        }
                        let code = match c {
                            'f' => FieldCode::File,
                            'F' => FieldCode::Files,
                            'u' => FieldCode::Uri,
                            'U' => FieldCode::Uris,
                            'i' => FieldCode::Icon,
                            'c' => FieldCode::Name,
                            'k' => FieldCode::DesktopFile,
                            'd' | 'D' | 'n' | 'N' | 'v' | 'm' => FieldCode::Deprecated(c),
                            _ => {
                                return Err(EntryError::InvalidExec(
                                    "Exec contains an unknown field code.",
                                ))
                            }
                        };
                        if matches!(
                            code,
                            FieldCode::File | FieldCode::Files | FieldCode::Uri | FieldCode::Uris
                        ) {
                            resource_codes += 1;
                        }
                        if !literal.is_empty() {
                            parts.push(ExecPart::Literal(std::mem::take(&mut literal)));
                        }
                        parts.push(ExecPart::Field(code));
                    }
                    None => {
                        return Err(EntryError::InvalidExec(
                            "Exec ends in a bare percent character.",
                        ))
                    }
                },
                '$' | '`' if quoted => {
                    return Err(EntryError::InvalidExec(
                        "Exec has an unescaped reserved character inside quotes.",
                    ))
                }
                c if !quoted && "\"'\\><~|&;$*?#()`".contains(c) => {
                    return Err(EntryError::InvalidExec(
                        "Exec has an unquoted reserved character.",
                    ));
                }
                _ => literal.push(c),
            }
        }
        if !closed {
            return Err(EntryError::InvalidExec(
                "Exec has an incomplete quoted argument.",
            ));
        }
        if !literal.is_empty() || parts.is_empty() {
            parts.push(ExecPart::Literal(literal));
        }
        if parts.len() != 1
            && parts.iter().any(|part| {
                matches!(
                    part,
                    ExecPart::Field(FieldCode::Files | FieldCode::Uris | FieldCode::Icon)
                )
            })
        {
            return Err(EntryError::InvalidExec(
                "Exec list and icon field codes must stand alone.",
            ));
        }
        arguments.push(ExecArgument { parts });
    }
    if resource_codes > 1 {
        return Err(EntryError::InvalidExec(
            "Exec may contain only one file or URI field code.",
        ));
    }
    let executable = match arguments.first().map(|arg| arg.parts.as_slice()) {
        Some([ExecPart::Literal(value)]) => value.clone(),
        _ => {
            return Err(EntryError::InvalidExec(
                "Exec must begin with a literal executable.",
            ))
        }
    };
    validate_executable(&executable)?;
    Ok(ExecTemplate {
        source: source.to_owned(),
        arguments,
        executable,
    })
}
