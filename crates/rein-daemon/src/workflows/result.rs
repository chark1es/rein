//! What an `agent` step's `result` declares, and checking an answer against it.
//!
//! The declaration is a JSON Schema written as a TOML table, limited to the
//! keywords in [`KEYWORDS`]. Any other keyword is an error in the file: one
//! that is silently not checked would let an answer through that the author
//! believes was refused.

use rein_protocol::{WorkflowSignalField, WorkflowSignalFieldKind};
use serde_json::{Map, Value};

/// Largest declaration, as JSON.
const MAX_SCHEMA_BYTES: usize = 32 * 1024;
/// How deep a declaration may nest.
const MAX_DEPTH: usize = 10;
/// Most problems one correction names.
const MAX_PROBLEMS: usize = 10;
/// Most places in one answer that are tried as the JSON object.
const MAX_CANDIDATES: usize = 20;

const KEYWORDS: &[&str] = &[
    "type",
    "title",
    "description",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
];

const TYPES: &[&str] = &[
    "object", "array", "string", "number", "integer", "boolean", "null",
];

/// Which type a keyword needs, for the ones that only fit some.
const KEYWORD_TYPES: &[(&str, &[&str])] = &[
    ("properties", &["object"]),
    ("required", &["object"]),
    ("additionalProperties", &["object"]),
    ("items", &["array"]),
    ("minItems", &["array"]),
    ("maxItems", &["array"]),
    ("minLength", &["string"]),
    ("maxLength", &["string"]),
    ("minimum", &["number", "integer"]),
    ("maximum", &["number", "integer"]),
];

/// A checked declaration.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultSchema {
    schema: Value,
}

impl ResultSchema {
    /// Checks a file's `result` table.
    pub fn parse(raw: &toml::Value) -> Result<Self, String> {
        let schema = serde_json::to_value(raw).map_err(|error| error.to_string())?;
        if schema.to_string().len() > MAX_SCHEMA_BYTES {
            return Err(format!(
                "the schema is larger than {} KiB.",
                MAX_SCHEMA_BYTES / 1024
            ));
        }
        check(&schema, "result", 0)?;
        if schema.get("type") != Some(&Value::from("object")) {
            return Err("the result itself must have `type = \"object\"`.".into());
        }
        Ok(Self { schema })
    }

    /// The result's own properties, which `{{steps.<id>.payload.…}}` can read.
    pub fn fields(&self) -> Vec<WorkflowSignalField> {
        let required = names(&self.schema, "required");
        self.schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(Map::keys)
            .map(|name| WorkflowSignalField {
                name: name.clone(),
                kind: WorkflowSignalFieldKind::Json,
                required: required.contains(&name.as_str()),
            })
            .collect()
    }

    fn text(&self) -> String {
        serde_json::to_string_pretty(&self.schema).unwrap_or_default()
    }

    /// What the step's prompt ends with.
    pub fn instructions(&self) -> String {
        format!(
            "When you are done, end your last message with your result: one JSON object, in a \
             ```json code block, that fits this JSON Schema. The workflow reads only that object.\n\n\
             ```json\n{}\n```",
            self.text()
        )
    }

    /// The message that asks for a result that fits.
    pub fn correction(&self, problem: &str) -> String {
        format!(
            "rein checked your result, and the workflow cannot use it:\n\n{problem}\n\n\
             Do not repeat work that is already done. Reply with the corrected result only: one \
             JSON object, in a ```json code block, that fits this JSON Schema.\n\n\
             ```json\n{}\n```",
            self.text()
        )
    }

