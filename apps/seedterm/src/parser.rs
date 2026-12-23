//! DEC/ANSI escape-sequence state machine and UTF-8 decoder; separates sequence framing from
//! semantics (crate::screen). All collected buffers are strictly bounded so broken or hostile PTY
//! output cannot cause unbounded memory growth.

/// The most parameters one sequence may carry. `CSI` itself is specified with
/// sixteen; thirty-two leaves room for the SGR sequences that really occur.
const MAX_PARAMETERS: usize = 32;
/// Enough for colon-separated SGR direct colour (e.g. 38:2::255:128:0).
const MAX_SUBPARAMETERS: usize = 6;
/// The most intermediate bytes one sequence may carry. Two is every sequence
/// that exists.
const MAX_INTERMEDIATES: usize = 2;
/// The most a string sequence may hold. A window title far longer than this is
/// a mistake at the other end, and an unterminated one must not grow forever.
const MAX_STRING_BYTES: usize = 4096;

/// CSI parameter with colon-separated subparts; omitted parts are None rather than 0 because
/// defaults differ (e.g. CSI ;5H means row 1, not 0).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parameter {
    parts: [Option<u16>; MAX_SUBPARAMETERS],
    count: usize,
}

impl Parameter {
    #[must_use]
    pub fn value(&self, default: u16) -> u16 {
        self.parts.first().copied().flatten().unwrap_or(default)
    }

    /// One colon-separated part, counting the parameter itself as part zero.
    #[must_use]
    pub fn part(&self, index: usize) -> Option<u16> {
        self.parts.get(index).copied().flatten()
    }

    /// How many parts were written, including empty ones between colons.
    #[must_use]
    pub const fn parts(&self) -> usize {
        self.count
    }

    fn push_part(&mut self) {
        if self.count < MAX_SUBPARAMETERS {
            self.count += 1;
        }
    }

    fn digit(&mut self, digit: u16) {
        if self.count == 0 {
            self.count = 1;
        }
        let Some(slot) = self.parts.get_mut(self.count - 1) else {
            return;
        };
        let value = slot.unwrap_or(0);
        // Saturating rather than wrapping: a parameter far larger than any
        // screen is clamped to something every reader treats as "everything",
        // which is what a terminal does with it.
        *slot = Some(value.saturating_mul(10).saturating_add(digit));
    }
}

#[derive(Clone, Debug, Default)]
pub struct Parameters {
    values: Vec<Parameter>,
}

impl Parameters {
    #[must_use]
    pub fn get(&self, index: usize, default: u16) -> u16 {
        self.values
            .get(index)
            .map_or(default, |parameter| parameter.value(default))
    }

    #[must_use]
    pub fn parameter(&self, index: usize) -> Option<&Parameter> {
        self.values.get(index)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn clear(&mut self) {
        self.values.clear();
    }

    fn start(&mut self) {
        if self.values.len() < MAX_PARAMETERS {
            self.values.push(Parameter::default());
        }
    }

    fn current(&mut self) -> Option<&mut Parameter> {
        if self.values.is_empty() {
            self.start();
        }
        self.values.last_mut()
    }
}

/// How an OSC command was terminated so colour queries answer with the same
/// terminator the caller used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OscTerminator {
    Bel,
    St,
}

impl OscTerminator {
    #[must_use]
    pub const fn bytes(self) -> &'static [u8] {
        match self {
            Self::Bel => b"\x07",
            Self::St => b"\x1b\\",
        }
    }
}

pub trait Handler {
    fn print(&mut self, character: char);
    fn execute(&mut self, byte: u8);
    fn escape(&mut self, intermediates: &[u8], byte: u8);
    fn control(
        &mut self,
        parameters: &Parameters,
        private: Option<u8>,
        intermediates: &[u8],
        byte: u8,
    );
    fn command(&mut self, parts: &[&[u8]], terminator: OscTerminator);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    ControlEntry,
    ControlParameter,
    ControlIntermediate,
    ControlIgnore,
    /// A device control string. SeedTerm answers none of them, but it has to
    /// know where one ends or the text inside it would be printed.
    DeviceEntry,
    DeviceIgnore,
    Command,
    /// The other string sequences — `SOS`, `PM`, `APC` — which are consumed
    /// and dropped whole.
    Ignore,
}

