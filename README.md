# simple-reviewer

A small GitHub App server that reviews pull requests with the Claude Code installed on your machine. When a PR is opened or updated, it runs `claude` against the change. It then posts a review with inline comments and a rating out of 5, and approves the PR if it looks good.

```
GitHub ──webhook──▶ tunnel ──▶ POST /webhook ──▶ queue ──▶ git checkout of PR head
                                                              │
GitHub ◀── review (APPROVE or COMMENT, ★ rating, inline) ◀── claude -p (read-only)
```

It has no runtime dependencies. It is TypeScript run directly by Node (22.18 or later).

## Setup

**1. Make sure Claude Code works headless.** The server runs `claude` as your user, with your login.

```sh
claude -p "say hi"
```

**2. Expose the server to GitHub.** GitHub has to reach `/webhook`. Pick one:

- [smee.io](https://smee.io): create a channel, then run
  `npx smee-client --url https://smee.io/<channel> --target http://localhost:3000/webhook`.
  The webhook URL is `https://smee.io/<channel>`.
- cloudflared: run `cloudflared tunnel --url http://localhost:3000`.
  The webhook URL is `https://<random>.trycloudflare.com/webhook`.
- ngrok, Tailscale Funnel or a reverse proxy: forward to `http://localhost:3000`, then add `/webhook`.

**3. Create the GitHub App.**

```sh
npm start
```

Open http://localhost:3000/setup, paste the webhook URL and click **Create GitHub App on GitHub**. GitHub creates the app with the right permissions and sends you back. The server then saves the app ID, private key and webhook secret to `.env` and starts using them straight away.

**4. Install it.** Follow the link on the confirmation page, or go to `https://github.com/apps/<app-name>/installations/new`. Pick the repositories you want reviewed. To change them later, use the app's installation settings on GitHub.

The dashboard at http://localhost:3000/ lists recent reviews, their ratings and their status.

### Creating the app by hand instead

Create an app at https://github.com/settings/apps/new with these settings:

- **Webhook URL**: your public URL ending in `/webhook`, and a random **webhook secret**.
- **Repository permissions**: Pull requests: *Read and write*; Contents: *Read*; Issues: *Read*; Metadata: *Read*.
- **Subscribe to events**: *Pull request* and *Issue comment*.

Then generate a private key and fill in `.env` (see `.env.example`):

```sh
GITHUB_APP_ID=123456
GITHUB_PRIVATE_KEY_PATH=./github-app.private-key.pem
GITHUB_WEBHOOK_SECRET=...
```

## What a review looks like

- **When it runs**: on `opened`, `reopened`, `ready_for_review` and each new push (`synchronize`). Drafts are skipped. If several pushes land while a review is queued, only the newest commit is reviewed. An owner, member or collaborator can comment `/review` on a PR to run it again; this also works on drafts.
- **How**: the server checks out the PR head commit. It runs `claude -p` in that checkout with a line-numbered copy of the diff and a JSON schema for the answer. Claude can read the surrounding code, callers and tests.
- **Rating**: from 1 to 5. 5 means ready to merge, 4 means only nits, 3 means it should be fixed before merging, 2 means significant problems, and 1 means broken or unsafe.
- **Inline comments**: each one is tagged 🔴 critical, 🟠 major, 🟡 minor or ⚪ nit, and may include a ```` ```suggestion ```` block. A comment on a line outside the diff goes in the review body instead.
- **Approval**: the PR is approved when Claude's verdict is "approve", the rating is at least `APPROVE_MIN_RATING` (default 4), and no comment is critical or major. Otherwise the review is a plain comment. The app never sends "request changes", so it never blocks a merge by itself. If a later push gets a non-approving review, the app dismisses its own earlier approval.

## Configuration

Set these in `.env` or the environment. All are optional except the three `GITHUB_*` credentials.

| Variable | Default | Meaning |
| --- | --- | --- |
| `GITHUB_APP_ID` | | GitHub App ID |
| `GITHUB_PRIVATE_KEY_PATH` / `GITHUB_PRIVATE_KEY` | | App private key (a file, or inline PEM with `\n` escapes) |
| `GITHUB_WEBHOOK_SECRET` | | Webhook secret; deliveries with a bad signature are rejected |
| `PORT` / `HOST` | `3000` / `127.0.0.1` | Where the server listens |
| `PUBLIC_URL` | | Prefills the webhook URL on `/setup` |
| `DASHBOARD_PASSWORD` | | Puts the dashboard and `/setup` behind a password login (see below). Unset = local requests only |
| `CLAUDE_BIN` | `claude` | Path to the Claude Code CLI |
| `CLAUDE_MODEL` | CLI default | e.g. `opus`, `sonnet`, or a full model name |
| `CLAUDE_EFFORT` | CLI default | `low`, `medium`, `high`, `xhigh` or `max` |
| `CLAUDE_MAX_BUDGET_USD` | | Spending cap per review |
| `CLAUDE_TIMEOUT_MINUTES` | `20` | A review that runs longer is killed |
| `REVIEW_INSTRUCTIONS` | | Extra guidance added to the reviewer prompt |
| `AUTO_APPROVE` | `true` | Set to `false` to only comment and never approve |
| `APPROVE_MIN_RATING` | `4` | Lowest rating that can be approved |
| `REVIEW_ON_PUSH` | `true` | Re-review on every push to the PR |
| `REVIEW_DRAFTS` | `false` | Also review draft PRs |
| `REVIEW_CHECKOUT` | `true` | Check out the PR so Claude can read the whole repo (`false` = diff only) |
| `MAX_CONCURRENT_REVIEWS` | `1` | Number of reviews that run in parallel |
| `WORK_DIR` | `$TMPDIR/simple-reviewer` | Where temporary checkouts go; they're deleted after each review |
| `GITHUB_API_URL` | `https://api.github.com` | Change for GitHub Enterprise Server |

## Security notes

The PR is untrusted input, and it runs on your machine under your Claude login. These measures limit the risk:

- Claude Code runs in `--restricted` mode with only the `Read`, `Grep` and `Glob` tools. It has no shell, no network tools, no MCP servers, and no edits. User, project and local settings are ignored, so a PR can't add hooks through `.claude/settings.json`. File access is limited to the checkout.
- The checkout uses no global git config, filters, hooks or LFS. Symlinks are checked out as plain files, so a PR can't point Claude at files outside the repository.
- The app's GitHub credentials (`GITHUB_*` variables) are not passed to Claude.
- Webhooks must carry a valid signature. By default the dashboard and `/setup` are only served to requests made directly on this machine, not to requests relayed through a tunnel. To reach them remotely, set `DASHBOARD_PASSWORD`: they then require a login instead, and the session is kept in a cookie (HttpOnly, SameSite=Lax, 30 days, `Secure` when the request came over https). The cookie is signed with a key derived from the password, so changing the password signs everyone out. Failed logins are rate limited per client. Serve it over https when you expose it, since the password is sent in the clear otherwise. `/webhook` (signature-checked) and `/healthz` never need the login.
- Prompt injection is still possible: a PR can contain text meant to talk the reviewer into approving. The prompt tells Claude to treat PR content as data and flag such attempts. For repositories where you don't trust every contributor, set `AUTO_APPROVE=false`.
- On a public repository, anyone who opens a PR starts a review that uses your Claude account. Install the app on public repositories only if you're fine with that.

## Development

```sh
npm install        # only dev tooling: TypeScript and Node types
npm test           # unit tests and an end-to-end test (fake GitHub API, fake claude binary, real git)
npm run typecheck
npm run dev        # restart on file changes
```

Code layout: `src/server.ts` (HTTP routes, dashboard), `src/webhooks.ts` (signature check and event routing), `src/reviewer.ts` (the review pipeline), `src/claude.ts` (prompt, schema, CLI invocation), `src/diff.ts` (diff parsing and line numbering), `src/review.ts` (comment placement, approval decision, review text), `src/github.ts` (App auth and REST calls), `src/setup.ts` (app-creation flow).
