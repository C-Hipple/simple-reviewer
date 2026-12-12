FROM node:22-slim

# git: the server checks out each PR head. ca-certificates: HTTPS to GitHub and Anthropic.
RUN apt-get update \
 && apt-get install -y --no-install-recommends git ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && npm install -g @anthropic-ai/claude-code \
 && npm cache clean --force

# The app has no runtime dependencies and Node runs the TypeScript directly,
# so there is no install or build step for it.
WORKDIR /app
COPY package.json ./
COPY src ./src

RUN useradd --create-home --shell /usr/sbin/nologin reviewer
USER reviewer

ENV NODE_ENV=production \
    HOST=0.0.0.0 \
    PORT=3000 \
    WORK_DIR=/tmp/simple-reviewer

EXPOSE 3000
CMD ["node", "src/main.ts"]
