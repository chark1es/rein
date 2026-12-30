# Local speech models

The host (the computer a thread belongs to) can transcribe dictation by itself, with a speech model
it downloads and runs. The recording then goes to no service, and once a model is downloaded the
host needs no internet connection to transcribe. For dictation in general, see
[voice.md](voice.md).

## Using it

In Settings → Voice → **Speech models on the host**:

1. Press **Download** on a model. The button says how much it fetches. The first download also
   fetches the program that runs the models, about 35 to 50 MB.
2. Press **Use** once it is ready. Downloading alone changes nothing about dictation.
3. Dictate as before. On a device set to **Automatic**, a browser with its own speech recognition
   still uses that; set **Transcribe with** to **The host** to use the model there.

| Model                  | Download | Languages | Licence   |
| ---------------------- | -------- | --------- | --------- |
| Whisper Tiny           | 104 MB   | 99        | MIT       |
| Whisper Base           | 161 MB   | 99        | MIT       |
| Whisper Small          | 375 MB   | 99        | MIT       |
| Parakeet TDT 0.6B v3   | 672 MB   | 25        | CC BY 4.0 |
| Whisper Large v3 Turbo | 1.04 GB  | 99        | MIT       |

Larger Whisper models are more accurate and slower. Whisper takes the spoken language as a setting,
or detects it; Parakeet covers European languages and always detects it.

If a recording is still being transcribed, a download can stay at 100% while rein waits to install
the files. You can cancel during that wait.

- **Cancel** stops the download. The model shows how much was saved. Press **Resume**
  to continue, even after a restart or
  a network failure. rein checks the saved bytes again and requests the rest if the server
  supports it. A file that fails its digest check is discarded.
- **Remove** asks first, says how much space it frees, and deletes the model and any saved
  download. You can also remove an unfinished download on its own. Removing the last
  model deletes the program too. If the model was in use or rein cannot read your choice,
  host dictation pauses until you restore the model, pick another one or choose **Use the generator**.
  Removing an unfinished download never removes a model installed in the meantime.
- **Stop using** keeps the model and goes back to the generator.

Wait for **Listening** before speaking. **Starting** means the app is checking the settings or
waiting for the microphone. Hovering over the microphone or focusing it starts only the settings
check. It does not open the microphone.

Before opening the microphone the app reads the host’s current choice. On an updated host,
selecting local speech, even briefly, keeps that recording local through upload and retry.
If this computer has never used a local model, you can finish dictation after a host restart
with the same generator and address. Older apps that send no speech choice can also use the
generator on these computers. They cannot check for a change of address.

After a local model has been selected, the host needs a current speech choice before it can
send audio to a generator. An older app without that choice needs an update. A restart also
invalidates an earlier choice. If the host cannot verify your choice, use **Voice settings**
on the notice to pick a local model. If the selected model left the catalogue, pick another
local model and retry. If the generator or address changed, restore the original destination.
Changing only the model at the same address is fine. The app keeps the recording
in memory for ten minutes. Return to the same draft and press the microphone to retry.
If the original choice has expired, use **Discard and record again** beside the microphone
to start over with the current settings. Switching drafts or signing out discards the recording.

On older computers, dictation still works with a generator. The app compares the settings it can
read before recording, before each upload and again before transcription. It cannot detect changes
hidden by permissions or made after the last check. If the computer cannot enforce a local choice,
update it before using a local model.

Downloading, picking and removing need the `admin` scope. Reading the list needs `view`.

While a model is in use, the host never sends a recording to the generator. If the model cannot run
(its files are gone, or it fails), the dictation fails and says so. If **Transcript cleanup** is on, the
finished text, not the audio, still goes to the generator picked there.

## Where it runs

macOS, Linux and Windows, on x86-64 and ARM64. Linux needs glibc: on Alpine and other musl systems
the program does not start, and dictation says so. Models run on the processor, not the graphics
card, one recording at a time, with half the cores and at most eight threads. A recording that is
not done within two minutes fails; pick a smaller model then.

A daemon without local speech reports no `local_speech` in its `hello`, and the section is hidden.

## What is downloaded, and from where

Nothing ships with rein, and nothing downloads until **Download** is pressed. Every file has a
fixed address, size and digest in
[`catalog.rs`](../crates/rein-daemon/src/local_speech/catalog.rs). A client can only name a model
from that list, never an address.

| What                                      | From                                            |
| ----------------------------------------- | ----------------------------------------------- |
| The program, sherpa-onnx 2.0.4            | PyPI (`sherpa-onnx-bin`, `sherpa-onnx-core`)    |
| The voice detector, Silero VAD            | sherpa-onnx's GitHub releases                   |
| The models, converted for sherpa-onnx     | Hugging Face (`csukuangfj/sherpa-onnx-…`), at a fixed revision |

These hosts see the host's IP address and which file it asks for. They get no audio or text.

Files are checked with SHA-256 while they arrive. The exception is each model's `tokens.txt`:
Hugging Face publishes no SHA-256 for small files, so it is checked against its Git blob id
(SHA-1), its exact size and the fixed revision.

**Why sherpa-onnx.** whisper.cpp publishes no macOS program, and linking either library into the
daemon would need a C++ build for every release target, the static Linux one included. sherpa-onnx's
own PyPI packages cover all six targets and are zip files, which the daemon can already unpack.

## Files

The empty file `<data_dir>/local-speech-chosen` tells rein to pause dictation if a saved
choice goes missing, even if the whole model folder is removed. The other files live in
`<data_dir>/local-speech`.

| Path                 | What it holds                                               |
| -------------------- | ----------------------------------------------------------- |
| `settings.json`      | The model in use and the language.                          |
| `models/<id>/`       | One model.                                                  |
| `runtime/<version>/` | The program, its libraries and the voice detector.          |
| `partial/<id>/`      | Files saved for a retry, cleared on installation or removal. |
| `tmp/`               | Files being installed and recordings, emptied on each start. |

rein verifies each file in `partial/`, assembles the installation in `tmp/` and then renames
the complete folders into place, so a folder under
`models/` or `runtime/` is always whole. When rein moves to another version of the program, the old
one is deleted on start and each model offers a small download to get the new one.

## How a recording is transcribed

1. The device records as usual. With a model in use it converts the recording to 16 kHz mono WAV
   before uploading (`apps/ui/src/features/localSpeech/wav.ts`), so the daemon needs no audio
   decoder.
2. The daemon adds half a second of silence and writes the WAV to a private folder in `tmp/`.
3. It runs `sherpa-onnx-vad-with-offline-asr` with an empty environment. The voice detector splits
   the recording into spoken parts, which also keeps each part inside Whisper's 30 second limit.
4. The parts are joined into the transcript, and the recording is deleted, whether or not it worked.

A project's preferred spellings are not given to a local model, which has no field for them. They
still apply to the finished text, as for any other engine.

## Updating the catalog

Change a file's address, size and digest together. Raise the version in the `runtime/` folder name
with the program. PyPI and GitHub publish SHA-256 digests; Hugging Face's
`/api/models/<repository>?blobs=true` lists them for large files and the blob id for the rest.
