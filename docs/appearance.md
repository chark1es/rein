# Appearance and themes

How rein looks is set in **Settings → Appearance**. Themes, your own theme, custom CSS and the
title bar tint are saved per device, like light and dark. A computer's colour is saved on that
computer, so every device that connects to it shows the same colour. The decision is ADR-150.

## Themes

Pick a theme under **Theme → Palette**. Each card shows the theme's light half and its dark half,
and **Color scheme** (System, Light, Dark) still decides which half you see.

| Theme | What it is |
|---|---|
| Quiet | The default: cool graphite, tuned separately for light and dark (DESIGN.md). |
| Paper | Warmer paper and charcoal. |
| High contrast | Darker text, stronger hairlines and metadata close to body text. Code blocks use GitHub's high-contrast colours. |
| Graphite | Untinted greys, with a deeper dark for OLED phone screens. |
| Your theme | Four colours of your own per mode (below). |

The accent stays blue in every built-in theme, because blue means "this needs you" (DESIGN.md).
Every built-in theme passes the same WCAG contrast checks as Quiet (`palette.test.ts`).

The terminal and code blocks follow the theme. Code blocks in Paper, Graphite and your own theme
use the theme's syntax colours, which rein keeps at 4.5:1 on the code surface; GitHub's colours
stay only where a test shows they read (Quiet and High contrast). The terminal moves each of its
sixteen ANSI colours lighter or darker until it reads 4.5:1 on the terminal's background. Turn off
**Terminal → Matches the app theme** to keep the terminal dark whatever the theme is.

## Your own theme

Choose **Create theme**. For each mode (Light, Dark) pick four colours: **Page**, **Sidebar**,
**Text** and **Accent**. Use the colour well or type a hex value. Everything else (raised and sunk
surfaces, hover and selection, hairlines, metadata, links, status and syntax colours) is worked out
from those four, on Quiet's own steps.

rein keeps your theme readable. Metadata, links, the accent's label, status colours and code are
moved lighter or darker until each one reaches 4.5:1 against the surfaces it sits on (3:1 for the
focus ring and input borders). rein tries toward the text colour first and then the other way, so
a mid-grey page can still get light metadata. The accent's label is white, or ink darkened as far
as it needs; one of the two always reaches 4.5:1. The hover and pressed fill steps away from the
label (darker under white, lighter under ink), so the label reads there too. The one pair rein
leaves to you is body text on the page, the sidebar and the code surface. The editor shows the page
ratio and warns below 4.5:1.

Some colours leave no readable choice. For example, with a white page beside a near-black sidebar,
no grey reaches 4.5:1 on both. rein then uses the colour that reads best, and the editor warns that
some text falls short, so you can bring the page and sidebar closer together. The editor checks
both modes and says which one falls short, so a problem in the mode that is not on screen still
shows. It suggests another accent only when a colour the accent decides is the one short.

The preview beside the colours draws a sidebar row, a heading, metadata, a code line, a link and a
primary button in the mode you are editing, so you can judge the mode that is not on screen.

**Export JSON** saves the theme as a file; **Import JSON** reads one back:

```json
{
  "format": "rein.theme",
  "version": 1,
  "name": "Harbour",
  "light": { "bg": "#f7f9fb", "side": "#eaf0f4", "fg": "#14222e", "accent": "#1f6fd1" },
  "dark": { "bg": "#111a22", "side": "#0c1319", "fg": "#e3ebf2", "accent": "#3b82e6" }
}
```

Only `#rrggbb` colours are accepted, so an imported file cannot add CSS of its own.

## Custom CSS

**Custom CSS** applies a style sheet after the theme, on this device only, in the desktop and web
apps. It is off until you apply one.

- Target `data-` attributes (for example `[data-slot="button"]`) rather than class names, which
  change between releases.
- Anything that loads from elsewhere is refused: `@import`, `image-set()`, `src()` and any `url()`
  other than `data:` or `#id`, however it is spelt (CSS escapes, or comment markers inside
  quoted strings, included). Only CSS whitespace (space, tab, newline) counts as padding before
  the address: a no-break space is part of it, so `url("\00a0#x")` is refused. The sheet is checked as written and with its comments taken out, so
  a `url()` inside a comment is refused too. A style sheet can therefore never send what is on
  screen to a server. The app's content security policy blocks remote images as well.
- The phone does not offer custom CSS. A broken sheet there could leave no way back to Settings.

**Risks.** Custom CSS can hide buttons, make text unreadable or cover the window, and a rein update
can change what your selectors match.

### Safe mode

If a theme or a style sheet breaks the window:

- Press **⌘⌥⇧0** (macOS) or **Ctrl+Alt+Shift+0** (Windows, Linux). It works from any text field.
  Quiet comes back and custom CSS turns off; your own theme and your sheet are kept, to fix and
  turn on again.
- Or open rein with `?safe-mode` in the address (the web app, or a browser pointed at a daemon).
  The theme and custom CSS stay off for that window only, and opening it changes nothing saved.
  Settings → Appearance says safe mode is on. A change you make there (the reset chord, say) is
  saved, and the next normal start paints what you saved, not the sheet from before.

The chord can be rebound in Settings → Shortcuts like any other.

## A colour per computer

