//! Running the speech program over one recording.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::LocalSpeechError;
use super::catalog::ModelKind;
use crate::process_tree::{RunError, run_bounded};

/// Longest transcript returned, the same as for a transcription service.
const TRANSCRIPT_MAX_CHARS: usize = 50_000;

/// Longest part of the program's own error that is shown.
const ERROR_MAX_CHARS: usize = 200;

/// What one run needs. Paths are relative to `root` and use only the
/// catalog's names: the program reads its arguments in the system's code
/// page on Windows, where a home folder with other letters would not open.
pub(super) struct Run<'a> {
    /// The local speech folder, which the program runs in.
    pub(super) root: &'a Path,
    /// The folder holding the program and its libraries.
    pub(super) runtime: &'a str,
    /// The program's file name.
    pub(super) program: &'a str,
    /// The voice detector's file name.
    pub(super) detector: &'a str,
    /// The model's folder.
    pub(super) model: &'a str,
    /// How the model is passed.
    pub(super) kind: ModelKind,
    /// The spoken language, for a model that takes one.
    pub(super) language: Option<&'a str>,
    /// The recording.
    pub(super) recording: &'a str,
}

impl Run<'_> {
    fn arguments(&self) -> Vec<String> {
        let model = self.model;
        // Half the processor, so agents and builds keep the rest.
        let threads = std::thread::available_parallelism()
            .map_or(2, |count| count.get() / 2)
            .clamp(1, 8);
        let mut arguments = vec![
            format!("--silero-vad-model={}/{}", self.runtime, self.detector),
            format!("--tokens={model}/tokens.txt"),
            format!("--num-threads={threads}"),
        ];
        match self.kind {
            ModelKind::Whisper => {
                arguments.push(format!("--whisper-encoder={model}/encoder.onnx"));
                arguments.push(format!("--whisper-decoder={model}/decoder.onnx"));
                arguments.push("--whisper-task=transcribe".into());
                if let Some(language) = self.language {
                    arguments.push(format!("--whisper-language={language}"));
                }
            }
            ModelKind::NemoTransducer => {
                arguments.push(format!("--encoder={model}/encoder.onnx"));
                arguments.push(format!("--decoder={model}/decoder.onnx"));
                arguments.push(format!("--joiner={model}/joiner.onnx"));
                arguments.push("--model-type=nemo_transducer".into());
            }
        }
        arguments.push(self.recording.to_owned());
        arguments
    }

    /// Runs the program and answers what was said; empty for no speech.
    /// Blocks for up to `limit`, after which the program is ended.
    pub(super) fn transcribe(&self, limit: Duration) -> Result<String, LocalSpeechError> {
        let libraries = self.root.join(self.runtime);
        let mut command = Command::new(libraries.join(self.program));
        command
            .args(self.arguments())
            .current_dir(self.root)
            // It needs nothing of the daemon's environment, keys included.
            .env_clear();
        #[cfg(target_os = "linux")]
        command.env("LD_LIBRARY_PATH", &libraries);
        #[cfg(target_os = "macos")]
        command.env("DYLD_LIBRARY_PATH", &libraries);
        // Windows finds the libraries beside the program, and its own through
        // these.
        #[cfg(windows)]
        for name in ["SystemRoot", "windir", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let finished =
            run_bounded(&mut command, None, limit, |command| command.spawn()).map_err(|error| {
                match error {
                    RunError::TimedOut | RunError::Cancelled => LocalSpeechError::Timeout,
                    RunError::Spawn(error) => LocalSpeechError::Engine(format!(
                        "the speech program could not start on this computer: {error}"
                    )),
                    RunError::Wait(error) => LocalSpeechError::Engine(error.to_string()),
                    RunError::OutputHeld(status) => {
                        LocalSpeechError::Engine(format!("the speech program ended with {status}"))
                    }
                }
            })?;
        if !finished.status.success() {
            return Err(LocalSpeechError::Engine(failure(
                &finished.status.to_string(),
                &finished.stderr,
            )));
        }
        Ok(transcript(&String::from_utf8_lossy(&finished.stdout)))
    }
}

