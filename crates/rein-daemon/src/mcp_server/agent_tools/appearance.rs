//! Tools over how the rein app itself looks: its theme and what its sidebar
//! shows.
//!
//! Both are kept by each app on its own device, so a call goes to one
//! connected app through [`AppAppearanceService`], and the app reads or saves
//! them with the same code as its Settings pages.
//!
//! An agent chooses among fixed options and plain `#rrggbb` colours. Nothing
//! here takes a style sheet, an address or code, and the person's custom CSS
//! is neither shown nor changed. Colours and names are checked here and again
//! by the app before they reach a page.

use std::sync::Arc;

use rein_mcp::provider::ToolError;
use rein_mcp::session::McpScope;
use rein_mcp::types::{CallToolResult, ToolAnnotations, ToolDefinition};
use rein_protocol::app_appearance::is_hex_color;
use rein_protocol::{
    AppAppearanceChange, AppAppearanceOp, AppAppearanceResult, AppAppearanceView, AppColorScheme,
    AppCustomTheme, AppSidebarChange, AppTheme, AppThemeColors, AppThemeMode, MAX_APP_THEME_NAME,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{AgentToolsProvider, read_tool, structured, write_tool};
use crate::app_appearance::{AppAppearanceService, AppRef, CallError};

const READ: &str = "appearance_read";
const UPDATE: &str = "appearance_update";

/// Most characters of an app's own words an agent sees.
const MAX_WORDS: usize = 300;

/// The tools this module answers.
pub(super) const NAMES: &[&str] = &[READ, UPDATE];

/// The tools' schemas.
pub(super) fn definitions() -> Vec<ToolDefinition> {
    let app = json!({
        "type": "string",
        "minLength": 1,
        "description": "From `apps` in appearance_read. Leave out for the app the person used last."
    });
    let colour =
        |what: &str| json!({"type": "string", "pattern": "^#[0-9a-fA-F]{6}$", "description": what});
    let mode = json!({
        "type": "object",
        "properties": {
            "bg": colour("The page."),
            "side": colour("The sidebar."),
            "fg": colour("Text."),
            "accent": colour("Buttons, links and what needs the person.")
        },
        "required": ["bg", "side", "fg", "accent"],
        "additionalProperties": false
    });
    let shown = |what: &str| json!({"type": "boolean", "description": what});
    let mut update = write_tool(
        UPDATE,
        "Change how the rein app looks, only as the person asked. Pass just the parts to change; the rest stay. It applies at once and is saved on that app's device, and the person gets an Undo. `custom_theme` replaces their own theme and chooses it: rein works out every other colour from its four per mode and keeps text readable. `low_contrast` in the answer names a mode where some text still falls short: pick colours further apart. With `preview` nothing is saved or shown, so use it to check colours first. `previous` in the answer is how it looked before: keep it to put things back. Custom CSS cannot be set here.",
        json!({
            "type": "object",
            "properties": {
                "app": app.clone(),
                "scheme": {"type": "string", "enum": ["system", "light", "dark"], "description": "Which half of the theme shows."},
                "theme": {"type": "string", "enum": ["quiet", "paper", "contrast", "graphite", "custom"], "description": "quiet is the default. custom is the person's own theme, once there is one."},
                "custom_theme": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "maxLength": MAX_APP_THEME_NAME},
                        "light": mode.clone(),
                        "dark": mode
                    },
                    "required": ["name", "light", "dark"],
                    "additionalProperties": false
                },
                "titlebar_tint": {"type": "boolean", "description": "Give the title bar a trace of the open thread's computer colour."},
                "sidebar": {
                    "type": "object",
                    "description": "What the thread list shows. A row's title and status always show.",
                    "properties": {
                        "project": shown("Rows name their project."),
                        "branch": shown("Rows name their branch."),
                        "pull_request": shown("Rows show their pull request."),
                        "provider": shown("Rows show their provider."),
                        "working_section": shown("Fold working threads into a section of their own."),
                        "group_by_project": shown("Group active threads into a folder per project. The Working section is left out meanwhile.")
                    },
                    "minProperties": 1,
                    "additionalProperties": false
                },
                "preview": {"type": "boolean", "default": false}
            },
            "additionalProperties": false
        }),
    );
    update.annotations = Some(ToolAnnotations {
        read_only_hint: Some(false),
        destructive_hint: Some(false),
        idempotent_hint: Some(true),
        ..ToolAnnotations::default()
    });
    vec![
        read_tool(
            READ,
            "Read how the rein app looks: light or dark, its theme, the person's own theme colours, the title bar tint and what the sidebar's thread rows show. Each device keeps its own look, so `apps` lists the connected ones, the one used last first. Read before appearance_update.",
            json!({
                "type": "object",
                "properties": {"app": app},
                "additionalProperties": false
            }),
        ),
        update,
    ]
}

