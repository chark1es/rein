//! OpenCode's forms: the questions its `question` tool asks (ADR-252).
//!
//! OpenCode publishes `form.created` with `{form: {id, sessionID, title,
//! fields}}` and waits until someone replies to the form or cancels it. rein
//! shows the fields it can as the question card every harness uses, and maps
//! the card's opaque ids (`q1`, `q1.o1`) back to the field's key and the
//! option's value, which stay here: an id is never masked, but a label may be.
//!
//! Shapes and paths are those of `@opencode/protocol` and `@opencode/schema`
//! 2.2.6 (rein's minimum) through 2.6.7, which define them identically.

use std::sync::Arc;

use rein_protocol::{ApprovalOption, ApprovalQuestion, ApprovalQuestionOption};
use serde_json::{Map, Value, json};
use tokio::sync::Notify;

/// The owner OpenCode names for a form that belongs to no session (a question
/// from an MCP server). rein runs one server per thread, so it is the
/// thread's own.
pub(super) const GLOBAL_OWNER: &str = "global";
/// How every form id starts, which no permission request's does.
const ID_PREFIX: &str = "frm_";
/// What the agent reads when the person denies the question. With a message
/// the tool call fails and the agent carries on; a cancel without one ends
/// the whole step.
pub(super) const DISMISSED: &str = "The user dismissed this question. Continue without an answer.";

/// Whether an approval id is a form's.
pub(super) fn is_form_id(approval_id: &str) -> bool {
    approval_id.starts_with(ID_PREFIX)
}

/// A form shown as a card and not settled yet.
#[derive(Clone, Debug)]
pub(super) struct Form {
    /// The owner OpenCode files the form under: a session id or
    /// [`GLOBAL_OWNER`].
    pub(super) session: String,
    fields: Vec<Field>,
}

/// A form rein cannot show, to be cancelled with `message`.
#[derive(Clone, Debug)]
pub(super) struct DeclinedForm {
    pub(super) session: String,
    pub(super) id: String,
    /// What about it rein cannot show.
    pub(super) reason: String,
    /// Told to the agent.
    pub(super) message: String,
    /// Told when OpenCode names the form again, or says how it ended.
    pub(super) news: Arc<Notify>,
}

/// What is known of a form rein is cancelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Declining {
    /// OpenCode still waits for it, as far as rein knows.
    Open,
    /// OpenCode no longer has it open, as after a cancel.
    Closed,
    /// It went some other way: it was answered elsewhere, or its turn ended.
    Gone,
}

#[derive(Clone, Debug)]
struct Field {
    key: String,
    question: ApprovalQuestion,
    /// The options' values, in the order of the question's options.
    values: Vec<String>,
    /// Whether an answer outside the options is accepted.
    custom: bool,
    required: bool,
}

impl Form {
    /// Reads a form. `Err` says what about it rein cannot show.
    pub(super) fn parse(form: &Value) -> Result<Self, String> {
        let fields = form["fields"]
            .as_array()
            .filter(|fields| !fields.is_empty())
            .ok_or("a form without questions")?
            .iter()
            .enumerate()
            .map(|(index, field)| Field::parse(field, index, form["title"].as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            session: form["sessionID"].as_str().unwrap_or_default().to_owned(),
            fields,
        })
    }

    /// The questions as the card shows them.
    pub(super) fn questions(&self) -> Vec<ApprovalQuestion> {
        self.fields
            .iter()
            .map(|field| field.question.clone())
            .collect()
    }

