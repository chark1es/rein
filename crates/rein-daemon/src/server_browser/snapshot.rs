//! A page as accessibility text (ADR-283).
//!
//! The browser's own accessibility tree becomes the text the desktop app's
//! snapshot has: headings, words, and each thing that can be used with a
//! `[ref=eN]`. A ref stands for one node of one page and is never used again
//! for another.

use std::collections::HashMap;

use serde_json::Value;

/// Longest snapshot, in characters.
pub const MAX_CHARS: usize = 48_000;

/// Options of a dropdown that are named.
const MAX_OPTIONS: usize = 30;

/// Roles an agent can act on.
const INTERACTIVE: &[&str] = &[
    "link",
    "button",
    "checkbox",
    "radio",
    "slider",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "switch",
    "option",
    "spinbutton",
    "disclosuretriangle",
];

/// The refs handed out for the page a tab shows.
#[derive(Default)]
pub struct Refs {
    by_ref: HashMap<String, i64>,
    by_node: HashMap<i64, String>,
    next: u64,
}

impl Refs {
    /// The page changed: its refs mean nothing any more, and no later one is
    /// mistaken for them.
    pub fn clear(&mut self) {
        self.by_ref.clear();
        self.by_node.clear();
    }

    /// The node `reference` stands for.
    pub fn node(&self, reference: &str) -> Option<i64> {
        self.by_ref.get(reference).copied()
    }

    fn of(&mut self, node: i64) -> String {
        if let Some(reference) = self.by_node.get(&node) {
            return reference.clone();
        }
        self.next += 1;
        let reference = format!("e{}", self.next);
        self.by_ref.insert(reference.clone(), node);
        self.by_node.insert(node, reference.clone());
        reference
    }
}

fn squash(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > max {
        let mut short: String = text.chars().take(max - 1).collect();
        short.push('…');
        return short;
    }
    text
}

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// An `AXValue`'s text.
fn words(node: &Value, key: &str) -> String {
    match &node[key]["value"] {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn property<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node["properties"]
        .as_array()?
        .iter()
        .find(|property| property["name"] == name)
        .map(|property| &property["value"]["value"])
}

/// Whether a boolean or tristate property says yes.
fn is_on(node: &Value, name: &str) -> bool {
    matches!(property(node, name), Some(Value::Bool(true)))
        || property(node, name).and_then(Value::as_str) == Some("true")
}

struct Writer<'a> {
    nodes: HashMap<&'a str, &'a Value>,
    refs: &'a mut Refs,
    text: String,
    size: usize,
    cut: bool,
}

impl<'a> Writer<'a> {
    fn push(&mut self, depth: usize, line: &str) {
        if self.cut {
            return;
        }
        let length = depth * 2 + 3 + line.chars().count();
        if self.size + length > MAX_CHARS {
            self.cut = true;
            return;
        }
        self.size += length;
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(&"  ".repeat(depth));
        self.text.push_str("- ");
        self.text.push_str(line);
    }

