# syntax=docker/dockerfile:1.7

# The rein website (apps/site): the landing page, the privacy policy and terms,
# and the real app on its mock daemon at /demo/. The relay serves it on its
# own port: this image copies the static build into the volume the relay reads
# as REIN_CONNECT_WEB_DIR, then exits. The demo is client-side and needs no
# daemon. `site.Dockerfile.dockerignore` (not the root `.dockerignore`, which
# is the relay's) picks the build context.

# The output is the same on every architecture, so the build runs natively.
FROM --platform=$BUILDPLATFORM oven/bun:1.4.4 AS builder

WORKDIR /src

# Every workspace's manifest, so `--frozen-lockfile` sees the whole lockfile,
# then the sources the site build reads: apps/site, apps/ui (the demo, and the
# design tokens the site imports) and PRIVACY.md (the /privacy/ page).
COPY package.json bun.lock ./
COPY apps/desktop/package.json apps/desktop/
COPY apps/mobile/package.json apps/mobile/
COPY apps/site/package.json apps/site/
COPY apps/ui/package.json apps/ui/
COPY apps/web/package.json apps/web/
RUN bun install --frozen-lockfile --ignore-scripts

COPY PRIVACY.md ./
COPY apps/ui apps/ui
COPY apps/site apps/site
RUN bun run --cwd apps/site build

FROM busybox:1.37 AS runtime

COPY --from=builder /src/apps/site/dist /site

# Replaces the volume's contents with this build. The relay reads files per
# request, so it needs no restart.
CMD ["/bin/sh", "-c", "rm -rf /srv/site/* && cp -R /site/. /srv/site/ && echo 'copied the website to /srv/site'"]
