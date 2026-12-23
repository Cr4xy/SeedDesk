//! What a WebAssembly module asks of its host and offers it, read from the
//! binary itself.

/// The names in a module's import and export sections, and its own memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModuleInterface {
    /// Each import's module and name.
    pub imports: Vec<(String, String)>,
    pub exports: Vec<String>,
    /// The memory it starts with, in pages of 64 KiB: its stack and its data.
    pub memory_pages: usize,
}

const HEADER: &[u8] = b"\0asm\x01\0\0\0";
const IMPORT_SECTION: u8 = 2;
const MEMORY_SECTION: u8 = 5;
const EXPORT_SECTION: u8 = 7;

/// Reads the interface of a binary module, or none when it is cut short or not
/// one. Nothing else in it is checked: the sandbox validates the module whole.
pub fn read_interface(wasm: &[u8]) -> Option<ModuleInterface> {
    let mut found = ModuleInterface::default();
    let mut module = Reader(wasm.strip_prefix(HEADER)?);
    while !module.0.is_empty() {
        let section = module.byte()?;
        let length = module.number()?;
        let mut body = Reader(module.take(length)?);
        match section {
            IMPORT_SECTION => {
                for _ in 0..body.number()? {
                    let import = (body.name()?, body.name()?);
                    body.import_type()?;
                    found.imports.push(import);
                }
            }
            MEMORY_SECTION => {
                for _ in 0..body.number()? {
                    found.memory_pages += body.limits()?;
                }
            }
            EXPORT_SECTION => {
                for _ in 0..body.number()? {
                    let name = body.name()?;
                    body.byte()?;
                    body.number()?;
                    found.exports.push(name);
                }
            }
            _ => {}
        }
    }
    Some(found)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    /// An unsigned LEB128 number of at most 64 bits.
    fn number(&mut self) -> Option<usize> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return usize::try_from(value).ok();
            }
        }
        None
    }

    fn name(&mut self) -> Option<String> {
        let length = self.number()?;
        String::from_utf8(self.take(length)?.to_vec()).ok()
    }

    /// Skips what kind of thing is imported.
    fn import_type(&mut self) -> Option<()> {
        match self.byte()? {
            // A function, by its type.
            0 => {
                self.number()?;
            }
            // A table: what it holds, then its limits.
            1 => {
                self.byte()?;
                self.limits()?;
            }
            2 => {
                self.limits()?;
            }
            // A global: its type, and whether it changes.
            3 => {
                self.take(2)?;
            }
            _ => return None,
        }
        Some(())
    }

    /// Answers the least of a range, which may name a most.
    fn limits(&mut self) -> Option<usize> {
        let has_most = self.byte()? & 1 != 0;
        let least = self.number()?;
        if has_most {
            self.number()?;
        }
        Some(least)
    }
}
