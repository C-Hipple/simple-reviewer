# Deploying to Fly.io

One always-on `shared-cpu-1x` machine with 512 MB RAM (plus 512 MB swap). The dashboard and `/setup` are
local-only by design, so the GitHub App is created from your own machine and its credentials are then
pushed to Fly as secrets.

## 1. Create the Fly app

```sh
fly launch --copy-config --no-deploy --name <unique-app-name>
```

Your webhook URL will be `https://<unique-app-name>.fly.dev/webhook`.

## 2. Create the GitHub App (locally)

```sh
npm start        # in this repo, with Node >= 22.18
```

Open http://localhost:3000/setup, paste `https://<unique-app-name>.fly.dev/webhook`, and click
**Create GitHub App on GitHub**. GitHub creates the app with the right permissions and events, and the
credentials are saved to `.env` and `github-app.private-key.pem` here (both gitignored). Stop the local server.

## 3. Give Fly the credentials and a Claude login

Claude Code in the container can't use your laptop's login. Use one of:

- `ANTHROPIC_API_KEY` (API billing, the usual choice for a server)
- `CLAUDE_CODE_OAUTH_TOKEN` (generate with `claude setup-token`)

```sh
ANTHROPIC_API_KEY=sk-ant-... scripts/fly-secrets.sh <unique-app-name>
```

## 4. Deploy and install

```sh
fly deploy
curl https://<unique-app-name>.fly.dev/healthz     # {"ok":true,"configured":true}
```

Then open `https://github.com/apps/<app-slug>/installations/new` and pick the repositories.

## Notes

- Keep it at **one machine**: the review queue and de-duplication live in memory. `fly.toml` also turns off
  auto-stop, because a review runs after the webhook has already been answered and Fly would see the machine
  as idle and stop it mid-review.
- 256 MB is Fly's smallest size, but Node plus the Claude Code CLI plus a git checkout is unlikely to fit.
  If 512 MB still gets OOM-killed on big PRs, raise `memory` in `fly.toml`.
- Set `CLAUDE_MAX_BUDGET_USD` in `fly.toml` to cap spend per review, and `AUTO_APPROVE=false` for repos
  where you don't trust every contributor. The app is public-facing: on public repos, anyone who opens a PR
  triggers a review billed to your Claude account.
- Logs: `fly logs`. The dashboard isn't reachable through Fly (it only answers direct local requests).