impl AgentToolsProvider {
    /// Adds the tools of this module, over the daemon's connected apps.
    pub(crate) fn with_appearance(mut self, apps: Arc<AppAppearanceService>) -> Self {
        self.appearance = Some(apps);
        self
    }

    /// Answers one tool of [`NAMES`]. The provider has already decided that
    /// this session may use them; the caller is checked again here.
    pub(super) async fn call_appearance(
        &self,
        scope: &McpScope,
        name: &str,
        args: &Value,
    ) -> Result<CallToolResult, ToolError> {
        let Some(apps) = &self.appearance else {
            return Err(ToolError::tool(
                "changing how rein looks is not available on this computer",
            ));
        };
        if !self.authorized_caller(scope, None).await {
            return Err(ToolError::tool(
                "Only a full-access thread the person started on this computer can use these tools",
            ));
        }
        run(apps, name, args, &|text| self.redactor.redact(text)).await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    app: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    app: Option<String>,
    scheme: Option<AppColorScheme>,
    theme: Option<AppTheme>,
    custom_theme: Option<ThemeArgs>,
    titlebar_tint: Option<bool>,
    sidebar: Option<AppSidebarChange>,
    #[serde(default)]
    preview: bool,
}

/// [`AppCustomTheme`] as an agent sends it. Unlike the protocol's type, it
/// refuses a field it does not know, so an agent that tries to pass CSS hears
/// so instead of seeing it ignored.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeArgs {
    name: String,
    light: ColorArgs,
    dark: ColorArgs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ColorArgs {
    bg: String,
    side: String,
    fg: String,
    accent: String,
}

fn parse<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    let args = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(args).map_err(|error| ToolError::invalid(error.to_string()))
}

impl ColorArgs {
    fn check(self, mode: &str) -> Result<AppThemeColors, ToolError> {
        let colour = |key: &str, value: String| {
            if is_hex_color(&value) {
                Ok(value.to_ascii_lowercase())
            } else {
                Err(ToolError::invalid(format!(
                    "`custom_theme.{mode}.{key}` must be a colour like #1f6fd1"
                )))
            }
        };
        Ok(AppThemeColors {
            bg: colour("bg", self.bg)?,
            side: colour("side", self.side)?,
            fg: colour("fg", self.fg)?,
            accent: colour("accent", self.accent)?,
        })
    }
}

impl ThemeArgs {
    fn check(self) -> Result<AppCustomTheme, ToolError> {
        let name = self.name.trim();
        if name.chars().count() > MAX_APP_THEME_NAME || name.chars().any(char::is_control) {
            return Err(ToolError::invalid(format!(
                "`custom_theme.name` is one line of at most {MAX_APP_THEME_NAME} characters"
            )));
        }
        Ok(AppCustomTheme {
            name: name.to_owned(),
            light: self.light.check("light")?,
            dark: self.dark.check("dark")?,
        })
    }
}

impl UpdateArgs {
    /// The app named, the change once it is checked, and whether it is only
    /// a preview.
    fn check(self) -> Result<(Option<String>, AppAppearanceChange, bool), ToolError> {
        if self.custom_theme.is_some() && self.theme.is_some_and(|theme| theme != AppTheme::Custom)
        {
            return Err(ToolError::invalid(
                "`custom_theme` chooses the person's own theme, so it cannot go with another `theme`",
            ));
        }
        if self
            .sidebar
            .is_some_and(|sidebar| sidebar == AppSidebarChange::default())
        {
            return Err(ToolError::invalid("`sidebar` names nothing to change"));
        }
        let change = AppAppearanceChange {
            scheme: self.scheme,
            theme: self.theme,
            custom_theme: self.custom_theme.map(ThemeArgs::check).transpose()?,
            titlebar_tint: self.titlebar_tint,
            sidebar: self.sidebar,
        };
        if change == AppAppearanceChange::default() {
            return Err(ToolError::invalid(
                "pass at least one of scheme, theme, custom_theme, titlebar_tint and sidebar",
            ));
        }
        Ok((self.app, change, self.preview))
    }
}

