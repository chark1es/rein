//! Host identity helper kept out of the rest of the shell.
//!
//! WSL probing, port assignment, installation and supervision live in
//! `crate::wsl` (ADR-164).

/// The machine name used as a daemon endpoint label.
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "This machine".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostname_is_never_empty() {
        assert!(!hostname().is_empty());
    }
}
