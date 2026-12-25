//! What other apps shared into rein, waiting for a draft (ADR-270).
//!
//! `ShareIntake.kt` copies a share into the app's private inbox as it arrives;
//! these commands hand it to the interface piece by piece. The interface marks
//! each piece done once a draft holds it, so a killed app offers the rest
//! again. Android only: an iPhone needs a share extension first, and every
//! other target answers that nothing is waiting.

/// One file of a share. Its name and type were cleaned by `ShareRules`.
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
pub struct SharedFile {
    key: u32,
    name: String,
    mime: String,
    size: u64,
}

/// One share. `left_out` counts what the other app offered and rein refused.
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Share {
    id: String,
    #[serde(default)]
    text: Option<String>,
    files: Vec<SharedFile>,
    left_out: u32,
}

/// The waiting shares, oldest first, and how many were turned away whole since
/// this was last asked.
#[derive(serde::Serialize, serde::Deserialize, Default, Debug, PartialEq)]
pub struct Shares {
    shares: Vec<Share>,
    refused: u32,
}

#[cfg(target_os = "android")]
#[derive(serde::Serialize)]
struct PartArgs<'a> {
    id: &'a str,
    file: Option<u32>,
    offset: u64,
}

/// Part of a file as base64: Android's IPC carries text only.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Chunk {
    data: String,
}

/// Runs one of `SharePlugin`'s inbox commands. Never on the main thread, which
/// the plugin call itself needs.
#[cfg(target_os = "android")]
fn inbox<T: serde::de::DeserializeOwned>(
    app: &tauri::AppHandle,
    command: &str,
    args: impl serde::Serialize,
) -> Result<T, String> {
    use tauri::Manager;
    app.state::<crate::ShareBridge>()
        .0
        .run_mobile_plugin::<T>(command, args)
        .map_err(|error| error.to_string())
}

/// The shares that wait for a draft.
#[tauri::command(async)]
pub fn shared_pending(app: tauri::AppHandle) -> Result<Shares, String> {
    #[cfg(target_os = "android")]
    {
        inbox(&app, "sharedPending", ())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(Shares::default())
    }
}

/// The next part of a file from `offset`, empty at its end.
#[tauri::command(async)]
pub fn shared_read(
    app: tauri::AppHandle,
    id: String,
    file: u32,
    offset: u64,
) -> Result<Chunk, String> {
    #[cfg(target_os = "android")]
    let chunk: Chunk = inbox(
        &app,
        "sharedRead",
        PartArgs {
            id: &id,
            file: Some(file),
            offset,
        },
    )?;

    #[cfg(not(target_os = "android"))]
    let chunk = {
        let _ = (app, id, file, offset);
        Chunk {
            data: String::new(),
        }
    };

    Ok(chunk)
}

/// A draft holds this file now, or with no `file` the words, and the person
/// was told what was left out.
#[tauri::command(async)]
pub fn shared_done(app: tauri::AppHandle, id: String, file: Option<u32>) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        inbox(
            &app,
            "sharedDone",
            PartArgs {
                id: &id,
                file,
                offset: 0,
            },
        )
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, id, file);
        Ok(())
    }
}

/// The person does not want this share.
#[tauri::command(async)]
pub fn shared_discard(app: tauri::AppHandle, id: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        inbox(
            &app,
            "sharedDiscard",
            PartArgs {
                id: &id,
                file: None,
                offset: 0,
            },
        )
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_from_the_plugin_reaches_the_page_in_the_same_words() {
        // What `SharePlugin.sharedPending` answers and `shareInbox.ts` reads.
        let answer = serde_json::json!({
            "shares": [{
                "id": "1800000000000-0a1b2c3d",
                "text": "https://example.com",
                "files": [{ "key": 1, "name": "shot.png", "mime": "image/png", "size": 7 }],
                "leftOut": 2,
            }],
            "refused": 1,
        });
        let shares: Shares = serde_json::from_value(answer.clone()).expect("parses");
        assert_eq!(serde_json::to_value(&shares).expect("serialises"), answer);
    }

    #[test]
    fn a_share_without_words_is_read() {
        let answer = serde_json::json!({ "id": "a", "files": [], "leftOut": 1 });
        let share: Share = serde_json::from_value(answer).expect("parses");
        assert_eq!(share.text, None);
    }
}
