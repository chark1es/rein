# rein website

The landing page, privacy policy and terms, plus a live demo that is the real
`apps/ui` build running on its mock daemon.

```sh
bun run --cwd apps/site dev        # http://127.0.0.1:1430 (the demo frame uses apps/ui dev on :1420)
bun run --cwd apps/site build      # dist/: the site, and dist/demo/ from apps/ui with VITE_REIN_MOCK=1
bun run --cwd apps/site preview    # serve dist/ on :1431
```

`dist/` is static. Two hosting notes:

- `/demo/*` should fall back to `/demo/index.html`, so a reload inside the demo
  keeps working (the app routes by path under its `/demo/` base).
- The screenshots in `public/shots/` are captured from the mock UI. Re-capture
  them after a visible UI change: start `bun run --cwd apps/ui dev`, then run
  `bun run --cwd apps/site capture` (`REIN_SHOTS=hero,ide` for a subset).

The privacy policy describes what the hosted relay at `rein.spwnd.dev` stores.
Update `src/legal/privacy.tsx` whenever rein-connect's schema, push payloads,
usage sync or logging change.
