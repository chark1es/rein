# rein website

The landing page, privacy policy and terms, plus a live demo that is the real
`apps/ui` build running on its mock daemon.

```sh
bun run --cwd apps/site dev        # http://127.0.0.1:1430 (the demo frame uses apps/ui dev on :1420)
bun run --cwd apps/site build      # dist/: the site, and dist/demo/ from apps/ui with VITE_REIN_MOCK=1
bun run --cwd apps/site preview    # serve dist/ on :1431
```

## Hosting

The relay serves it on its own port (ADR-071). Both compose files have a
`site` service (`deploy/site.Dockerfile`) that runs the build above, copies
`dist/` into the `site` volume and exits; the relay mounts that volume as
`REIN_CONNECT_WEB_DIR`.

```sh
docker compose -f deploy/docker-compose.yml --profile site up -d --build   # http://127.0.0.1:8787
```

On Coolify it is part of `deploy/coolify.compose.yml`, so every deploy of
main rebuilds it, and it shows on the relay's domains. Another static host
works too, as long as `/demo/*` falls back to `/demo/index.html` (the demo
routes by path under its `/demo/` base).

## Screenshots

The screenshots in `public/shots/` are captured from the mock UI. Re-capture
them after a visible UI change: start `bun run --cwd apps/ui dev`, then run
`bun run --cwd apps/site capture` (`REIN_SHOTS=hero,ide` for a subset).

`/privacy/` renders the repository's `PRIVACY.md`, the policy the app stores
link to, so the two can't drift. Edit `PRIVACY.md`, not the page.
