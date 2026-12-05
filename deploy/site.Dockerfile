# syntax=docker/dockerfile:1.7

# The rein website (apps/site): the landing page, the privacy policy and terms,
# and the real app on its mock daemon at /demo/. The build output is static,
# so the image is nginx serving it; the demo is client-side and needs no
# daemon or relay. `site.Dockerfile.dockerignore` (not the root
# `.dockerignore`, which is the relay's) picks the build context.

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

FROM nginxinc/nginx-unprivileged:1.28-alpine AS runtime

COPY deploy/site.nginx.conf /etc/nginx/conf.d/default.conf
COPY --from=builder /src/apps/site/dist /usr/share/nginx/html

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD wget -qO /dev/null http://127.0.0.1:8080/ || exit 1
