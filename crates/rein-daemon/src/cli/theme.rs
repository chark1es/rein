//! `reind theme show|set|clear`.
//!
//! Each app keeps its own look on its own device, so these reach one
//! connected app through the daemon's appearance service, the same way the
//! agents' tools do. Only fixed choices and plain `#rrggbb` colours travel:
//! custom CSS is neither shown nor changed.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use clap::Subcommand;
use rein_protocol::{
    AppAppearanceChange, AppAppearanceOp, AppAppearanceResult, AppAppearanceView, AppColorScheme,
    AppCustomTheme, AppTheme,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::client::{Endpoint, unexpected};
use super::output;
use crate::config::Config;

/// The daemon's local route for these calls.
pub(crate) const PATH: &str = "/cli/appearance";

/// Theme subcommands.
#[derive(Clone, Debug, Subcommand)]
pub enum ThemeCommand {
    /// Show how the rein app looks, and which apps are connected.
    Show {
        /// The connected app (default: the one used last).
        #[arg(long, value_name = "APP")]
        app: Option<String>,
    },
    /// Choose a theme, or light and dark.
    #[command(group = clap::ArgGroup::new("change")
        .required(true)
        .multiple(true)
        .args(["theme", "scheme", "file"]))]
    Set {
        /// quiet, paper, contrast, graphite, or custom for your own.
        #[arg(value_name = "THEME", value_parser = parse_theme)]
        theme: Option<AppTheme>,
        /// light, dark, or system to follow the device.
        #[arg(long, value_name = "SCHEME", value_parser = parse_scheme)]
        scheme: Option<AppColorScheme>,
        /// Replace your own theme with the one in this JSON file, and use it.
        #[arg(long, value_name = "PATH", conflicts_with = "theme")]
        file: Option<PathBuf>,
        /// The connected app (default: the one used last).
        #[arg(long, value_name = "APP")]
        app: Option<String>,
        /// Check it without saving or showing anything.
        #[arg(long)]
        preview: bool,
    },
    /// Go back to the default theme, following the device's light or dark.
    /// Your own theme's colours stay saved.
    Clear {
        /// The connected app (default: the one used last).
        #[arg(long, value_name = "APP")]
        app: Option<String>,
    },
}

/// A connected app.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct App {
    app: String,
    name: String,
    platform: String,
}

/// What the daemon's route answers.
#[derive(Deserialize)]
struct Answer {
    app: App,
    apps: Vec<App>,
    result: AppAppearanceResult,
}

/// One of the protocol's fixed choices by name.
fn choice<T: DeserializeOwned>(value: &str, expected: &str) -> Result<T, String> {
    serde_json::from_value(Value::String(value.trim().to_ascii_lowercase()))
        .map_err(|_| format!("expected {expected}"))
}

fn parse_theme(value: &str) -> Result<AppTheme, String> {
    choice(value, "quiet, paper, contrast, graphite or custom")
}

fn parse_scheme(value: &str) -> Result<AppColorScheme, String> {
    choice(value, "light, dark or system")
}

/// The themes as the app's Settings name them.
fn theme_name(theme: AppTheme) -> &'static str {
    match theme {
        AppTheme::Quiet => "Quiet",
        AppTheme::Paper => "Paper",
        AppTheme::Contrast => "High contrast",
        AppTheme::Graphite => "Graphite",
        AppTheme::Custom => "your own",
    }
}

fn describe(view: &AppAppearanceView) -> String {
    let mut out = vec![format!(
        "Theme: {} · {}",
        theme_name(view.theme),
        match view.scheme {
            AppColorScheme::System => "follows the device",
            AppColorScheme::Light => "light",
            AppColorScheme::Dark => "dark",
        }
    )];
    if let Some(custom) = &view.custom_theme {
        out.push(format!(
            "Your own theme: {}",
            if custom.name.trim().is_empty() {
                "unnamed".to_owned()
            } else {
                output::line(&custom.name, 60)
            }
        ));
        for (mode, colors) in [("light", &custom.light), ("dark", &custom.dark)] {
            out.push(output::line(
                &format!(
                    "{mode}: page {} · sidebar {} · text {} · accent {}",
                    colors.bg, colors.side, colors.fg, colors.accent
                ),
                160,
            ));
        }
    }
    if view.custom_css_on {
        out.push("Your custom CSS is on and may change what you see.".into());
    }
    if view.safe_mode {
        out.push("The app is in safe mode and shows Quiet until you open it normally.".into());
    }
    for mode in &view.low_contrast {
        out.push(format!(
            "Some text of your own theme is hard to read in {}.",
            output::word(mode)
        ));
    }
    out.join("\n")
}