Under **Computer colors**, give each connected computer one of six colours (Graphite, Teal, Moss,
Violet, Rose, Copper) or none. The colour is stored on that computer's daemon
(`machine-appearance.json` in its data folder), so your phone, your desktop and the web app all show
it, and a change from one device reaches the others at once.

It shows as a small rounded square:

- after the computer's name on thread rows, while more than one computer is connected;
- in a project folder's header, before the computers the folder is on.

None of the six is blue, amber, green or red, which mean "you" and the three status states, and the
mark is a square rather than a dot, so it never reads as a status. Each colour keeps 3:1 against the
page, the sidebar and a selected row in every built-in theme.

**Tint the title bar** (per device, off by default) gives the title bar a trace of the open
thread's computer colour.

Setting a colour needs the admin scope on that computer. A computer on an older rein keeps no
colour: the picker says to update it first. The picker stays off until the computer has said it
can keep a colour, and the app never sends a colour to one that has not.

## Agents changing how rein looks

An agent can read and change the theme and the sidebar with two tools, once the computer it runs on
allows it under **Settings → Access** (off until you turn it on). Only a full-access turn in a
thread you started there can use them.

| Tool | What it does |
|---|---|
| `appearance_read {app?}` | Says how one connected app looks, and lists the connected apps. |
| `appearance_update {app?, scheme?, theme?, custom_theme?, titlebar_tint?, sidebar?, preview?}` | Changes only the parts it names, and answers with the look now (`appearance`) and before (`previous`). `preview` works out the answer without saving or showing anything. |

- **Which app.** Each device keeps its own look, so a call goes to one app: the one named by `app`,
  or else the one whose window you last brought to the front. rein must be open and connected. An
  app that does not answer within ten seconds is reported to the agent.
- **What can change.** `scheme` is `system`, `light` or `dark`. `theme` is `quiet`, `paper`,
  `contrast`, `graphite` or `custom`. `custom_theme` is a name and the same four colours per mode as
  **Your own theme** (`bg`, `side`, `fg`, `accent`); it replaces your theme and chooses it.
  `sidebar` takes the switches from Settings → Threads: `project`, `branch`, `pull_request`,
  `provider`, `working_section` and `group_by_project`.
- **What cannot.** Colours are `#rrggbb` and nothing else, checked by the daemon and again by the
  app. No tool takes CSS, an address or code. Your custom CSS is never sent to an agent or changed;
  it only hears whether it is on.
- **Readable text.** `low_contrast` names a mode of your own theme in which some text falls short,
  the same check as the editor's warning.
- **Undo.** The app says that an agent changed how it looks, with **Undo**, for 20 seconds. Changes
  made one after another are undone together, and anything you changed yourself since stays.

The choices are saved like your own, so Settings → Appearance and its preview follow at once and
the next start paints them.

## Out of scope

Background images and publishing a theme for others to pick (T3 Code's environment themes and
`t3 theme`) are not part of rein yet. Both are noted in ADR-150.

## Math in replies

Replies and Markdown previews typeset LaTeX with KaTeX: `$…$` and `\(…\)` inline, `$$…$$`,
`\[…\]` and ```` ```math ```` fences as display math. Prices stay text (`$5 and $10`), and `\$` is
a dollar. Nothing inside code, a link's address, an autolink or an HTML tag is math, and a
citation such as `\[1\]` or `\[2, 3\]` stays text. Copying gives back the TeX as written. Turn it off on this
device with **Math in replies**; replies then show the TeX as it is, delimiters included
(`\(x\)` stays `\(x\)`), and KaTeX is not loaded. Sent prompts are never
typeset. KaTeX is not in the startup bundle: it loads the first time a reply could hold math
(ADR-149).

## How it works

- `apps/ui/src/lib/theme/palette.ts` derives a theme's tokens from its seeds and checks them. It is
  not in the startup bundle: it loads when you change the theme, and once after startup to bring
  the boot copy up to date.
- `apps/ui/src/lib/theme/appearance.ts` keeps the per-device settings, puts the theme in a
  `<style id="rein-palette">` in `<head>` and custom CSS last in `<body>`, and saves a copy for the
  next boot (`rein.themeBoot`). At startup it reuses that copy's sheet, so Quiet, the reset chord
  and safe mode never wait for palette.ts.
- `apps/ui/src/lib/theme/customCss.ts` checks custom CSS. The boot copy records which version of
  the check its sheet passed; after the rules change, theme-boot.js leaves an older sheet for the
  app to check again.
- `apps/ui/public/theme-boot.js` paints that copy before the app's script runs, so a reload on the
  desktop, the phone or the web never flashes Quiet first. Once the app has put its own appearance
  on the page, the boot script adds nothing more.
- The daemon's `machine_appearance` service stores the computer colour, reports it in the hello
  and pushes changes on the `hosts` topic.
- `apps/ui/src/features/appearance/agentAppearance.ts` offers the app to each connected computer
  whose hello has `app_appearance`, and answers its calls with the settings' own setters. The
  daemon's `app_appearance.rs` picks the app and waits for the reply;
  `mcp_server/agent_tools/appearance.rs` is the tools and their checks. Like the agent browser
  (ADR-148), a reply counts only from the connection the call went to. A paired device needs the
  `approve` scope to offer itself.
