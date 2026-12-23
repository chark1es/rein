# syntax=docker/dockerfile:1.7

# The rein website (apps/site): the landing page, the privacy policy and terms,
# the real app on its mock daemon at /demo/, and the hosted web app (apps/web)
# at /app/, which signs in to this relay and reaches real computers (ADR-098).
# The relay serves it on its own port: this image copies the static build into the volume the relay reads
# as REIN_CONNECT_WEB_DIR, then exits. The demo is client-side and needs no
# daemon. `site.Dockerfile.dockerignore` (not the root `.dockerignore`, which
# is the relay's) picks the build context.

# The output is the same on every architecture, so the build runs natively.
FROM --platform=$BUILDPLATFORM oven/bun:1.5.0 AS builder

WORKDIR /src

# Every workspace's manifest, so `--frozen-lockfile` sees the whole lockfile,
# and patches/ (`patchedDependencies` in package.json: bun applies them while
# it installs and stops when one is missing). Then the sources the site build
# reads: apps/site, apps/ui (the demo, the web app, and the design tokens the
# site imports), apps/web (the /app/ build and its icons) and PRIVACY.md (the
# /privacy/ page).
COPY package.json bun.lock ./
COPY patches patches/
COPY apps/desktop/package.json apps/desktop/
COPY apps/mobile/package.json apps/mobile/
COPY apps/site/package.json apps/site/
COPY apps/ui/package.json apps/ui/
COPY apps/web/package.json apps/web/
RUN bun install --frozen-lockfile --ignore-scripts

COPY PRIVACY.md ./
COPY apps/ui apps/ui
COPY apps/site apps/site
COPY apps/web apps/web
RUN bun run --cwd apps/site build && bun run --cwd apps/web build

FROM busybox:1.37 AS runtime

COPY --from=builder /src/apps/site/dist /site
COPY --from=builder /src/apps/web/dist /site/app

# Replaces the volume's contents with this build. The relay reads files per
# request, so it needs no restart.
CMD ["/bin/sh", "-c", "rm -rf /srv/site/* && cp -R /site/. /srv/site/ && echo 'copied the website to /srv/site'"]