    /// The card's text: each question on its own line, after its header.
    pub(super) fn prompt(&self) -> String {
        self.fields
            .iter()
            .map(|field| match &field.question.header {
                Some(header) => format!("{header}: {}", field.question.question),
                None => field.question.question.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The card's buttons: the suggestions of a form's only question.
    pub(super) fn buttons(&self) -> Vec<ApprovalOption> {
        match self.fields.as_slice() {
            [only] if !only.question.multi_select => only
                .question
                .options
                .iter()
                .map(|option| ApprovalOption {
                    id: option.id.clone().unwrap_or_default(),
                    label: option.label.clone(),
                    decision: None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The `answer` record OpenCode takes, from the card's answer: a JSON
    /// object from each question's id to its answer (an array for a multiple
    /// choice), or plain text that answers every question. `Err` says what is
    /// missing or not accepted, so nothing OpenCode would refuse is sent.
    pub(super) fn answer(&self, given: Option<&str>) -> Result<Value, String> {
        let given = given.unwrap_or_default();
        let object = match serde_json::from_str::<Value>(given) {
            Ok(Value::Object(object)) => Some(object),
            _ => None,
        };
        let mut answer = Map::new();
        for field in &self.fields {
            let parts: Vec<&str> = match &object {
                Some(object) => match object.get(&field.question.id) {
                    Some(Value::String(text)) => vec![text.as_str()],
                    Some(Value::Array(parts)) => parts.iter().filter_map(Value::as_str).collect(),
                    _ => Vec::new(),
                },
                None => vec![given],
            };
            let picked = parts
                .into_iter()
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| field.value(part))
                .collect::<Result<Vec<_>, _>>()?;
            if picked.is_empty() {
                if field.required {
                    return Err(format!("question {} needs an answer", field.number()));
                }
                continue;
            }
            let value = if field.question.multi_select {
                json!(picked)
            } else {
                json!(picked.join(", "))
            };
            answer.insert(field.key.clone(), value);
        }
        Ok(Value::Object(answer))
    }
}

impl Field {
    fn parse(field: &Value, index: usize, form_title: Option<&str>) -> Result<Self, String> {
        let text = |key: &str| {
            field[key]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let multi_select = match field["type"].as_str().unwrap_or_default() {
            "string" => false,
            "multiselect" => true,
            "external" => return Err("a link to open".into()),
            "boolean" => return Err("a yes/no value".into()),
            "number" | "integer" => return Err("a number".into()),
            _ => return Err("a kind of answer rein does not know".into()),
        };
        if field["hidden"] == true {
            return Err("a hidden field".into());
        }
        if field["when"]
            .as_array()
            .is_some_and(|when| !when.is_empty())
        {
            return Err("a question that depends on another".into());
        }
        let key = field["key"].as_str().ok_or("a question without a key")?;
        let id = format!("q{}", index + 1);
        let title = text("title");
        let (header, question) = match (title, text("description")) {
            (title, Some(description)) => (title, description),
            (Some(title), None) => (None, title),
            (None, None) => (
                None,
                form_title
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .unwrap_or("OpenCode has a question")
                    .to_owned(),
            ),
        };
        let mut options = Vec::new();
        let mut values = Vec::new();
        for option in field["options"].as_array().into_iter().flatten() {
            let Some(value) = option["value"].as_str() else {
                continue;
            };
            let label = option["label"]
                .as_str()
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or(value);
            options.push(ApprovalQuestionOption {
                id: Some(format!("{id}.o{}", options.len() + 1)),
                label: label.to_owned(),
                description: option["description"]
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned),
            });
            values.push(value.to_owned());
        }
        Ok(Self {
            key: key.to_owned(),
            custom: field["custom"] == true || options.is_empty(),
            required: field["required"] == true
                || field["minItems"].as_u64().is_some_and(|least| least > 0),
            question: ApprovalQuestion {
                id,
                header,
                question,
                options,
                multi_select,
            },
            values,
        })
    }

    /// The question's place on the card, for an error: its text may hold a
    /// value the card masks.
    fn number(&self) -> &str {
        self.question.id.trim_start_matches('q')
    }

    /// The value one part of the card's answer stands for: a suggestion named
    /// by its id, or by its label (an older card), else the person's own words.
    fn value(&self, part: &str) -> Result<String, String> {
        let options = &self.question.options;
        let picked = options
            .iter()
            .position(|option| option.id.as_deref() == Some(part))
            .or_else(|| options.iter().position(|option| option.label == part));
        match picked.and_then(|index| self.values.get(index)) {
            Some(value) => Ok(value.clone()),
            None if self.custom => Ok(part.to_owned()),
            None => Err(format!(
                "question {} only takes one of its suggestions",
                self.number()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What OpenCode's `question` tool builds: `custom` fields keyed `q0`,
    /// `q1`, with the option's label as its value.
    fn form() -> Value {
        json!({
            "id": "frm_1", "sessionID": "ses_1", "title": "Questions",
            "metadata": { "kind": "question" },
            "fields": [
                { "key": "q0", "type": "string", "title": "Color", "description": "Which color?",
                  "custom": true, "options": [
                    { "value": "red-1", "label": "Red", "description": "Warm" },
                    { "value": "blue-2", "label": "Blue" } ] },
                { "key": "q1", "type": "multiselect", "title": "Files", "description": "Which files?",
                  "custom": true, "options": [
                    { "value": "a.txt", "label": "a" }, { "value": "b.txt", "label": "b" } ] },
            ],
        })
    }

    #[test]
    fn fields_become_questions_with_opaque_ids() {
        let form = Form::parse(&form()).expect("a form rein can show");
        assert_eq!(form.session, "ses_1");
        assert_eq!(form.prompt(), "Color: Which color?\nFiles: Which files?");
        assert!(form.buttons().is_empty(), "two questions have no buttons");
        let questions = form.questions();
        assert_eq!(questions[0].id, "q1");
        assert_eq!(questions[0].header.as_deref(), Some("Color"));
        assert_eq!(questions[0].options[1].id.as_deref(), Some("q1.o2"));
        assert_eq!(questions[0].options[0].label, "Red");
        assert_eq!(questions[0].options[0].description.as_deref(), Some("Warm"));
        assert!(!questions[0].multi_select);
        assert!(questions[1].multi_select);
    }

    #[test]
    fn answers_go_back_under_the_field_key_with_the_option_value() {
        let form = Form::parse(&form()).unwrap();
        let answer = |given: &str| form.answer(Some(given)).expect("an answer");
        assert_eq!(
            answer(r#"{"q1":"q1.o2","q2":["q2.o1","c.txt"]}"#),
            json!({ "q0": "blue-2", "q1": ["a.txt", "c.txt"] })
        );
        // An older card's label, and an unanswered question left out.
        assert_eq!(answer(r#"{"q1":"Red"}"#), json!({ "q0": "red-1" }));
        // Plain text answers every question.
        assert_eq!(answer("later"), json!({ "q0": "later", "q1": ["later"] }));
        assert_eq!(form.answer(None), Ok(json!({})));
    }

    #[test]
    fn one_question_is_answered_by_its_button() {
        let mut one = form();
        one["fields"].as_array_mut().unwrap().truncate(1);
        let form = Form::parse(&one).unwrap();
        let buttons = form.buttons();
        assert_eq!(buttons[1].id, "q1.o2");
        assert_eq!(buttons[1].label, "Blue");
        assert_eq!(form.answer(Some("q1.o2")), Ok(json!({ "q0": "blue-2" })));
    }

    /// OpenCode would refuse these, so they are not sent.
    #[test]
    fn a_closed_choice_and_a_required_field_are_checked_first() {
        let mut strict = form();
        strict["fields"][0]["custom"] = json!(false);
        strict["fields"][1]["minItems"] = json!(1);
        let form = Form::parse(&strict).unwrap();
        assert!(form.answer(Some(r#"{"q1":"green","q2":["a"]}"#)).is_err());
        assert!(form.answer(Some(r#"{"q1":"Red"}"#)).is_err());
        assert_eq!(
            form.answer(Some(r#"{"q1":"Red","q2":["b"]}"#)),
            Ok(json!({ "q0": "red-1", "q1": ["b.txt"] }))
        );
    }

    #[test]
    fn a_form_rein_cannot_show_says_why() {
        for field in [
            json!({ "key": "a", "type": "external", "url": "https://example.com" }),
            json!({ "key": "a", "type": "number" }),
            json!({ "key": "a", "type": "integer" }),
            json!({ "key": "a", "type": "boolean" }),
            json!({ "key": "a", "type": "string", "hidden": true }),
            json!({ "key": "a", "type": "string", "when": [{ "key": "b", "op": "eq", "value": "x" }] }),
            json!({ "key": "a", "type": "later" }),
        ] {
            let form = json!({ "id": "frm_1", "sessionID": "s", "title": "t", "fields": [field] });
            assert!(Form::parse(&form).is_err(), "{form}");
        }
        assert!(Form::parse(&json!({ "id": "frm_1", "fields": [] })).is_err());
    }

    #[test]
    fn a_field_with_only_a_title_asks_with_it() {
        let form = Form::parse(&json!({
            "id": "frm_1", "sessionID": "s", "title": "Setup",
            "fields": [{ "key": "name", "type": "string", "title": "Your name" }],
        }))
        .unwrap();
        assert_eq!(form.prompt(), "Your name");
        assert_eq!(form.answer(Some("Ada")), Ok(json!({ "name": "Ada" })));
    }
}