pub struct Parser {
    state: State,
    parameters: Parameters,
    private: Option<u8>,
    intermediates: [u8; MAX_INTERMEDIATES],
    intermediate_count: usize,
    /// True once a sequence has carried more intermediates than it may, which
    /// makes the whole sequence one to be ignored rather than misread.
    overflowed: bool,
    string: Vec<u8>,
    string_overflowed: bool,
    utf8: Utf8,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            parameters: Parameters::default(),
            private: None,
            intermediates: [0; MAX_INTERMEDIATES],
            intermediate_count: 0,
            overflowed: false,
            string: Vec::new(),
            string_overflowed: false,
            utf8: Utf8::default(),
        }
    }

    pub fn advance(&mut self, handler: &mut impl Handler, bytes: &[u8]) {
        for &byte in bytes {
            self.byte(handler, byte);
        }
    }

    fn byte(&mut self, handler: &mut impl Handler, byte: u8) {
        // These three interrupt whatever is in progress from every state, so
        // they are answered before the state is even looked at.
        match byte {
            0x18 | 0x1a => {
                // CAN and SUB abandon the sequence. SUB is specified to print
                // the substitute character; both leave the parser in ground.
                self.ground();
                if byte == 0x1a {
                    handler.print('\u{fffd}');
                }
                return;
            }
            0x1b => {
                self.start_escape(handler);
                return;
            }
            _ => {}
        }

        match self.state {
            State::Ground => self.ground_byte(handler, byte),
            State::Escape => self.escape_byte(handler, byte),
            State::EscapeIntermediate => match byte {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => handler.execute(byte),
                0x20..=0x2f => self.push_intermediate(byte),
                0x30..=0x7e => {
                    if !self.overflowed {
                        let intermediates = self.intermediates;
                        let count = self.intermediate_count;
                        handler.escape(&intermediates[..count], byte);
                    }
                    self.ground();
                }
                _ => {}
            },
            State::ControlEntry | State::ControlParameter => self.control_byte(handler, byte),
            State::ControlIntermediate => match byte {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => handler.execute(byte),
                0x20..=0x2f => self.push_intermediate(byte),
                0x30..=0x3f => self.state = State::ControlIgnore,
                0x40..=0x7e => self.finish_control(handler, byte),
                _ => {}
            },
            State::ControlIgnore => match byte {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => handler.execute(byte),
                0x40..=0x7e => self.ground(),
                _ => {}
            },
            // A device control string's own body starts at its final byte and
            // runs to the string terminator. Nothing here answers one, so the
            // whole of it is dropped.
            State::DeviceEntry => {
                if let 0x40..=0x7e = byte {
                    self.state = State::DeviceIgnore;
                }
            }
            // 0x9c (C1 ST) is deliberately ignored because it is also a valid UTF-8 continuation
            // byte.
            State::DeviceIgnore | State::Ignore => {}
            State::Command => self.command_byte(handler, byte),
        }
    }

    fn ground_byte(&mut self, handler: &mut impl Handler, byte: u8) {
        match byte {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => {
                self.utf8 = Utf8::default();
                handler.execute(byte);
            }
            _ => match self.utf8.push(byte) {
                Decoded::Pending => {}
                Decoded::Ready(character) => handler.print(character),
                Decoded::Broken(next) => {
                    handler.print(REPLACEMENT);
                    if let Some(character) = next {
                        handler.print(character);
                    }
                }
            },
        }
    }

    fn escape_byte(&mut self, handler: &mut impl Handler, byte: u8) {
        match byte {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => handler.execute(byte),
            0x20..=0x2f => {
                self.push_intermediate(byte);
                self.state = State::EscapeIntermediate;
            }
            b'[' => {
                self.parameters.clear();
                self.private = None;
                self.intermediate_count = 0;
                self.overflowed = false;
                self.state = State::ControlEntry;
            }
            b']' => {
                self.string.clear();
                self.string_overflowed = false;
                self.state = State::Command;
            }
            b'P' => {
                self.parameters.clear();
                self.state = State::DeviceEntry;
            }
            b'X' | b'^' | b'_' => self.state = State::Ignore,
            // `ESC \` is the string terminator. Reaching it from the escape
            // state means the string it ended was already dropped.
            b'\\' => self.ground(),
            0x30..=0x7e => {
                let intermediates = self.intermediates;
                let count = self.intermediate_count;
                handler.escape(&intermediates[..count], byte);
                self.ground();
            }
            _ => self.ground(),
        }
    }

    fn control_byte(&mut self, handler: &mut impl Handler, byte: u8) {
        match byte {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => handler.execute(byte),
            b'0'..=b'9' => {
                if let Some(parameter) = self.parameters.current() {
                    parameter.digit(u16::from(byte - b'0'));
                }
                self.state = State::ControlParameter;
            }
            b':' => {
                if let Some(parameter) = self.parameters.current() {
                    parameter.push_part();
                }
                self.state = State::ControlParameter;
            }
            b';' => {
                if self.parameters.is_empty() {
                    self.parameters.start();
                }
                self.parameters.start();
                self.state = State::ControlParameter;
            }
            0x3c..=0x3f => {
                // A private marker is only a marker at the very start.
                if self.state == State::ControlEntry {
                    self.private = Some(byte);
                } else {
                    self.state = State::ControlIgnore;
                }
            }
            0x20..=0x2f => {
                self.push_intermediate(byte);
                self.state = State::ControlIntermediate;
            }
            0x40..=0x7e => self.finish_control(handler, byte),
            _ => {}
        }
    }

    fn finish_control(&mut self, handler: &mut impl Handler, byte: u8) {
        if !self.overflowed {
            let intermediates = self.intermediates;
            let count = self.intermediate_count;
            let parameters = std::mem::take(&mut self.parameters);
            handler.control(&parameters, self.private, &intermediates[..count], byte);
            self.parameters = parameters;
        }
        self.ground();
    }

    fn command_byte(&mut self, handler: &mut impl Handler, byte: u8) {
        match byte {
            0x07 => self.finish_command(handler, OscTerminator::Bel),
            _ => {
                if self.string.len() < MAX_STRING_BYTES {
                    self.string.push(byte);
                } else {
                    self.string_overflowed = true;
                }
            }
        }
    }

    fn finish_command(&mut self, handler: &mut impl Handler, terminator: OscTerminator) {
        if !self.string_overflowed {
            let string = std::mem::take(&mut self.string);
            let mut split = string.splitn(2, |&byte| byte == b';');
            match (split.next(), split.next()) {
                (Some(first), Some(second)) => handler.command(&[first, second], terminator),
                (Some(first), None) => handler.command(&[first], terminator),
                _ => handler.command(&[], terminator),
            }
            self.string = string;
        }
        self.ground();
    }

    fn push_intermediate(&mut self, byte: u8) {
        if self.intermediate_count < MAX_INTERMEDIATES {
            self.intermediates[self.intermediate_count] = byte;
            self.intermediate_count += 1;
        } else {
            self.overflowed = true;
        }
    }

    fn start_escape(&mut self, handler: &mut impl Handler) {
        // ESC ends an active OSC string (typically as ST = ESC \) and dispatches it immediately
        // rather than discarding it.
        if self.state == State::Command {
            self.finish_command(handler, OscTerminator::St);
        }
        self.intermediate_count = 0;
        self.overflowed = false;
        self.private = None;
        self.parameters.clear();
        self.utf8 = Utf8::default();
        self.state = State::Escape;
    }

    fn ground(&mut self) {
        self.state = State::Ground;
        self.intermediate_count = 0;
        self.overflowed = false;
        self.private = None;
        self.parameters.clear();
        self.string.clear();
        self.string_overflowed = false;
        self.utf8 = Utf8::default();
    }
}

