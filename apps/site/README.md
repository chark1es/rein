# rein website

The landing page, privacy policy and terms, plus a live demo that is the real
`apps/ui` build running on its mock daemon.

```sh
bun run --cwd apps/site dev        # http://127.0.0.1:1430 (the demo frame uses apps/ui dev on :1420)
bun run --cwd apps/site build      # dist/: the site, and dist/demo/ from apps/ui with VITE_REIN_MOCK=1
bun run --cwd apps/site preview    # serve dist/ on :1431
```

## Hosting

The compose files run it as the `site` service (`deploy/site.Dockerfile`:
the build above, served by nginx on port 8080).

```sh
docker compose -f deploy/docker-compose.yml --profile site up -d --build site   # http://127.0.0.1:8080
```

On Coolify it is part of `deploy/coolify.compose.yml`, so every deploy of
main rebuilds it; give the `site` service its domain there. Elsewhere, `dist/`
is static, but `/demo/*` must fall back to `/demo/index.html` so a reload
inside the demo keeps working (the app routes by path under its `/demo/` base).
`deploy/site.nginx.conf` has the rules.

## Screenshots

The screenshots in `public/shots/` are captured from the mock UI. Re-capture
them after a visible UI change: start `bun run --cwd apps/ui dev`, then run
`bun run --cwd apps/site capture` (`REIN_SHOTS=hero,ide` for a subset).

`/privacy/` renders the repository's `PRIVACY.md`, the policy the app stores
link to, so the two can't drift. Edit `PRIVACY.md`, not the page.
