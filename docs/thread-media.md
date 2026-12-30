# Images and file references in a thread

An agent can show you an image and point you at a file in its reply. rein tells every agent how,
the same way T3 Code does (ADR-128):

> To show the user an image, embed it with Markdown image syntax and its absolute file path, as in
> `![screenshot](/abs/path/shot.png)`. Link every other file you cite or produce by its absolute
> path, with the line when it helps, as in `[http.ts:42](/abs/path/http.ts:42)`, so the user can
> open it in rein.

Claude Code gets this in its appended system prompt (rein core), and only there. The other
harnesses get it from the rein MCP hub's instructions, when they pass server instructions to their
model (OpenCode does, Codex does not), and also inside rein core through their own instruction
channel once you have instructions or memory configured (ADR-244, [instructions](instructions.md)).

## Images an agent shows

`![the login page](/tmp/shot.png)` in a reply shows the image itself, in a small frame inside the
message. Paths can be POSIX (`/tmp/a.png`), Windows (`C:\Users\me\AppData\Local\Temp\a.png`, either
slash, or `<C:\path with spaces\a.png>`), `file://` URLs, or relative to the thread's workspace.

- The image is loaded through the daemon that ran the agent and copied into its attachment store,
  so it shows on the desktop, the phone and the web app alike, and still shows after the agent
  deletes its temporary file. The app never opens the path itself.
- Only an image the agent named in this thread is shown, only PNG, JPEG, GIF, WebP, AVIF, BMP or
  SVG whose bytes match, and only up to 20 MB. Anything else shows its file name and why ("Not
  found on its computer", "Too large to show", "Not an image rein can show"). The app asks again
  15 seconds later at the earliest (when the message is shown again or the viewer opens), so an
  image the agent writes or shrinks after its reply appears.
- A path written with `.` or `..` (`/a/../b.png`) is never shown, and a symlink the agent made on
  the way, to the folder or to the file, only leads to a file the thread also names.
- An image Codex generates is shown at the end of the reply when the reply does not show it itself
  (ADR-252). One a Codex subagent generates is listed in its transcript as a tool call with the
  file's path, without the picture.
- A web image (`https://…`) is left as it was.
- Guest links show the agent's text as written; they do not load these images.

## Diagrams

A finished ```` ```mermaid ```` block in a reply is drawn as its diagram, on the desktop, the phone and the
web app, in the light or dark theme you use (ADR-272). **Diagram** and **Code** in the block's bar switch
between the drawing and its source, and Copy always copies the source. A wide diagram shrinks to
about two thirds of its size to fit, then scrolls sideways.

- The source shows while the reply is being written and until the drawing is ready. It stays when the
  block has an error, is longer than 20,000 characters, takes over five seconds to draw, or comes out
  larger than 10,000 pixels a side.
- While find in thread matches a diagram's source, the block shows the source.
- Links and click actions in a diagram do nothing, and it loads nothing from the network.
- The same blocks are drawn wherever rein shows Markdown: Markdown previews, side chats, and pull
  request and issue text. Guest links and the website's demo show the source.

## Downloads

An uploaded or shown image gets a 256 px thumbnail only when it is at most 12,000 pixels a side, its decoded pixels take at most 192 MiB (an 8000 × 6000 photo from a 48–50 MP phone camera fits) and the whole decode needs at most 384 MiB. That total counts the decoded image, the compressed file where the decoder keeps it whole (JPEG and WebP) and the decoder's working buffers (a progressive JPEG keeps every coefficient until its last scan). All of it is worked out from the file's header and size before any pixel is decoded, and at most two thumbnails are made at once on a computer, so thumbnails never need more than 768 MiB together. An image over those limits is kept as it is; it just has no thumbnail. The copy of an attached image that goes into a message is made under the same limits, one at a time ([composer.md](composer.md), ADR-253).

A file's bytes and its record are written and removed together: an upload or a shown image that brings back bytes the cleanup sweep was about to remove either keeps them (the sweep sees it is fresh again) or writes them again after the sweep, so an attachment never ends up with a record and no file.

Images are downloaded once per session. Blob ids are content addresses, so the copy kept for an id can never go stale: an image that scrolls back into view, a thread opened again or the viewer paged back and forth uses it, up to 24 MiB on a phone and 96 MiB elsewhere (the least recently shown go first; memory pressure on the phone and signing out let go of all of them). Two views of the same image share one download, and a download nobody waits for any more (the image scrolled away, the viewer closed) stops. A download fails as stalled only when no bytes arrive for 30 seconds, so a large original on a slow link keeps going.

## Opening any image

Click an image (or press Enter or Space on it) to open the image viewer: your own attachments, and
images an agent showed. The viewer zooms (pinch, double-tap or Ctrl+scroll), pans, closes with
Esc, the backdrop or the close button, and returns focus to the image. When a message has several
images, the arrow buttons, ← and → step through them. On the phone the viewer covers the composer
and keeps clear of the notch and the home indicator.

The button at the end of the viewer's bar takes the image out of rein. In the phone apps, and in a
touch browser that can share files, it is **Share**: the system's sheet, with Save Image and your other
apps. Everywhere else it is **Download**. The phone apps share a copy from their cache, which is
deleted at a later start once it is a day old.

## Downloading a workspace file

**Download** in a file's menu in the Files tab saves the file to the device you are on, wherever the
workspace is, up to 50 MiB. In the phone apps it opens the share sheet. The file is sent in pieces from
its own task, behind replies and live output, so a large one does not hold up the thread (ADR-256). A
file that gets shorter while it is sent fails instead of arriving cut. A computer with an older rein
sends files up to 360 KiB.

## File references

A link whose target is a local path becomes a file reference: a file glyph and the link's words,
inline with the sentence. A link written as the bare path shows just the file name and line
(`http.ts:42`). The tooltip has the full path. Lines can be written `:42`, `:42:7`, `#L42` or
`#L42-L50`.

Click it, or press Enter on it:

| The file is | It opens |
|---|---|
| In the thread's workspace | The IDE, at that line |
| An `.html` page in the workspace | The Preview tab ([HTML preview](html-preview.md)) |
| An image | The image viewer |
| Outside the workspace | Nothing to open: its path is copied (the dotted underline and the tooltip say so) |

An image is asked for at the thread's computer first. If you open something else before it comes (another
image, a file, a page, a panel, a dialog), that stays in front and the late image does not open over it.

On the phone, which has no editor, a page or Markdown file opens in Preview and any other file
copies its path. A path in the home folder (`~/notes.md`) copies its path everywhere. A path written as
inline code (`src/http.ts:42`) opens the same way and keeps the look of code: it needs a folder and an
extension, a name such as `Dockerfile`, or a file name with a line, so commands, globs and hosts stay
plain. An image in inline code is not loaded into the viewer, since only an image a message shows or
links is. Whether the file exists is seen when it opens. A file reference is not a web link, so no click, modified or not, opens a browser
tab. Links in pull request and issue bodies are unchanged.