const REPLACEMENT: char = '\u{fffd}';

#[derive(Debug, PartialEq, Eq)]
enum Decoded {
    Pending,
    Ready(char),
    /// In-flight character was truncated by this byte: emit U+FFFD for the broken run, and decode
    /// this breaking byte as the start of the next character.
    Broken(Option<char>),
}

/// Incremental UTF-8 decoder across pipe-buffer read boundaries. Invalid bytes must emit U+FFFD
/// rather than being dropped so cursor columns stay aligned with the child program.
#[derive(Debug, Default)]
struct Utf8 {
    value: u32,
    remaining: u8,
    /// The smallest value this many continuation bytes may legally encode,
    /// which is what makes an overlong encoding a replacement character.
    lowest: u32,
}

impl Utf8 {
    fn push(&mut self, byte: u8) -> Decoded {
        if self.remaining > 0 {
            if byte & 0xc0 != 0x80 {
                *self = Self::default();
                return Decoded::Broken(self.begin(byte));
            }
            self.value = (self.value << 6) | u32::from(byte & 0x3f);
            self.remaining -= 1;
            if self.remaining > 0 {
                return Decoded::Pending;
            }
            let value = self.value;
            let lowest = self.lowest;
            *self = Self::default();
            if value < lowest {
                // An overlong encoding is not the character it spells, and
                // treating it as one is how a filter is walked past.
                return Decoded::Ready(REPLACEMENT);
            }
            return Decoded::Ready(char::from_u32(value).unwrap_or(REPLACEMENT));
        }
        match self.begin(byte) {
            Some(character) => Decoded::Ready(character),
            None => Decoded::Pending,
        }
    }

