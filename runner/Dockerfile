# The agent runner, in its own container next to the board server.
# Build context: this folder, after `npm run build` (dist/ is copied in).
FROM node:22-bookworm-slim
ENV NODE_ENV=production
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci --omit=dev && npm cache clean --force
COPY dist/src ./dist/src
# Runs as a plain user; /data holds secrets.json and is readable only by it.
RUN useradd --system --uid 10001 --create-home --home-dir /home/runner runner \
 && mkdir -p /data && chown runner /data && chmod 700 /data
USER runner
ENV DATA_DIR=/data
CMD ["node", "dist/src/main.js"]