/// The program's last words on why it stopped.
fn failure(status: &str, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let last: String = text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(ERROR_MAX_CHARS)
        .collect();
    if last.is_empty() {
        format!("the speech program stopped ({status})")
    } else {
        format!("the speech program stopped ({status}): {last}")
    }
}

/// The text of a `12.345 -- 15.678: words` line, or `None` for another line.
fn spoken(line: &str) -> Option<&str> {
    let (times, text) = line.split_once(": ")?;
    let (start, end) = times.split_once(" -- ")?;
    let is_time =
        |value: &str| !value.is_empty() && value.chars().all(|c| c.is_ascii_digit() || c == '.');
    (is_time(start) && is_time(end)).then(|| text.trim())
}

/// Whether `c` belongs to a script written without spaces between words.
fn unspaced(c: char) -> bool {
    matches!(
        c,
        '\u{0E00}'..='\u{0EFF}'
            | '\u{1000}'..='\u{109F}'
            | '\u{1780}'..='\u{17FF}'
            | '\u{3000}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

/// Joins the spoken parts the program printed, one a line.
fn transcript(stdout: &str) -> String {
    let mut text = String::new();
    for line in stdout.lines() {
        // A line without times continues the part before it.
        let part = spoken(line).unwrap_or_else(|| line.trim());
        let Some(first) = part.chars().next() else {
            continue;
        };
        if text
            .chars()
            .next_back()
            .is_some_and(|last| !(unspaced(last) && unspaced(first)))
        {
            text.push(' ');
        }
        text.push_str(part);
    }
    match text.char_indices().nth(TRANSCRIPT_MAX_CHARS) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kind: ModelKind, language: Option<&'static str>) -> Run<'static> {
        Run {
            root: Path::new("/data/local-speech"),
            runtime: "runtime/v1",
            program: "program",
            detector: "silero_vad.onnx",
            model: "models/m",
            kind,
            language,
            recording: "tmp/r/recording.wav",
        }
    }

    #[test]
    fn each_kind_gets_its_own_files_and_the_recording_last() {
        let whisper = run(ModelKind::Whisper, Some("ja")).arguments();
        assert!(whisper.contains(&"--whisper-encoder=models/m/encoder.onnx".to_owned()));
        assert!(whisper.contains(&"--whisper-language=ja".to_owned()));
        assert_eq!(
            whisper.last().map(String::as_str),
            Some("tmp/r/recording.wav")
        );

        let detected = run(ModelKind::Whisper, None).arguments();
        assert!(!detected.iter().any(|a| a.starts_with("--whisper-language")));

        let nemo = run(ModelKind::NemoTransducer, None).arguments();
        assert!(nemo.contains(&"--joiner=models/m/joiner.onnx".to_owned()));
        assert!(nemo.contains(&"--model-type=nemo_transducer".to_owned()));
        assert!(!nemo.iter().any(|a| a.starts_with("--whisper")));
    }

    #[test]
    fn parts_join_with_a_space_except_in_scripts_without_one() {
        assert_eq!(
            transcript("0.100 -- 1.200:  Open the file.\r\n1.500 -- 3.000: At 12:30: go.\r\n"),
            "Open the file. At 12:30: go."
        );
        assert_eq!(
            transcript("0.1 -- 1.2: 你好。\n1.5 -- 3.0: 世界\n"),
            "你好。世界"
        );
        assert_eq!(
            transcript("0.1 -- 1.2: 打开\n1.5 -- 3.0: README\n"),
            "打开 README"
        );
        assert_eq!(transcript(""), "");
    }

    #[test]
    fn a_failure_quotes_the_last_line_only() {
        assert_eq!(
            failure("exit status: 255", b"config\nErrors in ASR config!\n\n"),
            "the speech program stopped (exit status: 255): Errors in ASR config!"
        );
        assert_eq!(
            failure("signal: 9", b""),
            "the speech program stopped (signal: 9)"
        );
    }
}