    fn begin(&mut self, byte: u8) -> Option<char> {
        match byte {
            0x00..=0x7f => Some(char::from(byte)),
            0xc2..=0xdf => {
                self.value = u32::from(byte & 0x1f);
                self.remaining = 1;
                self.lowest = 0x80;
                None
            }
            0xe0..=0xef => {
                self.value = u32::from(byte & 0x0f);
                self.remaining = 2;
                self.lowest = 0x800;
                None
            }
            0xf0..=0xf4 => {
                self.value = u32::from(byte & 0x07);
                self.remaining = 3;
                self.lowest = 0x10000;
                None
            }
            // A continuation byte with nothing to continue, and the overlong
            // two-byte leads, are both invalid on their own.
            _ => Some(REPLACEMENT),
        }
    }
}

impl Parser {
    /// Serialize parser/UTF-8 state for tab transfer (crate::wire) so sequences split across a
    /// window move still complete cleanly.
    pub fn encode(&self, out: &mut crate::wire::Writer) {
        out.u8(match self.state {
            State::Ground => 0,
            State::Escape => 1,
            State::EscapeIntermediate => 2,
            State::ControlEntry => 3,
            State::ControlParameter => 4,
            State::ControlIntermediate => 5,
            State::ControlIgnore => 6,
            State::DeviceEntry => 7,
            State::DeviceIgnore => 8,
            State::Command => 9,
            State::Ignore => 10,
        });
        out.usize(self.parameters.values.len());
        for parameter in &self.parameters.values {
            out.usize(parameter.count);
            for part in parameter.parts {
                out.option(part, crate::wire::Writer::u16);
            }
        }
        out.option(self.private, crate::wire::Writer::u8);
        out.usize(self.intermediate_count);
        for byte in self.intermediates {
            out.u8(byte);
        }
        out.bool(self.overflowed);
        out.bytes(&self.string);
        out.bool(self.string_overflowed);
        out.u32(self.utf8.value);
        out.u8(self.utf8.remaining);
        out.u32(self.utf8.lowest);
    }

