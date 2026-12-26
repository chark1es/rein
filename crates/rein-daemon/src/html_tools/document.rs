//! The document an agent's HTML becomes (ADR-277).
//!
//! What the person sees in the thread and what the preflight draws are made
//! here, from the same HTML, so a page that checks out also shows. The
//! thread's frame puts its own trusted prefix (doctype, policy, bridge) ahead
//! of this (`apps/ui/src/features/mcpApps/document.ts`); the preflight sends
//! the same policy as a response header.

/// Largest page either tool takes, in bytes.
pub const MAX_HTML_BYTES: usize = 512 * 1024;

/// The policy a page runs under: its own inline code and `data:`/`blob:`
/// media, and no network at all. It is what the app frame gives an MCP App
/// that declares no origins; a UI test keeps the two the same.
pub const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src blob:; object-src 'none'; base-uri 'none'; form-action 'none'";

/// The sandbox the thread's frame has (`APP_SANDBOX` in the UI).
pub const PAGE_SANDBOX: &str = "allow-scripts allow-forms";

const PAGE_CSS: &str = include_str!("page.css");
const FRAME_JS: &str = include_str!("frame.js");
/// A function expression: the page's `{width, height}` in CSS pixels.
pub const MEASURE_JS: &str = include_str!("measure.js");

/// `source` on one line, so a page's own line numbers stay right.
fn one_line(source: &str) -> String {
    source.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}

/// `html` without its leading doctype. Whatever comes before it stays, line
/// breaks included.
fn without_doctype(html: &str) -> String {
    let html = html.strip_prefix('\u{feff}').unwrap_or(html);
    let start = html.len() - html.trim_start().len();
    let rest = &html[start..];
    let is_doctype = rest
        .get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("<!doctype"));
    match rest.find('>') {
        Some(end) if is_doctype => format!("{}{}", &html[..start], &rest[end + 1..]),
        _ => html.to_owned(),
    }
}

/// The page as the thread's frame gets it: rein's base colours and the script
/// that reports its height and hands links over, then the HTML.
///
/// Both come first, so an unclosed tag or comment in the HTML cannot swallow
/// them, and the page's own styles win over the base.
pub fn compose(html: &str) -> String {
    format!(
        "<style id=\"rein-page\">{}</style><script>({})({});</script>{}",
        one_line(PAGE_CSS),
        one_line(FRAME_JS),
        one_line(MEASURE_JS),
        without_doctype(html)
    )
}

/// The page as the preflight's browser gets it, standing in for the frame's
/// prefix.
pub fn compose_standalone(html: &str, dark: bool) -> String {
    let scheme = if dark { "dark" } else { "light" };
    format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"color-scheme\" content=\"{scheme}\">{}",
        compose(html)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_doctype_goes_and_the_line_numbers_stay() {
        assert_eq!(without_doctype("<!DOCTYPE html>\n<p>a"), "\n<p>a");
        assert_eq!(without_doctype("\n <!doctype html><p>a"), "\n <p>a");
        assert_eq!(without_doctype("\u{feff}<p>a"), "<p>a");
        assert_eq!(without_doctype("<!-- x --><p>a"), "<!-- x --><p>a");
        // Not a doctype, too short to be one, or never closed.
        assert_eq!(without_doctype("<é"), "<é");
        assert_eq!(without_doctype("<!doctype html"), "<!doctype html");
    }

    #[test]
    fn the_prefix_is_one_line_and_comes_first() {
        let page = compose("<!doctype html>\n<!-- never closed");
        assert_eq!(page.lines().count(), 2);
        assert!(page.starts_with("<style id=\"rein-page\">"));
        assert!(page.ends_with("</script>\n<!-- never closed"));
        // A line comment would swallow the rest of the joined script.
        for source in [FRAME_JS, MEASURE_JS] {
            assert!(
                !source
                    .lines()
                    .any(|line| line.trim_start().starts_with("//"))
            );
        }
        assert!(!FRAME_JS.contains("</script") && !MEASURE_JS.contains("</script"));
    }

    #[test]
    fn the_policy_has_no_network_and_the_sandbox_no_origin() {
        for wide in ["http:", "https:", "ws:", "wss:", "'self'", "*"] {
            assert!(!PAGE_CSP.contains(wide), "{wide}");
        }
        assert!(PAGE_CSP.starts_with("default-src 'none'"));
        assert!(!PAGE_SANDBOX.contains("same-origin"));
    }
}