    /// The result in an answer, as compact JSON, or why there is none that
    /// fits.
    pub fn read(&self, answer: &str) -> Result<String, String> {
        let mut first_problem = None;
        for value in candidates(answer) {
            let mut problems = Vec::new();
            validate(&self.schema, &value, "", &mut problems);
            if problems.is_empty() {
                let text = value.to_string();
                // Stored output keeps only its end, which would cut the JSON.
                if text.len() > super::shell::OUTPUT_TAIL_BYTES {
                    return Err(format!(
                        "- The result is larger than {} KiB.",
                        super::shell::OUTPUT_TAIL_BYTES / 1024
                    ));
                }
                return Ok(text);
            }
            first_problem.get_or_insert_with(|| {
                problems
                    .iter()
                    .map(|problem| format!("- {problem}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        Err(first_problem.unwrap_or_else(|| "- The answer has no JSON object in it.".to_owned()))
    }
}

/// Checks one level of a declaration and everything below it.
fn check(schema: &Value, path: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("`{path}` nests more than {MAX_DEPTH} deep."));
    }
    let Some(object) = schema.as_object() else {
        return Err(format!("`{path}` must be a table."));
    };
    if let Some(unknown) = object.keys().find(|key| !KEYWORDS.contains(&key.as_str())) {
        return Err(format!(
            "`{path}.{unknown}` is not supported. Use {}.",
            KEYWORDS.join(", ")
        ));
    }
    let types = types_of(schema, path)?;
    if types.is_empty() && !object.contains_key("enum") && !object.contains_key("const") {
        return Err(format!("`{path}` needs a `type`."));
    }
    for (keyword, fits) in KEYWORD_TYPES {
        if object.contains_key(*keyword) && !types.iter().any(|kind| fits.contains(kind)) {
            return Err(format!(
                "`{path}.{keyword}` needs `type = \"{}\"`.",
                fits[0]
            ));
        }
    }
    for keyword in ["title", "description"] {
        if object.get(keyword).is_some_and(|text| !text.is_string()) {
            return Err(format!("`{path}.{keyword}` must be text."));
        }
    }
    for keyword in ["minItems", "maxItems", "minLength", "maxLength"] {
        if object.get(keyword).is_some_and(|count| !count.is_u64()) {
            return Err(format!("`{path}.{keyword}` must be a whole number from 0."));
        }
    }
    for keyword in ["minimum", "maximum"] {
        if object.get(keyword).is_some_and(|limit| !limit.is_number()) {
            return Err(format!("`{path}.{keyword}` must be a number."));
        }
    }
    if object
        .get("additionalProperties")
        .is_some_and(|more| !more.is_boolean())
    {
        return Err(format!(
            "`{path}.additionalProperties` must be true or false."
        ));
    }
    if object
        .get("enum")
        .is_some_and(|values| values.as_array().is_none_or(Vec::is_empty))
    {
        return Err(format!("`{path}.enum` must list at least one value."));
    }
    let properties = match object.get("properties") {
        None => None,
        Some(properties) => Some(
            properties
                .as_object()
                .ok_or_else(|| format!("`{path}.properties` must be a table."))?,
        ),
    };
    if let Some(required) = object.get("required") {
        let listed = required
            .as_array()
            .filter(|names| names.iter().all(Value::is_string))
            .ok_or_else(|| format!("`{path}.required` must be a list of names."))?;
        if let Some(missing) = listed
            .iter()
            .filter_map(Value::as_str)
            .find(|name| !properties.is_some_and(|known| known.contains_key(*name)))
        {
            return Err(format!(
                "`{path}.required` names `{missing}`, which is not in `properties`."
            ));
        }
    }
    for (name, property) in properties.into_iter().flatten() {
        check(property, &format!("{path}.properties.{name}"), depth + 1)?;
    }
    if let Some(items) = object.get("items") {
        check(items, &format!("{path}.items"), depth + 1)?;
    }
    Ok(())
}

/// The types a level allows; empty when it names none.
fn types_of<'a>(schema: &'a Value, path: &str) -> Result<Vec<&'a str>, String> {
    let named: Vec<&str> = match schema.get("type") {
        None => return Ok(Vec::new()),
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) if kinds.iter().all(Value::is_string) => {
            kinds.iter().filter_map(Value::as_str).collect()
        }
        Some(_) => Vec::new(),
    };
    if named.is_empty() || named.iter().any(|kind| !TYPES.contains(kind)) {
        return Err(format!("`{path}.type` must be {}.", TYPES.join(", ")));
    }
    Ok(named)
}

fn names<'a>(schema: &'a Value, keyword: &str) -> Vec<&'a str> {
    schema
        .get(keyword)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn is_whole(value: &Value) -> bool {
    value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|number| number.fract() == 0.0)
}

fn is_type(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => is_whole(value),
        "boolean" => value.is_boolean(),
        _ => value.is_null(),
    }
}

