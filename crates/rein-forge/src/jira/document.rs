//! Jira's text formats.
//!
//! Jira Cloud stores rich text as a document tree (ADF), and Jira Service
//! Management's comment endpoint takes wiki markup. rein speaks Markdown, so
//! this module reads ADF as Markdown and writes Markdown as either.
//!
//! Text is never dropped: Markdown this module does not know stays as it was
//! typed, and an ADF node with no Markdown form is read as its text. That
//! second case cannot be written back, so [`read`] says whether an edit would
//! keep the whole document.

use serde_json::{Value, json};

/// Lists and quotes nested deeper than this are read as plain text.
const MAX_DEPTH: usize = 12;
/// How far, in bytes, a link's label and an emphasised run are looked for.
/// Without a bound, a text of nothing but openers reads itself once per one.
const MAX_LABEL: usize = 2_000;
const MAX_EMPHASIS: usize = 10_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Marks {
    link: Option<String>,
    strong: bool,
    strike: bool,
    em: bool,
    code: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Inline {
    Text(String, Marks),
    Break,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Block {
    Paragraph(Vec<Inline>),
    Heading(usize, Vec<Inline>),
    Bullets(Vec<Vec<Block>>),
    Numbers(u64, Vec<Vec<Block>>),
    Code(Option<String>, String),
    Quote(Vec<Block>),
    Rule,
}

/// An ADF document as Markdown, and whether writing that Markdown back keeps
/// everything the document says.
pub(super) fn read(document: &Value) -> (String, bool) {
    if document.is_null() {
        return (String::new(), true);
    }
    let mut lossless = true;
    let blocks = adf_blocks(&document["content"], &mut lossless);
    let markdown = markdown(&blocks);
    let same = lossless && same_blocks(&blocks, &parse(&markdown));
    (markdown, same)
}

/// Markdown as an ADF document.
pub(super) fn to_adf(text: &str) -> Value {
    json!({"type": "doc", "version": 1, "content": adf(&parse(text), true)})
}

/// Markdown as wiki markup.
pub(super) fn to_wiki(text: &str) -> String {
    wiki_blocks(&parse(text))
}

// ---------------------------------------------------------------------------
// ADF
// ---------------------------------------------------------------------------

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn children(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn plain(text: &str) -> Vec<Inline> {
    if text.is_empty() {
        return Vec::new();
    }
    vec![Inline::Text(text.to_owned(), Marks::default())]
}

fn adf_blocks(content: &Value, lossless: &mut bool) -> Vec<Block> {
    let mut blocks = Vec::new();
    for node in children(content) {
        adf_block(node, &mut blocks, lossless);
    }
    blocks
}

fn adf_items(node: &Value, lossless: &mut bool) -> Vec<Vec<Block>> {
    children(&node["content"])
        .map(|item| adf_blocks(&item["content"], lossless))
        .collect()
}

fn adf_block(node: &Value, blocks: &mut Vec<Block>, lossless: &mut bool) {
    // Alignment and indentation have no Markdown.
    if node["marks"]
        .as_array()
        .is_some_and(|marks| !marks.is_empty())
    {
        *lossless = false;
    }
    match text_of(&node["type"]) {
        "paragraph" => blocks.push(Block::Paragraph(adf_inlines(&node["content"], lossless))),
        "heading" => {
            let level = node["attrs"]["level"].as_u64().unwrap_or(1).clamp(1, 6) as usize;
            blocks.push(Block::Heading(
                level,
                adf_inlines(&node["content"], lossless),
            ));
        }
        "bulletList" => blocks.push(Block::Bullets(adf_items(node, lossless))),
        "orderedList" => blocks.push(Block::Numbers(
            node["attrs"]["order"].as_u64().unwrap_or(1),
            adf_items(node, lossless),
        )),
        "codeBlock" => blocks.push(Block::Code(
            Some(text_of(&node["attrs"]["language"]).to_owned())
                .filter(|language| !language.is_empty()),
            children(&node["content"])
                .map(|text| text_of(&text["text"]))
                .collect(),
        )),
        "blockquote" => blocks.push(Block::Quote(adf_blocks(&node["content"], lossless))),
        "rule" => blocks.push(Block::Rule),
        "panel" => {
            *lossless = false;
            blocks.push(Block::Quote(adf_blocks(&node["content"], lossless)));
        }
        "table" => {
            *lossless = false;
            for row in children(&node["content"]) {
                let mut line = Vec::new();
                for (index, cell) in children(&row["content"]).enumerate() {
                    if index > 0 {
                        line.extend(plain(" | "));
                    }
                    let cell = adf_blocks(&cell["content"], lossless);
                    line.extend(one_line(&cell));
                }
                blocks.push(Block::Paragraph(line));
            }
        }
        "taskList" | "decisionList" => {
            *lossless = false;
            let items = children(&node["content"])
                .map(|item| {
                    let mut line = match text_of(&item["attrs"]["state"]) {
                        "DONE" => plain("[x] "),
                        "TODO" => plain("[ ] "),
                        _ => Vec::new(),
                    };
                    line.extend(adf_inlines(&item["content"], lossless));
                    vec![Block::Paragraph(line)]
                })
                .collect();
            blocks.push(Block::Bullets(items));
        }
        "text" | "hardBreak" | "mention" | "emoji" | "inlineCard" | "status" | "date" => {
            *lossless = false;
            blocks.push(Block::Paragraph(adf_inlines(&json!([node]), lossless)));
        }
        _ => {
            // Expands, layouts, cards, media and whatever Jira adds next: the
            // text inside is what can be read here.
            *lossless = false;
            let attrs = &node["attrs"];
            for text in [&attrs["title"], &attrs["url"]] {
                let text = plain(text_of(text));
                if !text.is_empty() {
                    blocks.push(Block::Paragraph(text));
                }
            }
            if text_of(&node["type"]) == "media" {
                let name = match text_of(&attrs["alt"]) {
                    "" => "attachment",
                    alt => alt,
                };
                blocks.push(Block::Paragraph(plain(&format!("[{name}]"))));
            }
            blocks.extend(adf_blocks(&node["content"], lossless));
        }
    }
}

/// A cell's text on one line.
fn one_line(blocks: &[Block]) -> Vec<Inline> {
    let mut line = Vec::new();
    for block in blocks {
        if !line.is_empty() {
            line.extend(plain(" "));
        }
        match block {
            Block::Paragraph(inlines) | Block::Heading(_, inlines) => {
                line.extend(inlines.iter().map(|inline| match inline {
                    Inline::Break => Inline::Text(" ".into(), Marks::default()),
                    text => text.clone(),
                }));
            }
            Block::Code(_, text) => line.extend(plain(&text.replace('\n', " "))),
            Block::Quote(inner) => line.extend(one_line(inner)),
            Block::Bullets(items) | Block::Numbers(_, items) => {
                for item in items {
                    line.extend(one_line(item));
                    line.extend(plain(" "));
                }
            }
            Block::Rule => {}
        }
    }
    line
}

fn adf_inlines(content: &Value, lossless: &mut bool) -> Vec<Inline> {
    let mut inlines = Vec::new();
    for node in children(content) {
        let attrs = &node["attrs"];
        match text_of(&node["type"]) {
            "text" => {
                let mut marks = Marks::default();
                for mark in children(&node["marks"]) {
                    match text_of(&mark["type"]) {
                        "strong" => marks.strong = true,
                        "em" => marks.em = true,
                        "strike" => marks.strike = true,
                        "code" => marks.code = true,
                        "link" => marks.link = Some(text_of(&mark["attrs"]["href"]).to_owned()),
                        // Colours, underlines and the rest.
                        _ => *lossless = false,
                    }
                }
                let text = text_of(&node["text"]);
                if marks.link.is_none() && !marks.code {
                    // Markdown links a bare address, so read it as linked.
                    push_text(&mut inlines, text, &marks);
                } else if !text.is_empty() {
                    inlines.push(Inline::Text(text.to_owned(), marks));
                }
            }
            "hardBreak" => inlines.push(Inline::Break),
            "emoji" => {
                let text = match text_of(&attrs["text"]) {
                    "" => text_of(&attrs["shortName"]),
                    text => text,
                };
                inlines.extend(plain(text));
            }
            "inlineCard" => push_text(&mut inlines, text_of(&attrs["url"]), &Marks::default()),
            "mention" => {
                *lossless = false;
                inlines.extend(plain(text_of(&attrs["text"])));
            }
            "status" => {
                *lossless = false;
                inlines.extend(plain(&format!("[{}]", text_of(&attrs["text"]))));
            }
            "date" => {
                *lossless = false;
                let day = text_of(&attrs["timestamp"])
                    .parse::<i64>()
                    .ok()
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|at| at.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                inlines.extend(plain(&day));
            }
            _ => {
                *lossless = false;
                inlines.extend(plain(text_of(&node["text"])));
                inlines.extend(adf_inlines(&node["content"], lossless));
            }
        }
    }
    inlines
}

/// Blocks as ADF nodes. Lists and quotes hold fewer kinds of block than a
/// document does, so inside them a heading is a paragraph and a quote is its
/// content; Jira refuses the whole document otherwise.
fn adf(blocks: &[Block], top: bool) -> Vec<Value> {
    let mut nodes = Vec::new();
    for block in blocks {
        match block {
            Block::Paragraph(inlines) => nodes.push(paragraph(inlines)),
            Block::Heading(level, inlines) if top => nodes.push(json!({
                "type": "heading", "attrs": {"level": level}, "content": adf_text(inlines)
            })),
            Block::Heading(_, inlines) => nodes.push(paragraph(inlines)),
            Block::Bullets(items) => nodes.push(json!({
                "type": "bulletList", "content": adf_list(items)
            })),
            Block::Numbers(start, items) => nodes.push(json!({
                "type": "orderedList", "attrs": {"order": start}, "content": adf_list(items)
            })),
            Block::Code(language, text) => {
                let mut node = json!({"type": "codeBlock"});
                if let Some(language) = language {
                    node["attrs"] = json!({"language": language});
                }
                if !text.is_empty() {
                    node["content"] = json!([{"type": "text", "text": text}]);
                }
                nodes.push(node);
            }
            Block::Quote(inner) if top => {
                let mut content = adf(inner, false);
                if content.is_empty() {
                    content.push(paragraph(&[]));
                }
                nodes.push(json!({"type": "blockquote", "content": content}));
            }
            Block::Quote(inner) => nodes.extend(adf(inner, false)),
            Block::Rule if top => nodes.push(json!({"type": "rule"})),
            Block::Rule => nodes.push(paragraph(&plain("---"))),
        }
    }
    nodes
}

fn adf_list(items: &[Vec<Block>]) -> Vec<Value> {
    items
        .iter()
        .map(|item| {
            let mut content = adf(item, false);
            // An item cannot start with a list, nor be empty.
            if !content
                .first()
                .is_some_and(|node| matches!(text_of(&node["type"]), "paragraph" | "codeBlock"))
            {
                content.insert(0, paragraph(&[]));
            }
            json!({"type": "listItem", "content": content})
        })
        .collect()
}

fn paragraph(inlines: &[Inline]) -> Value {
    json!({"type": "paragraph", "content": adf_text(inlines)})
}

fn adf_text(inlines: &[Inline]) -> Vec<Value> {
    inlines
        .iter()
        .filter_map(|inline| match inline {
            Inline::Break => Some(json!({"type": "hardBreak"})),
            Inline::Text(text, _) if text.is_empty() => None,
            Inline::Text(text, marks) => {
                let mut list = Vec::new();
                if let Some(href) = &marks.link {
                    list.push(json!({"type": "link", "attrs": {"href": href}}));
                }
                if marks.code {
                    // ADF allows only a link beside `code`.
                    list.push(json!({"type": "code"}));
                } else {
                    for (on, name) in [
                        (marks.strong, "strong"),
                        (marks.em, "em"),
                        (marks.strike, "strike"),
                    ] {
                        if on {
                            list.push(json!({"type": name}));
                        }
                    }
                }
                let mut node = json!({"type": "text", "text": text});
                if !list.is_empty() {
                    node["marks"] = json!(list);
                }
                Some(node)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Comparing
// ---------------------------------------------------------------------------

/// The characters of a line with their marks. Emphasis on a space cannot be
/// seen and Markdown cannot write it, so it does not count.
fn flat(inlines: &[Inline]) -> Vec<(char, Marks)> {
    let mut flat: Vec<(char, Marks)> = Vec::new();
    for inline in inlines {
        match inline {
            Inline::Break => flat.push(('\n', Marks::default())),
            Inline::Text(text, marks) => flat.extend(text.chars().map(|letter| {
                let marks = if letter.is_whitespace() && !marks.code {
                    Marks {
                        link: marks.link.clone(),
                        ..Marks::default()
                    }
                } else {
                    marks.clone()
                };
                (letter, marks)
            })),
        }
    }
    while flat
        .last()
        .is_some_and(|(letter, _)| letter.is_whitespace())
    {
        flat.pop();
    }
    flat
}

/// A blank paragraph is spacing, which Markdown does with a blank line.
fn blank(block: &Block) -> bool {
    matches!(block, Block::Paragraph(line) if flat(line).is_empty())
}

fn same_blocks(left: &[Block], right: &[Block]) -> bool {
    let kept = |blocks: &[Block]| -> Vec<Block> {
        blocks
            .iter()
            .filter(|block| !blank(block))
            .cloned()
            .collect()
    };
    let (left, right) = (kept(left), kept(right));
    left.len() == right.len()
        && left.iter().zip(&right).all(|pair| match pair {
            (Block::Paragraph(a), Block::Paragraph(b)) => flat(a) == flat(b),
            (Block::Heading(x, a), Block::Heading(y, b)) => x == y && flat(a) == flat(b),
            (Block::Bullets(a), Block::Bullets(b)) => same_items(a, b),
            (Block::Numbers(x, a), Block::Numbers(y, b)) => x == y && same_items(a, b),
            (Block::Quote(a), Block::Quote(b)) => same_blocks(a, b),
            (a, b) => a == b,
        })
}

fn same_items(left: &[Vec<Block>], right: &[Vec<Block>]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same_blocks(a, b))
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Which mark a level of nesting looks at, outermost first.
const LAYERS: usize = 4;

fn layer(marks: &Marks, index: usize) -> bool {
    match index {
        0 => marks.link.is_some(),
        1 => marks.strong,
        2 => marks.strike,
        _ => marks.em,
    }
}

/// Formats a marked run for the target syntax, given its nesting level and inner text.
type WrapRun<'a> = dyn Fn(usize, &Marks, &str, &[Inline]) -> String + 'a;

/// Writes a line with each run of a mark wrapped once, whatever its pieces.
fn nested(
    inlines: &[Inline],
    index: usize,
    leaf: &dyn Fn(&Inline) -> String,
    wrap: &WrapRun<'_>,
) -> String {
    if index == LAYERS {
        return inlines.iter().map(leaf).collect();
    }
    let marks_of = |inline: &Inline| match inline {
        Inline::Text(_, marks) => marks.clone(),
        Inline::Break => Marks::default(),
    };
    let mut output = String::new();
    let mut start = 0;
    while start < inlines.len() {
        let marks = marks_of(&inlines[start]);
        let on = layer(&marks, index);
        let mut end = start + 1;
        while end < inlines.len() {
            let next = marks_of(&inlines[end]);
            if layer(&next, index) != on || (index == 0 && next.link != marks.link) {
                break;
            }
            end += 1;
        }
        let run = &inlines[start..end];
        let inner = nested(run, index + 1, leaf, wrap);
        if on {
            // A mark next to a space does not count as one, in either format.
            let text = inner.trim();
            let lead = &inner[..inner.len() - inner.trim_start().len()];
            let tail = &inner[inner.trim_end().len()..];
            if text.is_empty() {
                output.push_str(&inner);
            } else {
                output.push_str(lead);
                output.push_str(&wrap(index, &marks, text, run));
                output.push_str(tail);
            }
        } else {
            output.push_str(&inner);
        }
        start = end;
    }
    output
}

fn raw(run: &[Inline]) -> String {
    run.iter()
        .map(|inline| match inline {
            Inline::Text(text, _) => text.as_str(),
            Inline::Break => " ",
        })
        .collect()
}

fn markdown(blocks: &[Block]) -> String {
    blocks
        .iter()
        .filter(|block| !blank(block))
        .map(markdown_block)
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn markdown_block(block: &Block) -> String {
    match block {
        Block::Paragraph(inlines) => markdown_line(inlines),
        Block::Heading(level, inlines) => format!(
            "{} {}",
            "#".repeat(*level),
            markdown_line(inlines).replace("\\\n", " ")
        ),
        Block::Bullets(items) => markdown_items(items, |_| "- ".into()),
        Block::Numbers(start, items) => markdown_items(items, |index| {
            format!("{}. ", start.saturating_add(index as u64))
        }),
        Block::Code(language, text) => {
            let longest = longest_run(text, '`');
            let fence = "`".repeat(longest.max(2) + 1);
            format!(
                "{fence}{}\n{text}\n{fence}",
                language.as_deref().unwrap_or_default()
            )
        }
        Block::Quote(inner) => markdown(inner)
            .lines()
            .map(|line| {
                if line.is_empty() {
                    ">".to_owned()
                } else {
                    format!("> {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Block::Rule => "---".into(),
    }
}

fn markdown_items(items: &[Vec<Block>], marker: impl Fn(usize) -> String) -> String {
    let mut lines = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let marker = marker(index);
        let mut text = String::new();
        for (at, block) in item.iter().enumerate() {
            if at > 0 {
                let list = matches!(block, Block::Bullets(_) | Block::Numbers(..));
                text.push_str(if list { "\n" } else { "\n\n" });
            }
            text.push_str(&markdown_block(block));
        }
        let indent = " ".repeat(marker.len());
        let mut wrote = false;
        for line in text.lines() {
            lines.push(match (wrote, line.is_empty()) {
                (false, _) => format!("{marker}{line}"),
                (true, true) => String::new(),
                (true, false) => format!("{indent}{line}"),
            });
            wrote = true;
        }
        if !wrote {
            lines.push(marker.trim_end().to_owned());
        }
    }
    lines.join("\n")
}

fn longest_run(text: &str, wanted: char) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for letter in text.chars() {
        run = if letter == wanted { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

fn markdown_line(inlines: &[Inline]) -> String {
    let text = nested(
        inlines,
        0,
        &|inline| match inline {
            Inline::Break => "\\\n".into(),
            Inline::Text(text, marks) if marks.code => {
                let ticks = "`".repeat(longest_run(text, '`') + 1);
                let pad = if text.starts_with(['`', ' ']) || text.ends_with(['`', ' ']) {
                    " "
                } else {
                    ""
                };
                format!("{ticks}{pad}{text}{pad}{ticks}")
            }
            Inline::Text(text, _) => escape_markdown(text),
        },
        &|index, marks, inner, run| match index {
            0 => {
                let href = marks.link.as_deref().unwrap_or_default();
                if raw(run) == href && address_end(href) == href.len() {
                    format!("<{href}>")
                } else {
                    let href = href
                        .replace(' ', "%20")
                        .replace('(', "%28")
                        .replace(')', "%29");
                    format!("[{inner}]({href})")
                }
            }
            1 => format!("**{inner}**"),
            2 => format!("~~{inner}~~"),
            _ => format!("*{inner}*"),
        },
    );
    text.split("\\\n")
        .map(escape_line_start)
        .collect::<Vec<_>>()
        .join("\\\n")
}

fn escape_markdown(text: &str) -> String {
    let letters: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut at = 0;
    while at < letters.len() {
        let letter = letters[at];
        let before = at.checked_sub(1).map(|index| letters[index]);
        let after = letters.get(at + 1).copied();
        let word = |letter: Option<char>| letter.is_some_and(char::is_alphanumeric);
        let special = match letter {
            '\\' | '`' | '*' | '[' | ']' | '<' => true,
            // `snake_case` is not emphasis.
            '_' => !(word(before) && word(after)),
            '~' => before == Some('~') || after == Some('~'),
            '&' => after.is_some_and(|next| next.is_ascii_alphabetic() || next == '#'),
            // Before a link this would read as an image.
            '!' => after.is_none(),
            _ => false,
        };
        if special {
            output.push('\\');
        }
        output.push(letter);
        at += 1;
    }
    output
}

/// Keeps a line of text from starting a heading, list, quote or rule.
fn escape_line_start(line: &str) -> String {
    let line = line.trim_start();
    if line.starts_with(['#', '>', '-', '+', '=', '~']) {
        return format!("\\{line}");
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits > 0 && line[digits..].starts_with(['.', ')']) {
        return format!("{}\\{}", &line[..digits], &line[digits..]);
    }
    line.to_owned()
}

fn wiki_blocks(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|block| match block {
            Block::Paragraph(inlines) => wiki_line(inlines, "\n"),
            Block::Heading(level, inlines) => format!("h{level}. {}", wiki_line(inlines, " ")),
            Block::Bullets(items) => wiki_items(items, "*"),
            Block::Numbers(_, items) => wiki_items(items, "#"),
            // Not `{code}`: Jira shows customers an error for a language it
            // does not know, and colours unnamed code as Java.
            Block::Code(_, text) => noformat(text),
            Block::Quote(inner) => format!("{{quote}}\n{}\n{{quote}}", wiki_blocks(inner)),
            Block::Rule => "----".into(),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn noformat(text: &str) -> String {
    // The one thing the block cannot hold is its own closing tag.
    let text = text.replace("{noformat}", "{ noformat}");
    format!("{{noformat}}\n{text}\n{{noformat}}")
}

fn wiki_items(items: &[Vec<Block>], marker: &str) -> String {
    let mut lines = Vec::new();
    for item in items {
        let mut line = format!("{marker} ");
        let mut below = Vec::new();
        let mut started = false;
        for block in item {
            match block {
                Block::Bullets(inner) => below.push(wiki_items(inner, &format!("{marker}*"))),
                Block::Numbers(_, inner) => below.push(wiki_items(inner, &format!("{marker}#"))),
                Block::Paragraph(inlines) | Block::Heading(_, inlines) => {
                    if started {
                        line.push_str(" \\\\ ");
                    }
                    line.push_str(&wiki_line(inlines, " \\\\ "));
                    started = true;
                }
                other => {
                    if started {
                        line.push('\n');
                    }
                    line.push_str(&wiki_blocks(std::slice::from_ref(other)));
                    started = true;
                }
            }
        }
        lines.push(line);
        lines.extend(below);
    }
    lines.join("\n")
}

fn wiki_line(inlines: &[Inline], line_break: &str) -> String {
    let text = nested(
        inlines,
        0,
        &|inline| match inline {
            Inline::Break => "\n".into(),
            Inline::Text(text, marks) if marks.code => format!("{{{{{}}}}}", escape_wiki(text)),
            Inline::Text(text, _) => escape_wiki(text),
        },
        &|index, marks, inner, run| match index {
            0 => {
                let href = marks
                    .link
                    .as_deref()
                    .unwrap_or_default()
                    .replace('|', "%7C")
                    .replace('[', "%5B")
                    .replace(']', "%5D")
                    .replace('{', "%7B")
                    .replace('}', "%7D");
                if raw(run) == marks.link.as_deref().unwrap_or_default() {
                    format!("[{href}]")
                } else {
                    format!("[{}|{href}]", inner.replace('\n', " "))
                }
            }
            1 => format!("{{*}}{inner}{{*}}"),
            2 => format!("{{-}}{inner}{{-}}"),
            _ => format!("{{_}}{inner}{{_}}"),
        },
    );
    text.split('\n')
        .map(|line| {
            let line = line.trim_start();
            let bytes = line.as_bytes();
            let heading = bytes.len() > 2
                && bytes[0] == b'h'
                && (b'1'..=b'6').contains(&bytes[1])
                && bytes[2] == b'.';
            if heading || line.starts_with("bq.") {
                format!("{}\\{}", &line[..2], &line[2..])
            } else if line.starts_with(['#', '*', '-']) {
                format!("\\{line}")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(line_break)
}

/// Text with a backslash before whatever would start wiki markup, and only
/// there: a customer may read this as it is in an email.
fn escape_wiki(text: &str) -> String {
    let letters: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    for (at, &letter) in letters.iter().enumerate() {
        let before = at.checked_sub(1).map(|index| letters[index]);
        let after = letters.get(at + 1).copied();
        let special = match letter {
            // Two backslashes are a line break, so a backslash is an entity.
            '\\' => {
                output.push_str("&#92;");
                continue;
            }
            '{' | '}' | '[' | ']' | '|' => true,
            // These open a mark or an image before a word, not inside one.
            '*' | '_' | '+' | '-' | '^' | '~' | '!' => {
                !before.is_some_and(char::is_alphanumeric)
                    && !after.is_some_and(char::is_whitespace)
            }
            '?' => before == Some('?') || after == Some('?'),
            // `(x)` and `(on)` are icons.
            '(' => letters[at + 1..]
                .iter()
                .take(4)
                .position(|next| *next == ')')
                .is_some_and(|length| length > 0),
            _ => false,
        };
        if special {
            output.push('\\');
        }
        output.push(letter);
    }
    output
}

// ---------------------------------------------------------------------------
// Reading Markdown
// ---------------------------------------------------------------------------

fn parse(text: &str) -> Vec<Block> {
    let text = text.replace("\r\n", "\n").replace('\t', "    ");
    let lines: Vec<&str> = text.split('\n').collect();
    parse_lines(&lines, 0)
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// A list marker: its indent, the width up to its text, and its number.
struct Marker {
    indent: usize,
    width: usize,
    number: Option<u64>,
}

fn marker(line: &str) -> Option<Marker> {
    let indent = indent_of(line);
    let rest = &line[indent..];
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (length, number) = if digits == 0 {
        rest.starts_with(['-', '*', '+']).then_some((1, None))?
    } else {
        if digits > 9 || !rest[digits..].starts_with(['.', ')']) {
            return None;
        }
        (digits + 1, rest[..digits].parse().ok())
    };
    let after = &rest[length..];
    if !after.is_empty() && !after.starts_with(' ') {
        return None;
    }
    if is_rule(line) {
        return None;
    }
    Some(Marker {
        indent,
        width: indent + length + 1,
        number,
    })
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    ['-', '*', '_'].iter().any(|mark| {
        line.chars().filter(|letter| letter == mark).count() >= 3
            && line.chars().all(|letter| letter == *mark || letter == ' ')
    })
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let line = line.trim();
    let level = line.len() - line.trim_start_matches('#').len();
    let rest = &line[level..];
    ((1..=6).contains(&level) && rest.starts_with(' ')).then(|| (level, rest.trim()))
}

/// A fence's character and length.
fn fence(line: &str) -> Option<(char, usize)> {
    let line = line.trim();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = line.len() - line.trim_start_matches(mark).len();
    // `` ```a``` `` on one line is inline code.
    (length >= 3 && !line[length..].contains('`')).then_some((mark, length))
}

fn starts_block(line: &str) -> bool {
    heading(line).is_some()
        || fence(line).is_some()
        || is_rule(line)
        || line.trim_start().starts_with('>')
        // As in CommonMark, only a list that starts at 1 interrupts a sentence.
        || marker(line).is_some_and(|found| found.number.is_none_or(|number| number == 1))
}

fn parse_lines(lines: &[&str], depth: usize) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        if line.trim().is_empty() {
            at += 1;
        } else if let Some((mark, length)) = fence(line) {
            let language = line.trim()[length..].trim();
            let indent = indent_of(line);
            at += 1;
            let mut code = Vec::new();
            while at < lines.len() {
                let text = lines[at];
                at += 1;
                let closing = text.trim();
                if closing.len() >= length && closing.chars().all(|letter| letter == mark) {
                    break;
                }
                code.push(&text[indent.min(indent_of(text))..]);
            }
            blocks.push(Block::Code(
                Some(language.to_owned()).filter(|language| !language.is_empty()),
                code.join("\n"),
            ));
        } else if let Some((level, text)) = heading(line) {
            blocks.push(Block::Heading(level, parse_line(text)));
            at += 1;
        } else if is_rule(line) {
            blocks.push(Block::Rule);
            at += 1;
        } else if depth < MAX_DEPTH && line.trim_start().starts_with('>') {
            let mut inner = Vec::new();
            while let Some(text) = lines
                .get(at)
                .and_then(|line| line.trim_start().strip_prefix('>'))
            {
                inner.push(text.strip_prefix(' ').unwrap_or(text));
                at += 1;
            }
            blocks.push(Block::Quote(parse_lines(&inner, depth + 1)));
        } else if depth < MAX_DEPTH
            && let Some(first) = marker(line)
        {
            let (items, next) = parse_items(lines, at, &first, depth);
            blocks.push(match first.number {
                Some(start) => Block::Numbers(start, items),
                None => Block::Bullets(items),
            });
            at = next;
        } else {
            let mut text = vec![line.trim_start()];
            at += 1;
            while at < lines.len() && !lines[at].trim().is_empty() && !starts_block(lines[at]) {
                text.push(lines[at].trim_start());
                at += 1;
            }
            blocks.push(Block::Paragraph(parse_line(&text.join("\n"))));
        }
    }
    blocks
}

/// The items of the list starting at `at`, and the line after it.
fn parse_items(
    lines: &[&str],
    mut at: usize,
    first: &Marker,
    depth: usize,
) -> (Vec<Vec<Block>>, usize) {
    let mut items: Vec<Vec<&str>> = Vec::new();
    let mut width = first.width;
    let mut blank = false;
    while at < lines.len() {
        let line = lines[at];
        let indent = indent_of(line);
        if line.trim().is_empty() {
            blank = true;
            if let Some(item) = items.last_mut() {
                item.push("");
            }
            at += 1;
            continue;
        }
        let found = marker(line);
        let child = found
            .as_ref()
            .is_some_and(|found| found.indent >= first.indent + 2);
        if !items.is_empty() && (indent >= width || child) {
            if let Some(item) = items.last_mut() {
                item.push(&line[indent.min(width)..]);
            }
        } else if let Some(found) = found {
            if found.number.is_some() != first.number.is_some() {
                break;
            }
            width = found.width;
            items.push(vec![line.get(found.width..).unwrap_or_default()]);
        } else if !blank && !starts_block(line) {
            // A line that only wrapped still belongs to the item.
            if let Some(item) = items.last_mut() {
                item.push(line.trim_start());
            }
        } else {
            break;
        }
        blank = false;
        at += 1;
    }
    let items = items
        .iter()
        .map(|item| parse_lines(item, depth + 1))
        .collect();
    (items, at)
}

fn parse_line(text: &str) -> Vec<Inline> {
    let mut inlines = Vec::new();
    parse_inline(text, &Marks::default(), 0, &mut inlines);
    inlines
}

/// Text with its bare addresses linked.
fn push_text(inlines: &mut Vec<Inline>, text: &str, marks: &Marks) {
    let mut rest = text;
    let mut pushed = 0;
    while marks.link.is_none() {
        let Some(start) = ["https://", "http://"]
            .iter()
            .filter_map(|scheme| rest[pushed..].find(scheme))
            .min()
            .map(|start| start + pushed)
        else {
            break;
        };
        let length = address_end(&rest[start..]);
        let inside = rest[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        if inside || length == 0 {
            pushed = start + "http".len();
            continue;
        }
        if start > 0 {
            inlines.push(Inline::Text(rest[..start].to_owned(), marks.clone()));
        }
        let address = &rest[start..start + length];
        inlines.push(Inline::Text(
            address.to_owned(),
            Marks {
                link: Some(address.to_owned()),
                ..marks.clone()
            },
        ));
        rest = &rest[start + length..];
        pushed = 0;
    }
    if !rest.is_empty() {
        inlines.push(Inline::Text(rest.to_owned(), marks.clone()));
    }
}

/// How long the web address at the start of `text` is, without the
/// punctuation that ends its sentence; 0 when there is none.
fn address_end(text: &str) -> usize {
    let Some(host) = ["https://", "http://"]
        .iter()
        .find_map(|scheme| text.starts_with(scheme).then_some(scheme.len()))
    else {
        return 0;
    };
    let end = text
        .find(|letter: char| letter.is_whitespace() || matches!(letter, '<' | '>' | '"' | '`'))
        .unwrap_or(text.len());
    let trimmed = text[..end].trim_end_matches([
        '.', ',', ';', ':', '!', '?', ')', ']', '\'', '*', '_', '~', '\\',
    ]);
    if trimmed.len() > host {
        trimmed.len()
    } else {
        0
    }
}

fn parse_inline(text: &str, marks: &Marks, depth: usize, inlines: &mut Vec<Inline>) {
    let mut buffer = String::new();
    let mut at = 0;
    let flush = |buffer: &mut String, inlines: &mut Vec<Inline>| {
        push_text(inlines, buffer, marks);
        buffer.clear();
    };
    while let Some(letter) = text[at..].chars().next() {
        let rest = &text[at..];
        let next = rest[letter.len_utf8()..].chars().next();
        if letter == '\\' && next.is_some_and(|next| next.is_ascii_punctuation()) {
            // An escaped character is text, never the start of a mark.
            buffer.push(next.unwrap_or_default());
            at += 2;
            continue;
        }
        if letter == '\n' || (letter == '\\' && next == Some('\n')) {
            while buffer.ends_with(' ') {
                buffer.pop();
            }
            flush(&mut buffer, inlines);
            inlines.push(Inline::Break);
            at += if letter == '\n' { 1 } else { 2 };
            continue;
        }
        if letter == '`' {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            if let Some(length) = code_end(&rest[ticks..], ticks) {
                let mut code = rest[ticks..ticks + length].replace('\n', " ");
                if code.starts_with(' ') && code.ends_with(' ') && !code.trim().is_empty() {
                    code = code[1..code.len() - 1].to_owned();
                }
                flush(&mut buffer, inlines);
                inlines.push(Inline::Text(
                    code,
                    Marks {
                        link: marks.link.clone(),
                        code: true,
                        ..Marks::default()
                    },
                ));
                at += ticks * 2 + length;
            } else {
                buffer.push_str(&rest[..ticks]);
                at += ticks;
            }
            continue;
        }
        if depth < MAX_DEPTH {
            if marks.link.is_none() {
                let image = usize::from(letter == '!' && next == Some('['));
                if let Some((label, href, length)) = link(&rest[image..]) {
                    flush(&mut buffer, inlines);
                    let marks = Marks {
                        link: Some(href.to_owned()),
                        ..marks.clone()
                    };
                    let label = if label.trim().is_empty() { href } else { label };
                    parse_inline(label, &marks, depth + 1, inlines);
                    at += image + length;
                    continue;
                }
                if rest.starts_with("<http")
                    && let Some(end) = rest.find('>')
                    && end > 1
                    && address_end(&rest[1..end]) == end - 1
                {
                    flush(&mut buffer, inlines);
                    push_text(inlines, &rest[1..end], marks);
                    at += end + 1;
                    continue;
                }
                let length = address_end(rest);
                if length > 0 && !buffer.ends_with(char::is_alphanumeric) {
                    // Its underscores and stars are not emphasis.
                    flush(&mut buffer, inlines);
                    push_text(inlines, &rest[..length], marks);
                    at += length;
                    continue;
                }
            }
            if let Some((inner, length, marks)) = emphasis(text, at, marks) {
                flush(&mut buffer, inlines);
                parse_inline(inner, &marks, depth + 1, inlines);
                at += length;
                continue;
            }
        }
        // A run of the same mark that opened nothing is text as a whole.
        let run = if matches!(letter, '*' | '_' | '~') {
            rest.len() - rest.trim_start_matches(letter).len()
        } else {
            letter.len_utf8()
        };
        buffer.push_str(&rest[..run]);
        at += run;
    }
    flush(&mut buffer, inlines);
}

/// Where a code span opened by `ticks` backticks closes.
fn code_end(text: &str, ticks: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(found) = text[at..].find('`') {
        let start = at + found;
        let run = text[start..].len() - text[start..].trim_start_matches('`').len();
        if run == ticks {
            return Some(start);
        }
        at = start + run;
    }
    None
}

/// `[label](address)` at the start of `text`, and its length.
fn link(text: &str) -> Option<(&str, &str, usize)> {
    if !text.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    let mut skip = false;
    let mut close = None;
    for (at, letter) in text.char_indices() {
        if skip {
            skip = false;
            continue;
        }
        if at > MAX_LABEL {
            return None;
        }
        match letter {
            '\\' => skip = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(at);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let target = text[close + 1..].strip_prefix('(')?;
    let end = target.find(')')?;
    // A title after the address is dropped with the brackets.
    let href = target[..end].split_whitespace().next()?;
    let href = href.trim_start_matches('<').trim_end_matches('>');
    let lower = href.to_ascii_lowercase();
    let safe = ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme) && lower.len() > scheme.len());
    safe.then(|| (&text[1..close], href, close + 2 + end + 1))
}

/// An emphasised run starting at `at`: its inner text, its whole length and
/// the marks inside it.
fn emphasis<'a>(text: &'a str, at: usize, marks: &Marks) -> Option<(&'a str, usize, Marks)> {
    let rest = &text[at..];
    let letter = rest.chars().next()?;
    let run = rest.len() - rest.trim_start_matches(letter).len();
    let (width, inner_marks) = match (letter, run) {
        ('*' | '_', 1) if !marks.em => (
            1,
            Marks {
                em: true,
                ..marks.clone()
            },
        ),
        ('*' | '_', 2 | 3) if !marks.strong => (
            2,
            Marks {
                strong: true,
                ..marks.clone()
            },
        ),
        ('~', 2) if !marks.strike => (
            2,
            Marks {
                strike: true,
                ..marks.clone()
            },
        ),
        _ => return None,
    };
    let word = |letter: Option<char>| letter.is_some_and(char::is_alphanumeric);
    if letter == '_' && word(text[..at].chars().next_back()) {
        return None;
    }
    let body = &rest[width..];
    if body.starts_with(char::is_whitespace) || body.is_empty() {
        return None;
    }
    let mut from = 0;
    while let Some(next) = body[from..].chars().next() {
        if from > MAX_EMPHASIS {
            return None;
        }
        let here = &body[from..];
        if next == '\\' {
            from += 1 + here[1..].chars().next().map_or(0, char::len_utf8);
        } else if next == '`' {
            let ticks = here.len() - here.trim_start_matches('`').len();
            from += ticks + code_end(&here[ticks..], ticks).map_or(0, |end| end + ticks);
        } else if next == letter {
            let run = here.len() - here.trim_start_matches(letter).len();
            let spaced = body[..from].ends_with(char::is_whitespace);
            // A longer run closes what is nested first, so its end is ours.
            let fits = if width == 1 {
                run == 1 || run == 3
            } else {
                run >= 2
            };
            let end = from + run - width.min(run);
            let after = body[end + width.min(run)..].chars().next();
            if fits && !spaced && end > 0 && !(letter == '_' && word(after)) {
                return Some((&body[..end], width * 2 + end, inner_marks));
            }
            from += run;
        } else {
            from += next.len_utf8();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(content: Value) -> Value {
        json!({"type": "doc", "version": 1, "content": content})
    }

    fn text(text: &str) -> Value {
        json!({"type": "text", "text": text})
    }

    fn marked(text: &str, marks: &[&str]) -> Value {
        let marks: Vec<Value> = marks.iter().map(|mark| json!({"type": mark})).collect();
        json!({"type": "text", "text": text, "marks": marks})
    }

    fn para(content: Value) -> Value {
        json!({"type": "paragraph", "content": content})
    }

    #[test]
    fn markdown_becomes_a_jira_document() {
        let adf = to_adf(
            "## Steps\n\nOpen **the** `list`\nthen *wait*.\n\n- one\n  - two\n- three\n\n```rust\nlet a = 1;\n```\n\nSee [docs](https://example.test/a_b).",
        );
        assert_eq!(
            adf,
            doc(json!([
                {"type": "heading", "attrs": {"level": 2}, "content": [text("Steps")]},
                para(json!([
                    text("Open "), marked("the", &["strong"]), text(" "),
                    marked("list", &["code"]), {"type": "hardBreak"}, text("then "),
                    marked("wait", &["em"]), text(".")
                ])),
                {"type": "bulletList", "content": [
                    {"type": "listItem", "content": [
                        para(json!([text("one")])),
                        {"type": "bulletList", "content": [
                            {"type": "listItem", "content": [para(json!([text("two")]))]}
                        ]}
                    ]},
                    {"type": "listItem", "content": [para(json!([text("three")]))]}
                ]},
                {"type": "codeBlock", "attrs": {"language": "rust"}, "content": [text("let a = 1;")]},
                para(json!([
                    text("See "),
                    {"type": "text", "text": "docs", "marks": [
                        {"type": "link", "attrs": {"href": "https://example.test/a_b"}}
                    ]},
                    text(".")
                ]))
            ]))
        );
    }

    #[test]
    fn a_plain_document_survives_an_edit() {
        let document = doc(json!([
            para(json!([
                text("Keep "), marked("bold ", &["strong"]), marked("both", &["strong", "em"]),
                text(" and snake_case, 2 * 3 * 4, [x], a_ and https://example.test/x_y_z.")
            ])),
            para(json!([])),
            para(json!([text("- not a list"), {"type": "hardBreak"}, text("1. nor this")])),
            {"type": "orderedList", "attrs": {"order": 3}, "content": [
                {"type": "listItem", "content": [
                    para(json!([text("three")])),
                    {"type": "codeBlock", "content": [text("a\n\n  ``` b")]}
                ]},
                {"type": "listItem", "content": [para(json!([text("four")]))]}
            ]},
            {"type": "blockquote", "content": [para(json!([text("# said")]))]},
            {"type": "rule"}
        ]));
        let (markdown, editable) = read(&document);
        assert!(editable, "{markdown}");
        assert!(markdown.contains("snake_case"), "{markdown}");
        // Writing it back says the same thing again.
        assert_eq!(read(&to_adf(&markdown)), (markdown, true));
    }

    #[test]
    fn what_markdown_cannot_hold_is_readable_but_not_editable() {
        for (node, shown) in [
            (
                para(json!([{"type": "mention", "attrs": {"id": "1", "text": "@Bo"}}])),
                "@Bo",
            ),
            (
                json!({"type": "panel", "attrs": {"panelType": "info"}, "content": [para(json!([text("Note")]))]}),
                "Note",
            ),
            (
                json!({"type": "table", "content": [{"type": "tableRow", "content": [
                    {"type": "tableCell", "content": [para(json!([text("a")]))]},
                    {"type": "tableCell", "content": [para(json!([text("b")]))]}
                ]}]}),
                "a | b",
            ),
            (
                json!({"type": "mediaSingle", "content": [{"type": "media", "attrs": {"alt": "shot.png"}}]}),
                "shot.png",
            ),
            (
                json!({"type": "somethingNew", "content": [para(json!([text("inner")]))]}),
                "inner",
            ),
            (
                para(
                    json!([{"type": "text", "text": "red", "marks": [{"type": "textColor", "attrs": {"color": "#f00"}}]}]),
                ),
                "red",
            ),
        ] {
            let (markdown, editable) = read(&doc(json!([node])));
            assert!(markdown.contains(shown), "{shown}: {markdown}");
            assert!(!editable, "{markdown}");
        }
        assert_eq!(read(&Value::Null), (String::new(), true));
    }

    #[test]
    fn unfinished_markdown_keeps_every_character() {
        for source in [
            "a ** b",
            "**open",
            "`tick",
            "[label](javascript:alert)",
            "[no",
            "2 ~ 3",
            "<b>x</b>",
            "_a",
            "***",
            "é*",
            "\\",
            "*****x",
        ] {
            let blocks = parse(source);
            if blocks == [Block::Rule] {
                continue;
            }
            let [Block::Paragraph(line)] = blocks.as_slice() else {
                panic!("{source}: {blocks:?}");
            };
            assert_eq!(raw(line), source);
        }
        // Nesting is bounded, so a long run of markers cannot recurse away.
        assert!(!parse(&"> ".repeat(5_000)).is_empty());
        assert!(!parse(&"- ".repeat(5_000)).is_empty());
        assert!(!parse(&"[".repeat(2_000)).is_empty());
    }

    #[test]
    fn a_reply_becomes_wiki_markup_without_starting_any() {
        assert_eq!(
            to_wiki("Hi **Bo**,\nsee [docs](https://example.test/a|b)."),
            "Hi {*}Bo{*},\nsee [docs|https://example.test/a%7Cb]."
        );
        assert_eq!(
            to_wiki("- one\n  1. two\n\n`a{b}`"),
            "* one\n*# two\n\n{{a\\{b\\}}}"
        );
        assert_eq!(
            to_wiki("```sh\nls {x}\n```"),
            "{noformat}\nls {x}\n{noformat}"
        );
        assert_eq!(
            to_wiki("{color:red} and C:\\temp"),
            "\\{color:red\\} and C:&#92;temp"
        );
        assert_eq!(to_wiki("h1. no"), "h1\\. no");
        assert_eq!(
            to_wiki("A follow-up (see below) (x) -no- 2 * 3"),
            "A follow-up (see below) \\(x) \\-no- 2 * 3"
        );
    }
}
