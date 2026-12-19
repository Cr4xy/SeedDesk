//! Diagnostic lines an app writes to the journal it shares with other processes.

/// Buffers the full line including newline before I/O because journald splits partial lines when
/// another PID writes to the shared journal stream. Write failures are ignored so diagnostics never
/// block app operation or cleanup.
pub fn diagnostic_line(arguments: std::fmt::Arguments<'_>) {
    let _ = write_diagnostic_line(&mut std::io::stderr().lock(), arguments);
}

fn write_diagnostic_line(
    writer: &mut impl std::io::Write,
    arguments: std::fmt::Arguments<'_>,
) -> std::io::Result<()> {
    let mut line = arguments.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    #[test]
    fn diagnostic_formats_the_complete_line_before_writing() {
        #[derive(Default)]
        struct Journal(Vec<Vec<u8>>);
        impl std::io::Write for Journal {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.push(bytes.to_vec());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut journal = Journal::default();
        let name = "fixture-app";
        let state = "using software rendering";
        let reason = "no hardware GPU was found";
        super::write_diagnostic_line(
            &mut journal,
            format_args!("{name}: GPU rendering is unavailable; {state}: {reason}"),
        )
        .unwrap();
        assert_eq!(
            journal.0,
            [b"fixture-app: GPU rendering is unavailable; using software rendering: no hardware GPU was found\n".to_vec()],
            "an intervening process cannot split formatting fragments"
        );
    }
}