    /// Decode parser state from Self::encode; errors on unknown state tags or values exceeding
    /// parser bounds.
    pub fn decode(input: &mut crate::wire::Reader<'_>) -> crate::wire::Result<Self> {
        use crate::wire::Malformed;
        let state = match input.u8()? {
            0 => State::Ground,
            1 => State::Escape,
            2 => State::EscapeIntermediate,
            3 => State::ControlEntry,
            4 => State::ControlParameter,
            5 => State::ControlIntermediate,
            6 => State::ControlIgnore,
            7 => State::DeviceEntry,
            8 => State::DeviceIgnore,
            9 => State::Command,
            10 => State::Ignore,
            _ => return Err(Malformed("a parser state there is none of")),
        };
        let count = input.bounded(8 + MAX_SUBPARAMETERS, MAX_PARAMETERS)?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            let parts_written = input.usize()?;
            if parts_written > MAX_SUBPARAMETERS {
                return Err(Malformed("a parameter with too many parts"));
            }
            let mut parts = [None; MAX_SUBPARAMETERS];
            for part in &mut parts {
                *part = input.option(crate::wire::Reader::u16)?;
            }
            values.push(Parameter {
                parts,
                count: parts_written,
            });
        }
        let private = input.option(crate::wire::Reader::u8)?;
        let intermediate_count = input.usize()?;
        if intermediate_count > MAX_INTERMEDIATES {
            return Err(Malformed("too many intermediate bytes"));
        }
        let mut intermediates = [0; MAX_INTERMEDIATES];
        for byte in &mut intermediates {
            *byte = input.u8()?;
        }
        let overflowed = input.bool()?;
        let string = input.bytes()?.to_vec();
        if string.len() > MAX_STRING_BYTES {
            return Err(Malformed("a string sequence longer than is kept"));
        }
        let string_overflowed = input.bool()?;
        let utf8 = Utf8 {
            value: input.u32()?,
            remaining: input.u8()?,
            lowest: input.u32()?,
        };
        if utf8.remaining > 3 {
            return Err(Malformed("a character longer than UTF-8 allows"));
        }
        Ok(Self {
            state,
            parameters: Parameters { values },
            private,
            intermediates,
            intermediate_count,
            overflowed,
            string,
            string_overflowed,
            utf8,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Handler, Parameters, Parser};

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Recorder(Vec<String>);

    impl Handler for Recorder {
        fn print(&mut self, ch: char) {
            self.0.push(format!("print {ch}"));
        }
        fn execute(&mut self, byte: u8) {
            self.0.push(format!("execute {byte:#04x}"));
        }
        fn escape(&mut self, inter: &[u8], byte: u8) {
            self.0.push(format!(
                "escape {} {}",
                String::from_utf8_lossy(inter),
                char::from(byte)
            ));
        }
        fn control(&mut self, params: &Parameters, priv_: Option<u8>, inter: &[u8], byte: u8) {
            let vals: Vec<_> = (0..params.len())
                .map(|i| params.get(i, 0).to_string())
                .collect();
            self.0.push(format!(
                "csi {}{} {} {}",
                priv_.map(char::from).unwrap_or(' '),
                vals.join(","),
                String::from_utf8_lossy(inter),
                char::from(byte),
            ));
        }
        fn command(&mut self, parts: &[&[u8]], _terminator: super::OscTerminator) {
            let parts: Vec<_> = parts.iter().map(|p| String::from_utf8_lossy(p)).collect();
            self.0.push(format!("osc {}", parts.join("|")));
        }
    }

    fn parse(bytes: &[u8]) -> Vec<String> {
        let (mut parser, mut rec) = (Parser::new(), Recorder::default());
        parser.advance(&mut rec, bytes);
        rec.0
    }

    struct Case(&'static str, &'static [u8], &'static [&'static str]);

