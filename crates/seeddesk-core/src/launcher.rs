#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    pub state: char,
    pub tty_number: i64,
    pub start_time: u64,
}

impl ProcessInfo {
    /// Whether the process has already ended and only waits to be reaped. A
    /// zombie's record still names the controlling terminal it had, though
    /// the process holds no descriptor and owns nothing any more.
    pub fn exited(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x')
    }
}

pub fn parse_proc_stat(pid: i32, stat: &str) -> Result<ProcessInfo, String> {
    let close = stat
        .rfind(')')
        .ok_or_else(|| format!("/proc/{pid}/stat has no command terminator"))?;
    let fields: Vec<_> = stat[close + 1..].split_whitespace().collect();
    if fields.len() < 20 {
        return Err(format!("/proc/{pid}/stat has too few fields"));
    }
    let number = |index: usize, name: &str| {
        fields[index]
            .parse::<i64>()
            .map_err(|error| format!("invalid {name} in /proc/{pid}/stat: {error}"))
    };
    let state = fields[0]
        .chars()
        .next()
        .ok_or_else(|| format!("/proc/{pid}/stat has no process state"))?;
    Ok(ProcessInfo {
        state,
        tty_number: number(4, "controlling terminal")?,
        start_time: u64::try_from(number(19, "start time")?).map_err(|error| error.to_string())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_handles_spaces_and_parentheses_in_command() {
        let parsed = parse_proc_stat(
            12,
            "12 (odd ) command) S 1 12 12 1033 0 0 0 0 0 0 0 0 0 0 0 0 0 0 42",
        )
        .unwrap();
        assert_eq!(parsed.tty_number, 1033);
        assert_eq!(parsed.start_time, 42);
        assert!(!parsed.exited());
    }

    #[test]
    fn a_process_waiting_to_be_reaped_has_exited_whatever_terminal_it_names() {
        for (state, exited) in [
            ('S', false),
            ('R', false),
            ('D', false),
            ('Z', true),
            ('X', true),
        ] {
            let parsed = parse_proc_stat(
                12,
                &format!("12 (runuser) {state} 1 12 12 1033 0 0 0 0 0 0 0 0 0 0 0 0 0 0 42"),
            )
            .unwrap();
            assert_eq!(parsed.tty_number, 1033);
            assert_eq!(parsed.exited(), exited, "state {state}");
        }
    }
}