    fn children(&self, node: &'a Value) -> Vec<&'a Value> {
        node["childIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| self.nodes.get(id.as_str()?).copied())
            .collect()
    }

    fn options(&self, node: &'a Value, found: &mut Vec<String>, depth: usize) {
        if depth > 6 {
            return;
        }
        for child in self.children(node) {
            if words(child, "role") == "option" {
                found.push(squash(&words(child, "name"), 80));
            } else {
                self.options(child, found, depth + 1);
            }
        }
    }

    /// `quiet` leaves out plain words: a heading's own are in its name.
    fn walk(&mut self, node: &'a Value, depth: usize, quiet: bool, level: usize) {
        // Pages nest deep; a tree this deep is a page trying to break it.
        if self.cut || level > 400 {
            return;
        }
        let role = words(node, "role").to_ascii_lowercase();
        let ignored = node["ignored"].as_bool().unwrap_or(false);
        if !ignored {
            if INTERACTIVE.contains(&role.as_str())
                && let Some(id) = node["backendDOMNodeId"].as_i64()
            {
                let line = self.usable(node, &role, id);
                self.push(depth, &line);
                return;
            }
            match role.as_str() {
                "statictext" => {
                    let name = squash(&words(node, "name"), 300);
                    if !quiet && !name.is_empty() {
                        self.push(depth, &format!("text: {name}"));
                    }
                    return;
                }
                "inlinetextbox" => return,
                "heading" => {
                    let name = quote(&squash(&words(node, "name"), 200));
                    let level_of = property(node, "level").and_then(Value::as_i64).unwrap_or(2);
                    self.push(depth, &format!("heading {name} [level={level_of}]"));
                    for child in self.children(node) {
                        self.walk(child, depth + 1, true, level + 1);
                    }
                    return;
                }
                "image" | "img" => {
                    let name = squash(&words(node, "name"), 120);
                    if !name.is_empty() {
                        self.push(depth, &format!("img {}", quote(&name)));
                    }
                }
                _ => {}
            }
        }
        for child in self.children(node) {
            self.walk(child, depth, quiet, level + 1);
        }
    }

    fn usable(&mut self, node: &'a Value, role: &str, id: i64) -> String {
        let name = quote(&squash(&words(node, "name"), 120));
        let mut line = format!("{role} {name} [ref={}]", self.refs.of(id));
        if role == "link"
            && let Some(url) = property(node, "url").and_then(Value::as_str)
        {
            line.push_str(&format!(" -> {}", squash(url, 500)));
        }
        let value = words(node, "value");
        if !value.is_empty() {
            // The browser says a password as bullets; how many is a hint too.
            let secret = value.chars().all(|c| matches!(c, '•' | '\u{25cf}' | '*'));
            let shown = if secret {
                "(hidden)".to_owned()
            } else {
                quote(&squash(&value, 200))
            };
            line.push_str(&format!(" value={shown}"));
        }
        if matches!(role, "combobox" | "listbox") {
            let mut options = Vec::new();
            self.options(node, &mut options, 0);
            if !options.is_empty() {
                let more = options.len().saturating_sub(MAX_OPTIONS);
                let named: Vec<String> = options
                    .iter()
                    .take(MAX_OPTIONS)
                    .map(|name| quote(name))
                    .collect();
                line.push_str(&format!(" options=[{}", named.join(", ")));
                if more > 0 {
                    line.push_str(&format!(", and {more} more"));
                }
                line.push(']');
            }
        }
        for (property, word) in [
            ("checked", " checked"),
            ("selected", " selected"),
            ("expanded", " expanded"),
            ("disabled", " disabled"),
        ] {
            if is_on(node, property) {
                line.push_str(word);
            }
        }
        line
    }
}

/// The text of the tree `Accessibility.getFullAXTree` answered with, and
/// whether the page goes on.
pub fn render(nodes: &[Value], refs: &mut Refs) -> (String, bool) {
    let mut writer = Writer {
        nodes: nodes
            .iter()
            .filter_map(|node| Some((node["nodeId"].as_str()?, node)))
            .collect(),
        refs,
        text: String::new(),
        size: 0,
        cut: false,
    };
    if let Some(root) = nodes.iter().find(|node| node["parentId"].is_null()) {
        writer.walk(root, 0, false, 0);
    }
    (writer.text, writer.cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, parent: Option<&str>, role: &str, name: &str, children: &[&str]) -> Value {
        let mut node = json!({
            "nodeId": id, "ignored": false, "role": {"value": role}, "name": {"value": name},
            "childIds": children, "backendDOMNodeId": id.parse::<i64>().unwrap(),
        });
        if let Some(parent) = parent {
            node["parentId"] = json!(parent);
        }
        node
    }

    fn page() -> Vec<Value> {
        let mut wrapper = node("2", Some("1"), "none", "", &["3", "5", "6", "7"]);
        wrapper["ignored"] = json!(true);
        let mut link = node("4", Some("3"), "link", "Docs", &[]);
        link["properties"] = json!([{"name": "url", "value": {"value": "https://example.com/d"}}]);
        let mut password = node("5", Some("2"), "textbox", "Password", &[]);
        password["value"] = json!({"value": "•••••••"});
        let mut choice = node("6", Some("2"), "combobox", "Size", &["8"]);
        choice["value"] = json!({"value": "Small"});
        vec![
            node("1", None, "RootWebArea", "Shop", &["2"]),
            wrapper,
            node("3", Some("2"), "heading", "Read the docs", &["4", "10"]),
            link,
            node("10", Some("3"), "StaticText", "Read the", &[]),
            password,
            choice,
            node("8", Some("6"), "MenuListPopup", "", &["9"]),
            node("9", Some("8"), "option", "Small", &[]),
            node("7", Some("2"), "StaticText", " Two   words ", &[]),
        ]
    }

    #[test]
    fn a_page_reads_as_headings_words_and_things_to_use() {
        let mut refs = Refs::default();
        let (text, cut) = render(&page(), &mut refs);
        assert_eq!(
            text,
            "- heading \"Read the docs\" [level=2]\n  \
             - link \"Docs\" [ref=e1] -> https://example.com/d\n\
             - textbox \"Password\" [ref=e2] value=(hidden)\n\
             - combobox \"Size\" [ref=e3] value=\"Small\" options=[\"Small\"]\n\
             - text: Two words"
        );
        assert!(!cut);
        assert_eq!(refs.node("e2"), Some(5));
    }

    #[test]
    fn a_ref_keeps_its_node_and_is_never_given_to_another_page_s() {
        let mut refs = Refs::default();
        render(&page(), &mut refs);
        render(&page(), &mut refs);
        assert_eq!(refs.node("e1"), Some(4), "the same page keeps its refs");
        refs.clear();
        assert_eq!(refs.node("e1"), None);
        let (text, _) = render(&page(), &mut refs);
        assert!(
            text.contains("[ref=e4]") && !text.contains("[ref=e1]"),
            "{text}"
        );
    }

    #[test]
    fn a_huge_page_is_cut_and_says_so() {
        let ids: Vec<String> = (2..2_000).map(|id| id.to_string()).collect();
        let names: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut nodes = vec![node("1", None, "RootWebArea", "", &names)];
        let long = "word ".repeat(50);
        nodes.extend(
            ids.iter()
                .map(|id| node(id, Some("1"), "StaticText", &long, &[])),
        );
        let (text, cut) = render(&nodes, &mut Refs::default());
        assert!(cut && text.chars().count() <= MAX_CHARS);
    }
}