/// Collects what is wrong with `value`, at most [`MAX_PROBLEMS`] of it.
fn validate(schema: &Value, value: &Value, path: &str, problems: &mut Vec<String>) {
    if problems.len() >= MAX_PROBLEMS {
        return;
    }
    let at = if path.is_empty() {
        "The result".to_owned()
    } else {
        format!("`{path}`")
    };
    let types = types_of(schema, "").unwrap_or_default();
    if !types.is_empty() && !types.iter().any(|kind| is_type(value, kind)) {
        problems.push(format!("{at} must be of type {}.", types.join(" or ")));
        return;
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && !values.contains(value)
    {
        let listed: Vec<String> = values.iter().map(Value::to_string).collect();
        problems.push(format!("{at} must be one of {}.", listed.join(", ")));
    }
    if let Some(wanted) = schema.get("const")
        && wanted != value
    {
        problems.push(format!("{at} must be {wanted}."));
    }
    let count = |keyword: &str| schema.get(keyword).and_then(Value::as_u64);
    let mut within = |length: usize, least: &str, most: &str, unit: &str| {
        let length = u64::try_from(length).unwrap_or(u64::MAX);
        if let Some(least) = count(least).filter(|least| length < *least) {
            problems.push(format!("{at} needs at least {least} {unit}."));
        }
        if let Some(most) = count(most).filter(|most| length > *most) {
            problems.push(format!("{at} may have at most {most} {unit}."));
        }
    };
    match value {
        Value::String(text) => within(text.chars().count(), "minLength", "maxLength", "characters"),
        Value::Array(items) => within(items.len(), "minItems", "maxItems", "items"),
        Value::Number(number) => {
            let limit = |keyword: &str| schema.get(keyword).and_then(Value::as_f64);
            let number = number.as_f64().unwrap_or(f64::NAN);
            if let Some(least) = limit("minimum").filter(|least| number < *least) {
                problems.push(format!("{at} must be at least {least}."));
            }
            if let Some(most) = limit("maximum").filter(|most| number > *most) {
                problems.push(format!("{at} must be at most {most}."));
            }
        }
        _ => {}
    }
    if let (Value::Array(items), Some(wanted)) = (value, schema.get("items")) {
        for (index, item) in items.iter().enumerate() {
            validate(wanted, item, &format!("{path}[{index}]"), problems);
        }
    }
    let Value::Object(object) = value else {
        return;
    };
    let below = |name: &str| {
        // A name the agent made up is cut before it is repeated to it.
        let name: String = name.chars().take(80).collect();
        if path.is_empty() {
            name
        } else {
            format!("{path}.{name}")
        }
    };
    for name in names(schema, "required") {
        if !object.contains_key(name) && problems.len() < MAX_PROBLEMS {
            problems.push(format!("`{}` is required.", below(name)));
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (name, value) in object {
        match properties.and_then(|known| known.get(name)) {
            Some(wanted) => validate(wanted, value, &below(name), problems),
            None if closed && problems.len() < MAX_PROBLEMS => {
                problems.push(format!("`{}` is not in the schema.", below(name)));
            }
            None => {}
        }
    }
}

/// The JSON objects an answer may mean, the likeliest first: the whole answer,
/// its code blocks from the last one back, then objects that start a line,
/// also from the last one back.
fn candidates(answer: &str) -> Vec<Value> {
    fn object(text: &str) -> Option<Value> {
        // Reads the first value, so text after an object does not matter.
        serde_json::Deserializer::from_str(text)
            .into_iter::<Value>()
            .next()?
            .ok()
            .filter(Value::is_object)
    }

    if let Ok(whole @ Value::Object(_)) = serde_json::from_str(answer.trim()) {
        return vec![whole];
    }
    let mut blocks: Vec<&str> = Vec::new();
    let mut starts: Vec<usize> = Vec::new();
    let mut open: Option<usize> = None;
    let mut at = 0;
    for line in answer.split_inclusive('\n') {
        let next = at + line.len();
        if line.trim_start().starts_with("```") {
            match open.take() {
                Some(start) => blocks.push(&answer[start..at]),
                None => open = Some(next),
            }
        } else if line.starts_with('{') {
            starts.push(at);
        }
        at = next;
    }
    let blocks = blocks.into_iter().rev().filter(|block| {
        let block = block.trim_start();
        block.starts_with('{')
    });
    let lines = starts.into_iter().rev().map(|start| &answer[start..]);
    blocks
        .chain(lines)
        .take(MAX_CANDIDATES)
        .filter_map(object)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(source: &str) -> Result<ResultSchema, String> {
        ResultSchema::parse(&toml::from_str::<toml::Value>(source).expect("toml"))
    }

    fn review() -> ResultSchema {
        schema(
            r#"
type = "object"
required = ["verdict", "issues"]
additionalProperties = false
[properties.verdict]
enum = ["ship", "hold"]
[properties.score]
type = "integer"
minimum = 0
maximum = 10
[properties.issues]
type = "array"
maxItems = 2
[properties.issues.items]
type = "object"
required = ["file"]
[properties.issues.items.properties.file]
type = "string"
minLength = 1
[properties.note]
type = ["string", "null"]
"#,
        )
        .expect("a schema")
    }

    #[test]
    fn an_answer_that_fits_is_read_wherever_the_object_is() {
        let wanted = r#"{"issues":[],"verdict":"ship"}"#;
        for answer in [
            r#"{"verdict":"ship","issues":[]}"#.to_owned(),
            "All good.\n\n```json\n{\"verdict\": \"ship\", \"issues\": []}\n```\n".to_owned(),
            "Done.\n{\n  \"verdict\": \"ship\",\n  \"issues\": []\n}\nThat is all.".to_owned(),
            // An earlier draft does not win over the last block.
            "```json\n{\"verdict\": \"hold\", \"issues\": []}\n```\nOn reflection:\n```json\n{\"verdict\": \"ship\", \"issues\": []}\n```"
                .to_owned(),
        ] {
            let read = review().read(&answer).expect(&answer);
            assert_eq!(
                serde_json::from_str::<Value>(&read).unwrap(),
                serde_json::from_str::<Value>(wanted).unwrap(),
                "{answer}"
            );
        }
        review()
            .read(r#"{"verdict":"hold","issues":[{"file":"a"}],"note":null,"score":10}"#)
            .expect("a nullable field and a limit");
    }

    #[test]
    fn what_is_wrong_is_named_by_its_path() {
        let problem = |answer: &str| review().read(answer).unwrap_err();
        assert!(problem("no json here").contains("no JSON object"));
        assert!(problem(r#"["ship"]"#).contains("no JSON object"));
        let several =
            problem(r#"{"verdict":"maybe","score":11,"issues":[{"file":""},{}],"extra":1}"#);
        for part in [
            "`verdict` must be one of \"ship\", \"hold\".",
            "`score` must be at most 10.",
            "`issues[0].file` needs at least 1 characters.",
            "`issues[1].file` is required.",
            "`extra` is not in the schema.",
        ] {
            assert!(several.contains(part), "{part}: {several}");
        }
        assert!(problem(r#"{"issues":[{},{},{}]}"#).contains("at most 2 items"));
        assert!(problem(r#"{"verdict":"ship","issues":[],"score":1.5}"#).contains("integer"));
        assert!(problem(r#"{"verdict":"ship","issues":[],"note":3}"#).contains("string or null"));
    }

    #[test]
    fn a_problem_list_is_bounded() {
        let many: Vec<String> = (0..50).map(|n| format!("\"x{n}\":1")).collect();
        let problem = review()
            .read(&format!("{{{}}}", many.join(",")))
            .unwrap_err();
        assert_eq!(problem.lines().count(), MAX_PROBLEMS);
    }

    #[test]
    fn a_declaration_that_would_not_be_checked_is_refused() {
        for (source, expected) in [
            ("type = \"object\"\nminProperties = 1", "not supported"),
            ("type = \"array\"", "must have `type = \"object\"`"),
            ("type = \"thing\"", "`result.type`"),
            (
                "type = \"object\"\nrequired = [\"a\"]",
                "not in `properties`",
            ),
            (
                "type = \"object\"\n[properties.a]\ndescription = \"x\"",
                "needs a `type`",
            ),
            (
                "type = \"object\"\n[properties.a]\ntype = \"string\"\nminimum = 1",
                "needs `type = \"number\"`",
            ),
            (
                "type = \"object\"\n[properties.a]\nenum = []",
                "at least one value",
            ),
        ] {
            let error = schema(source).unwrap_err();
            assert!(error.contains(expected), "{source}: {error}");
        }
    }

    #[test]
    fn the_properties_can_be_read_by_later_steps() {
        let fields: Vec<(String, bool)> = review()
            .fields()
            .into_iter()
            .map(|field| (field.name, field.required))
            .collect();
        assert!(fields.contains(&("verdict".into(), true)));
        assert!(fields.contains(&("score".into(), false)));
    }

    #[test]
    fn both_messages_carry_the_schema() {
        assert!(review().instructions().contains("\"verdict\""));
        let correction = review().correction("- `verdict` is required.");
        assert!(correction.contains("`verdict` is required."));
        assert!(correction.contains("\"additionalProperties\": false"));
    }
}