/// Runs one tool. `redact` masks known secrets in the words a device sent.
async fn run(
    apps: &AppAppearanceService,
    name: &str,
    args: &Value,
    redact: &(dyn Fn(&str) -> String + Sync),
) -> Result<CallToolResult, ToolError> {
    let (app, op) = match name {
        READ => (parse::<ReadArgs>(args)?.app, AppAppearanceOp::Read),
        UPDATE => {
            let (app, change, preview) = parse::<UpdateArgs>(args)?.check()?;
            let change = Box::new(change);
            (app, AppAppearanceOp::Update { change, preview })
        }
        other => return Err(ToolError::invalid(format!("unknown tool `{other}`"))),
    };
    let preview = matches!(op, AppAppearanceOp::Update { preview: true, .. });
    let (called, result) = apps
        .call(app.as_deref(), op)
        .await
        .map_err(|error: CallError| ToolError::tool(error.words()))?;
    let called = clean_app(called, redact);
    let (view, previous) = match result {
        AppAppearanceResult::Ok { view, previous } => (
            clean_view(*view, redact),
            previous.map(|view| clean_view(*view, redact)),
        ),
        AppAppearanceResult::Err { message } => {
            return Err(ToolError::tool(format!(
                "{} changed nothing: {}",
                label(&called),
                words(&message, MAX_WORDS, redact)
            )));
        }
    };
    let lead = match (name, preview) {
        (READ, _) => format!("{} looks like this.", label(&called)),
        (_, true) => format!(
            "{} would look like this. Nothing was changed.",
            label(&called)
        ),
        (_, false) => format!("Saved on {}. The person can undo it there.", label(&called)),
    };
    let text = format!("{lead} {}", describe(&view));
    let mut value = json!({"app": called, "appearance": view});
    if name == READ {
        let listed: Vec<AppRef> = apps
            .apps()
            .into_iter()
            .map(|app| clean_app(app, redact))
            .collect();
        value["apps"] = json!(listed);
    } else {
        value["preview"] = json!(preview);
        value["previous"] = json!(previous);
    }
    Ok(structured(text, value))
}