    #[test]
    fn dispatch_osc_recovery_utf8_and_bounds_cases() {
        // U+071C is 0xdc 0x9c; 0x9c is not treated as C1 ST.
        const CASES: &[Case] = &[
            Case("ordinary text", b"hi", &["print h", "print i"]),
            Case(
                "control bytes",
                b"a\nb",
                &["print a", "execute 0x0a", "print b"],
            ),
            Case("csi params", b"\x1b[12;34H", &["csi  12,34  H"]),
            Case("csi no params", b"\x1b[H", &["csi    H"]),
            Case("csi omitted param", b"\x1b[;5H", &["csi  0,5  H"]),
            Case("csi private ?", b"\x1b[?25h", &["csi ?25  h"]),
            Case("csi intermediate space", b"\x1b[2 q", &["csi  2   q"]),
            Case("csi private >", b"\x1b[>0c", &["csi >0  c"]),
            Case("osc bel", b"\x1b]0;A title\x07", &["osc 0|A title"]),
            Case("osc st", b"\x1b]2;Other\x1b\\", &["osc 2|Other"]),
            Case(
                "osc semicolon bel",
                b"\x1b]2;build;test\x07",
                &["osc 2|build;test"],
            ),
            Case(
                "osc semicolon st",
                b"\x1b]2;build;test\x1b\\",
                &["osc 2|build;test"],
            ),
            Case(
                "osc utf8 0x9c",
                "\x1b]0;a\u{71c}b\x07".as_bytes(),
                &["osc 0|a\u{71c}b"],
            ),
            Case(
                "dcs swallowed",
                b"\x1bP1$r0m\x1b\\ok",
                &["print o", "print k"],
            ),
            Case("cancel sequence", b"\x1b[12\x18H", &["print H"]),
            Case("esc restarts sequence", b"\x1b[12\x1b[3m", &["csi  3  m"]),
            Case("too many intermediates", b"\x1b[1 ! #p", &[]),
            Case(
                "invalid utf8 0xff",
                b"\xffA",
                &["print \u{fffd}", "print A"],
            ),
            Case(
                "broken utf8 keeps next",
                b"\xc3A",
                &["print \u{fffd}", "print A"],
            ),
            Case(
                "overlong utf8",
                b"\xc0\xaf",
                &["print \u{fffd}", "print \u{fffd}"],
            ),
            Case(
                "esc clears partial utf8",
                b"\xc3\x1b[0mA",
                &["csi  0  m", "print A"],
            ),
        ];
        for Case(name, input, expected) in CASES {
            assert_eq!(parse(input), *expected, "case: {name}");
        }

        let (mut parser, mut rec) = (Parser::new(), Recorder::default());
        for &byte in "é漢".as_bytes() {
            parser.advance(&mut rec, &[byte]);
        }
        assert_eq!(rec.0, ["print é", "print 漢"]);

        let mut hostile = b"\x1b[".to_vec();
        for _ in 0..500 {
            hostile.extend_from_slice(b"9;");
        }
        hostile.push(b'm');
        let events = parse(&hostile);
        assert!(
            events.len() == 1 && events[0].matches(',').count() < 40,
            "{events:?}"
        );

        let mut endless = b"\x1b]0;".to_vec();
        endless.extend(std::iter::repeat_n(b'x', 100_000));
        endless.extend_from_slice(b"\x07A");
        assert_eq!(parse(&endless), ["print A"]);
    }

    #[test]
    fn parameter_defaults_and_colon_subparameters() {
        struct Capture<F>(F);
        impl<F: FnMut(&Parameters)> Handler for Capture<F> {
            fn print(&mut self, _: char) {}
            fn execute(&mut self, _: u8) {}
            fn escape(&mut self, _: &[u8], _: u8) {}
            fn control(&mut self, p: &Parameters, _: Option<u8>, _: &[u8], _: u8) {
                (self.0)(p);
            }
            fn command(&mut self, _: &[&[u8]], _: super::OscTerminator) {}
        }
        let mut seen = None;
        let mut capture = Capture(|p: &Parameters| seen = Some((p.get(0, 1), p.get(1, 1))));
        Parser::new().advance(&mut capture, b"\x1b[;5H");
        assert_eq!(seen, Some((1, 5)), "omitted row takes its default");

        let mut parts = Vec::new();
        let mut capture = Capture(|p: &Parameters| {
            let param = p.parameter(0).expect("one parameter");
            parts.extend((0..param.parts()).map(|i| param.part(i)));
        });
        Parser::new().advance(&mut capture, b"\x1b[38:2::255:128:0m");
        assert_eq!(
            parts,
            [Some(38), Some(2), None, Some(255), Some(128), Some(0)]
        );
    }
}
