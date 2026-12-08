# Voice dictation

Dictate into the composer (a thread's reply box or the new-thread draft) instead of typing. The
words go into your draft at the cursor, or over the selection, with a space added where they
would run into the text around them. Nothing is sent until you send it.

## Using it

- Press the microphone button beside the attach button, or `⌘⌥V` / `Ctrl+Alt+V`, to start. Press
  either again to stop; the text appears when the transcript is back.
- `Esc` discards the recording, and so does switching threads, the host going offline, or closing
  the draft. A transcript never lands in a draft you are not looking at.
- A recording stops on its own after five minutes, the same limit T3 Code uses.
- The button is hidden when this device has no way to turn speech into text. Settings → Voice says
  why, and pressing the shortcut then shows a note with a link there.

The shortcut is rebindable in Settings → Shortcuts. T3 Code uses `⌘⇧D`, which rein already gives
the Changes panel, so dictation takes the free `⌘⌥V` (V for voice) everywhere rein runs.

## Where the audio goes

Settings → Voice → **Transcribe with** is saved on each device:

- **Automatic** (the default) uses this browser's speech recognition when it has one, otherwise
  the host.
- **This browser** uses the browser's own Web Speech API (Chrome, Edge, Safari). The browser's
  maker processes the audio, under its own terms. It is only offered in a real browser (the web app
  at `/app/`, or `vite dev`): the desktop and phone apps' webviews either lack the API or expose one
  with no service behind it. A browser whose service never answers (Brave, for example) is
  marked unusable for the rest of the session, and Automatic moves on to the host.
- **The host** records here (`MediaRecorder`, WebM/Opus, or MP4 on Safari) and the computer the
  thread belongs to transcribes it.
- **Off** hides the button.

A picked engine that cannot run on this device is never swapped for the other one silently; the
button hides and Settings says why.

### Transcribing on the host

Settings → Voice → **On the host** picks one of the host's OpenAI-compatible text generators
(Settings → Providers), the transcription model id, and optionally the spoken language as a
two-letter code (`en`, `ja`). rein never guesses a model id: the transcription model is a separate
field because it is never the generator's chat model.

A recording travels like an attachment: chunked over the same encrypted connection, resumable, at
most 25 MiB. The daemon sends it as `multipart/form-data` to `{base URL}/audio/transcriptions`
with the key it stores, gets `{"text": …}` back, answers with the text only, and deletes the
recording at once (whether or not the transcription worked; the device still has it). The key
never leaves the host. As with titles, no redirect is followed, a reply that echoes the key is
discarded, and a provider error is shown without the key.

Removing the generator turns host dictation off. The setting lives on the daemon in
`text-generation/dictation.json`; reading it needs the `view` scope, changing it `admin`, and
transcribing `approve` (the same as sending a message).

## Microphone permission

| Where | What asks |
| --- | --- |
| Web app | The browser, on the first press. Recording needs HTTPS or `localhost`. |
| Desktop, macOS | macOS, on the first press (`NSMicrophoneUsageDescription`; the signed app carries the `com.apple.security.device.audio-input` entitlement the hardened runtime requires). |
| Desktop, Windows | WebView2's own permission prompt, on the first press. |
| Android | Android, on the first press (`RECORD_AUDIO` in the manifest; the webview asks at runtime). |
| iOS | iOS, on the first press (`NSMicrophoneUsageDescription`). |

A refused microphone shows a toast saying where to allow it, instead of failing silently.

The decision record is ADR-111 in [decisions.md](decisions.md).