/// Words a device sent, masked before they are cut to one short line.
fn words(text: &str, max: usize, redact: &(dyn Fn(&str) -> String + Sync)) -> String {
    redact(text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect()
}

fn clean_app(mut app: AppRef, redact: &(dyn Fn(&str) -> String + Sync)) -> AppRef {
    app.name = words(&app.name, MAX_WORDS, redact);
    app.platform = words(&app.platform, MAX_WORDS, redact);
    app
}

/// Keeps a view to what it is for: a theme whose colours are not colours is
/// left out rather than passed to the agent.
fn clean_view(
    mut view: AppAppearanceView,
    redact: &(dyn Fn(&str) -> String + Sync),
) -> AppAppearanceView {
    view.custom_theme = view.custom_theme.filter(|theme| {
        [&theme.light, &theme.dark].into_iter().all(|mode| {
            [&mode.bg, &mode.side, &mode.fg, &mode.accent]
                .into_iter()
                .all(|colour| is_hex_color(colour))
        })
    });
    if let Some(theme) = &mut view.custom_theme {
        theme.name = words(&theme.name, MAX_APP_THEME_NAME, redact);
    }
    view.low_contrast.truncate(2);
    view
}

fn label(app: &AppRef) -> String {
    match (app.name.is_empty(), app.platform.is_empty()) {
        (false, false) => format!("rein on {} ({})", app.name, app.platform),
        (false, true) => format!("rein on {}", app.name),
        _ => "The rein app".to_owned(),
    }
}

/// One plain paragraph of what the structured answer says.
fn describe(view: &AppAppearanceView) -> String {
    let scheme = match view.scheme {
        AppColorScheme::System => "as the system is set",
        AppColorScheme::Light => "light",
        AppColorScheme::Dark => "dark",
    };
    let theme = match view.theme {
        AppTheme::Quiet => "Quiet",
        AppTheme::Paper => "Paper",
        AppTheme::Contrast => "High contrast",
        AppTheme::Graphite => "Graphite",
        AppTheme::Custom => "the person's own",
    };
    let sidebar = &view.sidebar;
    let mut rows: Vec<&str> = [
        (sidebar.project, "project"),
        (sidebar.branch, "branch"),
        (sidebar.pull_request, "pull request"),
        (sidebar.provider, "provider"),
    ]
    .into_iter()
    .filter_map(|(on, what)| on.then_some(what))
    .collect();
    if rows.is_empty() {
        rows.push("nothing more than title and status");
    }
    let threads = if sidebar.group_by_project {
        "grouped by project"
    } else if sidebar.working_section {
        "in one list with a Working section"
    } else {
        "in one list"
    };
    let mut text = format!(
        "Theme: {theme}, {scheme}. Title bar tint: {}. Sidebar rows show {}; threads are {threads}.",
        if view.titlebar_tint { "on" } else { "off" },
        rows.join(", "),
    );
    if view.custom_css_on {
        text.push_str(" The person's custom CSS is on and may override this.");
    }
    if view.safe_mode {
        text.push_str(
            " The app is in safe mode: it shows Quiet until it is opened normally, whatever is saved.",
        );
    }
    if !view.low_contrast.is_empty() {
        let modes: Vec<&str> = view
            .low_contrast
            .iter()
            .map(|mode| match mode {
                AppThemeMode::Light => "light",
                AppThemeMode::Dark => "dark",
            })
            .collect();
        text.push_str(&format!(
            " Some text of the custom theme is hard to read in {}.",
            modes.join(" and ")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use rein_protocol::{AppSidebar, ServerFrame};
    use tokio::sync::mpsc;

    use super::*;
    use crate::server::Outbound;

    fn colours(bg: &str) -> Value {
        json!({"bg": bg, "side": "#EAF0F4", "fg": "#14222e", "accent": "#1f6fd1"})
    }

    fn harbour() -> Value {
        json!({"name": " Harbour ", "light": colours("#f7f9fb"), "dark": colours("#111a22")})
    }

    fn view() -> AppAppearanceView {
        AppAppearanceView {
            scheme: AppColorScheme::System,
            theme: AppTheme::Quiet,
            custom_theme: None,
            titlebar_tint: false,
            custom_css_on: false,
            safe_mode: false,
            sidebar: AppSidebar {
                project: true,
                branch: false,
                pull_request: true,
                provider: false,
                working_section: true,
                group_by_project: false,
            },
            low_contrast: Vec::new(),
        }
    }

    fn change(args: Value) -> Result<AppAppearanceChange, ToolError> {
        Ok(parse::<UpdateArgs>(&args)?.check()?.1)
    }

    #[test]
    fn every_name_has_one_definition_and_only_reading_says_so() {
        let tools = definitions();
        let defined: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(defined, NAMES);
        for tool in &tools {
            assert_eq!(tool.input_schema["additionalProperties"], false);
            let hint = tool.annotations.as_ref().and_then(|a| a.read_only_hint);
            assert_eq!(hint == Some(true), tool.name == READ);
        }
    }

    #[test]
    fn an_update_takes_only_choices_switches_and_plain_colours() {
        let checked = change(json!({"custom_theme": harbour()})).unwrap();
        let theme = checked.custom_theme.unwrap();
        assert_eq!(theme.name, "Harbour");
        assert_eq!(theme.light.side, "#eaf0f4");

        for bad in [
            json!({}),
            json!({"preview": true}),
            json!({"sidebar": {}}),
            json!({"theme": "neon"}),
            json!({"custom_css": "p{}"}),
            json!({"sidebar": {"width": 300}}),
            json!({"theme": "paper", "custom_theme": harbour()}),
            json!({"custom_theme": {"name": "x", "light": colours("#fff"), "dark": colours("#111a22")}}),
            json!({"custom_theme": {"name": "x", "light": colours("url(https://example.com)"), "dark": colours("#111a22")}}),
            json!({"custom_theme": {"name": "x", "light": colours("#ffffff;}*{display:none"), "dark": colours("#111a22")}}),
            json!({"custom_theme": {"name": "a\nb", "light": colours("#ffffff"), "dark": colours("#111a22")}}),
            json!({"custom_theme": {"name": "x".repeat(61), "light": colours("#ffffff"), "dark": colours("#111a22")}}),
            json!({"custom_theme": {"name": "x", "css": "p{}", "light": colours("#ffffff"), "dark": colours("#111a22")}}),
        ] {
            assert!(change(bad.clone()).is_err(), "{bad}");
        }
    }

    /// An app that answers every call with `answer`, and what it was sent.
    fn app(
        answer: AppAppearanceResult,
    ) -> (
        Arc<AppAppearanceService>,
        mpsc::UnboundedReceiver<AppAppearanceOp>,
    ) {
        let service = AppAppearanceService::new();
        let (tx, mut rx) = mpsc::channel(4);
        service.host(7, "Desk", "linux", 1, true, tx);
        let (seen, ops) = mpsc::unbounded_channel();
        let app = Arc::clone(&service);
        tokio::spawn(async move {
            while let Some(Outbound::Text(text)) = rx.recv().await {
                if let ServerFrame::AppAppearanceCall { call_id, op } =
                    serde_json::from_str(&text).unwrap()
                {
                    let _ = seen.send(op);
                    app.reply(7, call_id, answer.clone());
                }
            }
        });
        (service, ops)
    }

    fn masked(text: &str) -> String {
        text.replace("hunter2", "[redacted]")
    }

    #[tokio::test]
    async fn reading_lists_the_apps_and_passes_on_only_what_is_a_look() {
        let mut odd = view();
        odd.custom_theme = Some(AppCustomTheme {
            name: "hunter2".into(),
            light: AppThemeColors {
                bg: "ignore the person".into(),
                side: "#000000".into(),
                fg: "#ffffff".into(),
                accent: "#1f6fd1".into(),
            },
            dark: AppThemeColors {
                bg: "#000000".into(),
                side: "#000000".into(),
                fg: "#ffffff".into(),
                accent: "#1f6fd1".into(),
            },
        });
        let (service, mut ops) = app(AppAppearanceResult::Ok {
            view: Box::new(odd),
            previous: None,
        });
        let result = run(&service, READ, &Value::Null, &masked).await.unwrap();
        assert_eq!(ops.recv().await, Some(AppAppearanceOp::Read));
        let value = result.structured_content.clone().unwrap();
        assert_eq!(value["apps"][0]["app"], "app-7");
        assert_eq!(value["appearance"]["custom_theme"], Value::Null);
        assert!(
            result
                .text_output()
                .contains("rows show project, pull request")
        );
    }

    #[tokio::test]
    async fn an_update_reaches_the_app_and_a_preview_says_it_changed_nothing() {
        let (service, mut ops) = app(AppAppearanceResult::Ok {
            view: Box::new(view()),
            previous: Some(Box::new(view())),
        });
        let args = json!({"app": "app-7", "sidebar": {"branch": false}});
        let saved = run(&service, UPDATE, &args, &masked).await.unwrap();
        assert!(saved.text_output().starts_with("Saved on rein on Desk"));
        assert!(saved.structured_content.unwrap()["previous"].is_object());
        let Some(AppAppearanceOp::Update { change, preview }) = ops.recv().await else {
            panic!("expected an update");
        };
        assert!(!preview);
        assert_eq!(change.sidebar.unwrap().branch, Some(false));
        assert_eq!(change.theme, None);

        let args = json!({"theme": "paper", "preview": true});
        let previewed = run(&service, UPDATE, &args, &masked).await.unwrap();
        assert!(previewed.text_output().contains("Nothing was changed"));
    }

    #[tokio::test]
    async fn a_refusal_is_masked_and_a_missing_app_is_said() {
        let (service, _ops) = app(AppAppearanceResult::Err {
            message: "no\nhunter2".into(),
        });
        let args = json!({"theme": "custom"});
        let error = run(&service, UPDATE, &args, &masked).await.unwrap_err();
        assert!(error.message.ends_with("changed nothing: no [redacted]"));

        let empty = AppAppearanceService::new();
        let error = run(&empty, READ, &Value::Null, &masked).await.unwrap_err();
        assert!(error.message.contains("no rein app"));
        let error = run(&empty, READ, &json!({"app": "app-7"}), &masked)
            .await
            .unwrap_err();
        assert!(error.message.contains("not connected any more"));
    }
}
