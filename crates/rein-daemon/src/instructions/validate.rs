//! What a layer save accepts (ADR-242): cleaned text, 8 KiB per layer and
//! 16 KiB together, and no credential. A refusal is never a cut: the
//! person's text either goes in whole or not at all.

use rein_core::secrets::LiveSecrets;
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

/// Whether stored text keeps the rules a save enforces on one layer: at
/// most [`INSTRUCTION_LAYER_MAX_BYTES`], and already clean (no hidden
/// controls). Composition skips a layer that does not (F25): one that came
/// from a sync or an older build is never sent cut or silently cleaned.
pub fn stored_ok(body: &str) -> bool {
    body.len() <= INSTRUCTION_LAYER_MAX_BYTES && clean(body) == body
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

/// [`check`], then the live secret values rein holds now (a secret card's
/// value, the owner token, rein's own tokens; DESIGN §4.6 path 2): a layer
/// holding one is refused by kind, never by value (ADR-243).
pub fn check_live(
    body: &str,
    companion: usize,
    live: &dyn LiveSecrets,
) -> Result<(), InstructionRefusal> {
    check(body, companion)?;
    if live.contains_live_secret(body) {
        return Err(InstructionRefusal::Secret {
            kind: InstructionSecretKind::LiveValue,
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
    fn stored_text_is_checked_by_the_save_rules() {
        assert!(stored_ok("Use pnpm.\nNever npm."));
        assert!(stored_ok(""));
        assert!(!stored_ok(&"a".repeat(INSTRUCTION_LAYER_MAX_BYTES + 1)));
        assert!(!stored_ok("Use\u{200B} pnpm."));
        assert!(!stored_ok("Use pnpm.\r\nNever npm."));
    }

    /// A low-entropy secret-card value no pattern catches (ADR-243).
    struct Card(String);

    impl LiveSecrets for Card {
        fn contains_live_secret(&self, text: &str) -> bool {
            text.contains(&self.0)
        }
    }

    #[test]
    fn a_live_secret_value_is_refused_at_save() {
        let value = format!("{}-{}", "harbor", "lantern-42");
        let card = Card(value.clone());
        let body = format!("The staging password is {value}.");
        assert!(check(&body, 0).is_ok(), "no pattern catches it");
        let refusal = check_live(&body, 0, &card).unwrap_err();
        assert_eq!(
            refusal,
            InstructionRefusal::Secret {
                kind: InstructionSecretKind::LiveValue
            }
        );
        assert!(!format!("{refusal:?}").contains(&value));
        assert!(check_live("Use pnpm.", 0, &card).is_ok());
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
