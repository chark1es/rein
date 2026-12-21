//! What a layer save accepts (ADR-242): cleaned text, 8 KiB per layer and
//! 16 KiB together, and no credential. A refusal is never a cut: the
//! person's text either goes in whole or not at all.

use rein_memory::secrets::{SecretKind, detect};
use rein_protocol::{
    INSTRUCTION_LAYER_MAX_BYTES, INSTRUCTION_LAYERS_TOTAL_MAX_BYTES, InstructionRefusal,
    InstructionSecretKind,
};

/// Controls a layer never keeps: NUL, the bidirectional overrides and
/// isolates that make text read differently from what it says, and the
/// zero-width characters that hide text.
fn is_stripped(c: char) -> bool {
    matches!(
        c,
        '\0'
            | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// The text as stored: hidden controls removed, line ends made `\n`, and
/// surrounding blank space trimmed. Whitespace alone is an empty layer.
pub fn clean(body: &str) -> String {
    let stripped: String = body
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !is_stripped(*c))
        .collect();
    stripped.trim().to_owned()
}

fn bytes_u32(bytes: usize) -> u32 {
    u32::try_from(bytes).unwrap_or(u32::MAX)
}

/// The protocol's name for a secret kind.
pub fn secret_kind(kind: SecretKind) -> InstructionSecretKind {
    match kind {
        SecretKind::ApiKey => InstructionSecretKind::ApiKey,
        SecretKind::AuthorizationHeader => InstructionSecretKind::AuthorizationHeader,
        SecretKind::PrivateKey => InstructionSecretKind::PrivateKey,
        SecretKind::Jwt => InstructionSecretKind::Jwt,
        SecretKind::SecretAssignment => InstructionSecretKind::SecretAssignment,
        SecretKind::UrlCredentials => InstructionSecretKind::UrlCredentials,
        SecretKind::RandomToken => InstructionSecretKind::RandomToken,
        SecretKind::LiveValue => InstructionSecretKind::LiveValue,
    }
}

/// Checks an already cleaned layer. `companion` is the size of the largest
/// other layer that is composed together with it (the all-projects layer for
/// an inheriting project layer; the largest inheriting project layer for the
/// all-projects one).
pub fn check(body: &str, companion: usize) -> Result<(), InstructionRefusal> {
    if body.len() > INSTRUCTION_LAYER_MAX_BYTES {
        return Err(InstructionRefusal::LayerTooLarge {
            bytes: bytes_u32(body.len()),
            limit: bytes_u32(INSTRUCTION_LAYER_MAX_BYTES),
        });
    }
    let total = body.len().saturating_add(companion);
    if total > INSTRUCTION_LAYERS_TOTAL_MAX_BYTES {
        return Err(InstructionRefusal::TotalTooLarge {
            bytes: bytes_u32(total),
            limit: bytes_u32(INSTRUCTION_LAYERS_TOTAL_MAX_BYTES),
        });
    }
    if let Some(kind) = detect(body) {
        return Err(InstructionRefusal::Secret {
            kind: secret_kind(kind),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_controls_are_stripped_and_blank_text_is_empty() {
        let dirty = "\u{FEFF}Use\u{200B} pnpm\0.\r\nNever \u{202E}npm\u{202C}.\u{2066}";
        assert_eq!(clean(dirty), "Use pnpm.\nNever npm.");
        assert_eq!(clean(" \n\t "), "");
    }

    #[test]
    fn oversized_layers_and_totals_are_refused_never_cut() {
        let big = "a".repeat(INSTRUCTION_LAYER_MAX_BYTES + 1);
        assert!(matches!(
            check(&big, 0),
            Err(InstructionRefusal::LayerTooLarge { bytes, limit: 8192 }) if bytes == 8193
        ));
        let full = "a ".repeat(INSTRUCTION_LAYER_MAX_BYTES / 2);
        assert!(check(&full, 0).is_ok());
        assert!(matches!(
            check(&full, INSTRUCTION_LAYER_MAX_BYTES + 1),
            Err(InstructionRefusal::TotalTooLarge { limit: 16384, .. })
        ));
    }

    #[test]
    fn a_secret_is_refused_by_kind_without_its_value() {
        // Built at run time: no credential-shaped literal in the source.
        let token = format!("ghp_{}", "Q7vX2mK9pL4nR8sT1wY6zB3cD5fG0hJ".repeat(2));
        let refusal = check(&format!("Deploy with {token}"), 0).unwrap_err();
        assert_eq!(
            refusal,
            InstructionRefusal::Secret {
                kind: InstructionSecretKind::ApiKey
            }
        );
        assert!(!format!("{refusal:?}").contains(&token));
    }
}