fn app_label(app: &App) -> String {
    let name = output::line(&app.name, 80);
    let platform = output::line(&app.platform, 40);
    match (name.is_empty(), platform.is_empty()) {
        (false, false) => format!("{name} ({platform})"),
        (false, true) => name,
        _ => output::line(&app.app, 40),
    }
}

/// Runs one theme subcommand and returns what to print.
pub(super) async fn run(config: &Config, command: ThemeCommand, json: bool) -> Result<String> {
    let (app, op) = match command {
        ThemeCommand::Show { app } => (app, AppAppearanceOp::Read),
        ThemeCommand::Set {
            theme,
            scheme,
            file,
            app,
            preview,
        } => {
            let custom_theme = file
                .map(|path| -> Result<AppCustomTheme> {
                    let text = std::fs::read_to_string(&path)
                        .with_context(|| format!("read {}", path.display()))?;
                    serde_json::from_str(&text).with_context(|| {
                        format!(
                            "{} is not a theme; it needs name, light and dark, each with bg, side, fg and accent",
                            path.display()
                        )
                    })
                })
                .transpose()?;
            let change = AppAppearanceChange {
                scheme,
                theme,
                custom_theme,
                ..AppAppearanceChange::default()
            };
            (
                app,
                AppAppearanceOp::Update {
                    change: Box::new(change),
                    preview,
                },
            )
        }
        ThemeCommand::Clear { app } => (
            app,
            AppAppearanceOp::Update {
                change: Box::new(AppAppearanceChange {
                    scheme: Some(AppColorScheme::System),
                    theme: Some(AppTheme::Quiet),
                    ..AppAppearanceChange::default()
                }),
                preview: false,
            },
        ),
    };
    let preview = match &op {
        AppAppearanceOp::Read => None,
        AppAppearanceOp::Update { preview, .. } => Some(*preview),
    };
    let answer = Endpoint::load(config)?
        .post(PATH, &json!({"app": app, "op": op}))
        .await?;
    let Answer { app, apps, result } = serde_json::from_value(answer).map_err(|_| unexpected())?;
    let (view, previous) = match result {
        AppAppearanceResult::Ok { view, previous } => (view, previous),
        AppAppearanceResult::Err { message } => bail!(
            "{} changed nothing: {}",
            app_label(&app),
            output::line(&message, 300)
        ),
    };
    if json {
        return output::json(&json!({
            "app": app,
            "apps": apps,
            "appearance": view,
            "previous": previous,
            "preview": preview.unwrap_or(false),
        }));
    }
    let label = app_label(&app);
    let mut text = match preview {
        None => format!("{label}\n{}", describe(&view)),
        Some(true) => format!(
            "{label} would look like this. Nothing was changed.\n{}",
            describe(&view)
        ),
        Some(false) => format!("Saved on {label}.\n{}", describe(&view)),
    };
    if preview.is_none() && apps.len() > 1 {
        text.push_str("\n\nConnected apps, the one used last first:");
        for app in &apps {
            text.push_str(&format!(
                "\n  {}  {}",
                output::line(&app.app, 40),
                app_label(app)
            ));
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_own_choices_parse() {
        assert_eq!(parse_theme("Graphite"), Ok(AppTheme::Graphite));
        assert_eq!(parse_scheme("system"), Ok(AppColorScheme::System));
        assert!(parse_theme("solarized").is_err());
        assert!(parse_scheme("dim").is_err());
    }

    #[test]
    fn an_app_without_a_name_goes_by_its_id() {
        let app = |name: &str, platform: &str| App {
            app: "app-3".into(),
            name: name.into(),
            platform: platform.into(),
        };
        assert_eq!(app_label(&app("Desk\u{1b}", "linux")), "Desk (linux)");
        assert_eq!(app_label(&app("", "linux")), "app-3");
    }
}
