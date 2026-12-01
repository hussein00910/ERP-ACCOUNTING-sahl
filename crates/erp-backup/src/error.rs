use std::fmt;

/// How much of a tool's stderr is kept when an error is displayed.
const STDERR_LIMIT: usize = 4096;

#[derive(Debug)]
pub enum BackupError {
    Config(String),
    Io(String),
    Tool {
        tool: &'static str,
        status: Option<i32>,
        stderr: String,
    },
    Crypto(String),
    Integrity(String),
    Offsite(String),
    TargetNotEmpty,
    Timeout(&'static str),
}

pub type Result<T> = std::result::Result<T, BackupError>;

/// The last `STDERR_LIMIT` bytes of `s`, cut on a character boundary.
fn tail(s: &str) -> &str {
    if s.len() <= STDERR_LIMIT {
        return s;
    }
    let mut start = s.len() - STDERR_LIMIT;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(m) => write!(f, "backup configuration error: {m}"),
            Self::Io(m) => write!(f, "backup I/O error: {m}"),
            Self::Tool {
                tool,
                status,
                stderr,
            } => {
                match status {
                    Some(code) => write!(f, "{tool} failed with exit status {code}")?,
                    None => write!(f, "{tool} failed (no exit status)")?,
                }
                let stderr = tail(stderr);
                if !stderr.is_empty() {
                    write!(f, ": {stderr}")?;
                }
                Ok(())
            }
            Self::Crypto(m) => write!(f, "backup encryption error: {m}"),
            Self::Integrity(m) => write!(f, "backup integrity error: {m}"),
            Self::Offsite(m) => write!(f, "off-machine copy failed: {m}"),
            Self::TargetNotEmpty => write!(f, "restore target database is not empty"),
            Self::Timeout(what) => write!(f, "{what} timed out"),
        }
    }
}

impl std::error::Error for BackupError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(stderr: String) -> String {
        BackupError::Tool {
            tool: "pg_dump",
            status: Some(1),
            stderr,
        }
        .to_string()
    }

    #[test]
    fn tool_error_keeps_only_the_last_4_kib_of_stderr() {
        let stderr = format!("{}{}", "a".repeat(10_000), "END");
        let shown = tool(stderr);
        assert!(shown.starts_with("pg_dump failed with exit status 1: "));
        assert!(shown.ends_with("aaaEND"));
        let prefix = "pg_dump failed with exit status 1: ";
        assert_eq!(shown.len() - prefix.len(), 4096);
    }

    #[test]
    fn tool_error_truncation_respects_char_boundaries() {
        // 10_000 bytes of 2-byte chars plus one ASCII byte: the cut at
        // 10_001 - 4096 = 5905 falls in the middle of a character.
        let input = format!("{}x", "é".repeat(5000));
        assert!(!input.is_char_boundary(input.len() - STDERR_LIMIT));

        let kept = tail(&input);
        assert!(kept.len() <= STDERR_LIMIT);
        assert!(kept.len() > STDERR_LIMIT - 4);
        assert!(input.ends_with(kept));
        assert!(kept.ends_with("éx"));

        let shown = tool(input);
        assert!(shown.ends_with("éx"));
        assert!(shown.len() <= "pg_dump failed with exit status 1: ".len() + STDERR_LIMIT);
    }

    #[test]
    fn short_stderr_is_shown_whole_and_empty_stderr_adds_nothing() {
        assert_eq!(
            tool("boom".into()),
            "pg_dump failed with exit status 1: boom"
        );
        assert_eq!(tool(String::new()), "pg_dump failed with exit status 1");
    }
}
