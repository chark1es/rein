# Voice dictation

Dictate into the composer (a thread's reply box or the new-thread draft) instead of typing. The
words go into your draft at the cursor, or over the selection, with a space added where they
would run into the text around them. Nothing is sent until you send it.

## Using it

- Press the microphone button beside the attach button, or `⌘⌥V` / `Ctrl+Alt+V`, to start. Press
  either again to stop; the text appears when the transcript is back.
- `Esc` discards the recording, and so does switching threads (or, in the new-thread draft,
  switching its host or folder) or closing the draft. The microphone is
  released at once, and a recording already uploaded is deleted from the host. A transcript never
  lands in a draft you are not looking at.
- The host going offline does not stop a recording: it is made on this device, and the host is
  needed only once you stop. If it is still away then, the recording is kept, as below.
- The screen stays on while the microphone listens, so a phone's auto-lock does not cut you off
  (where the system offers it; a phone on a low battery may refuse).
- If nothing was heard, a note says so. If the system or a switch mutes the microphone for more than
  a second, the recording ends instead of recording silence: what you said before is transcribed, and
  a note says that later words were not recorded. If the microphone was muted from the start, there is
  nothing to transcribe and the note says to unmute it.
- If the recording stops by itself (the microphone was unplugged, or the system took it), nothing
  is added, since a half-finished recording is never transcribed as if you had pressed stop. It is
  kept, as below, and the note offers **Try again** to send what there is.
- If the browser's own speech recognition fails while you speak, the words it already had go into the
  draft, and a note says that it stopped early.
- If the host cannot transcribe for a reason that may pass (the connection dropped, even while the
  recording was still uploading; the provider failed or took too long), the recording is kept on
  this device and the note offers **Try again**, which sends that same recording again instead of
  making you say it twice. After the note has gone, the microphone does the same: while a recording
  is kept for this draft, its label reads **Send the recording again**, and pressing it sends the
  kept one rather than starting a new one (as T3 Code does). It is kept in memory only, for ten
  minutes, and dropped (with its note) when you move to another draft, close the composer, or sign
  out. A problem a retry cannot fix (a rejected key, missing settings) keeps nothing and points at
  Settings → Voice instead.
- A recording larger than the host transcribes (25 MiB) is not uploaded or kept; the note says to
  record a shorter one.
- A recording stops on its own after 20 minutes, or just under the size the host takes. What you said
  so far is transcribed, and a note says that later words were not recorded.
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
most 25 MiB; the daemon refuses a larger one from its recorded size, before reading it. The daemon
sends it as `multipart/form-data` to `{base URL}/audio/transcriptions`
with the key it stores, gets `{"text": …}` back, answers with the text only, and deletes the
recording at once (whether or not the transcription worked; the device still has it, and
**Try again** uploads it again). The whole
provider call, sending and reading the reply, shares one 120-second deadline; the app waits
130 seconds, so a slow provider's text still arrives. A recording discarded just as its upload
finished is deleted with `DiscardRecording` instead of waiting for the daily sweep. The key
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
| Android | Android, on the first press (`RECORD_AUDIO` in the manifest; the webview asks at runtime). The manifest also declares `MODIFY_AUDIO_SETTINGS`, an install-time permission with no prompt: wry asks for both and refuses the microphone unless both are granted. |
| iOS | iOS, on the first press (`NSMicrophoneUsageDescription`). |

A refused microphone shows a toast saying where to allow it, and a device with no microphone (or
one another app holds) says so, instead of failing silently or adding an empty transcript.

The decision record is ADR-111 in [decisions.md](decisions.md).
