# simple-reviewer

Reviews pull requests with Claude Code. It posts inline comments and a summary with a rating out of 5. When the review finds blocking problems, it fails a CI check, so a required check keeps the PR from merging (the same flow as Greptile or CodeRabbit).

There are two ways to run it:

- **GitHub Action (recommended).** It runs inside the target repository's own CI. You don't need a server, a tunnel or a GitHub App.
- **GitHub App server.** A webhook server that runs `claude` on your own machine, described further down. It comments and approves but never blocks.

```
pull_request ──▶ Actions job ──▶ checkout of PR head ──▶ claude -p (read-only)
                                                              │
   PR ◀── inline comments + one summary comment (★ rating) ◀──┤
   check ◀── ✅ pass  /  ❌ fail on critical/major findings or a low rating
```

## GitHub Action

**1. Add a Claude credential to the target repository** under *Settings → Secrets and variables → Actions*. Use one of these:

- `CLAUDE_CODE_OAUTH_TOKEN`: run `claude setup-token` locally. Reviews are billed to your Claude subscription.
- `ANTHROPIC_API_KEY`: an API key from the Claude Console.

**2. Add the workflow.** Copy [`examples/claude-review.yml`](examples/claude-review.yml) to `.github/workflows/claude-review.yml` in the target repository:

```yaml
name: Claude Code review
on:
  pull_request:
    types: [opened, synchronize, reopened, ready_for_review]
concurrency:
  group: claude-review-${{ github.event.pull_request.number }}
  cancel-in-progress: true
permissions:
  contents: read
  pull-requests: write
jobs:
  review:
    name: Claude Code review
    runs-on: ubuntu-latest
    timeout-minutes: 30
    steps:
      - uses: C-Hipple/simple-reviewer@main
        with:
          claude-code-oauth-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
```

**3. Make it block merges.** Open a PR so the check runs once. Then go to *Settings → Rules → Rulesets* (or *Branches → Branch protection*), require status checks to pass, and add **Claude Code review**.

### What happens on each PR

- **When it runs**: on open, reopen, each push, and when a draft is marked ready. A draft passes without being reviewed. A new push cancels the review of the commit it replaces. To review again without pushing, re-run the job.
- **Inline comments**: a review (never an approval) with one comment per finding, tagged 🔴 critical, 🟠 major, 🟡 minor or ⚪ nit. Critical and major findings also show as error annotations on the check.
- **Summary comment**: one comment with the rating, the verdict and anything that couldn't go inline. Each push edits this comment in place, so new comments don't pile up. The same text goes into the job summary.
- **The gate**: the job fails when there is any critical or major finding, when the rating is below `min-rating`, or when the reviewer asks for changes. It also fails if the review can't run, so a broken setup can't let a PR through. Set `blocking: false` to only warn.

### Inputs

| Input | Default | Meaning |
| --- | --- | --- |
| `claude-code-oauth-token` / `anthropic-api-key` | | Claude credential (one is needed unless the runner is already logged in) |
| `github-token` | `github.token` | Needs `pull-requests: write` and `contents: read` |
| `min-rating` | `4` | Lowest rating that passes |
| `blocking` | `true` | `false` turns failures into warnings |
| `model` / `effort` | `claude-opus-5-5` / `high` | Any model name; `low` … `max` |
| `max-budget-usd` | | Spending cap per review |
| `timeout-minutes` | `20` | Kill a review that runs longer |
| `instructions` | | Extra guidance added to the reviewer prompt |
| `review-drafts` | `false` | Also review draft PRs |
| `checkout` | `true` | `false` reviews from the diff alone |
| `pr-number` | | PR to review on non-`pull_request` triggers such as `workflow_dispatch` |
| `claude-version` | `latest` | Claude Code version to install if the runner has none. Any other value always installs that version |

Outputs: `rating`, `verdict`, `passed`, `cost-usd`, `summary-url`.

### Posting under your own name

With the default token, comments come from `github-actions[bot]`. To post under your own name and avatar, use a GitHub App token:

1. Create a GitHub App, or reuse the one from the server setup below. It needs these repository permissions: *Pull requests: Read and write*, *Contents: Read*. It doesn't need a webhook. The app's name is the name reviews appear under.
2. Install it on the repository.
3. Add the App ID as an Actions **variable**, `REVIEWER_APP_ID`. Add a private key as a **secret**, `REVIEWER_APP_PRIVATE_KEY`.
4. Mint a token in the job and pass it to the action:

```yaml
    steps:
      - uses: actions/create-github-app-token@v2
        id: app-token
        with:
          app-id: ${{ vars.REVIEWER_APP_ID }}
          private-key: ${{ secrets.REVIEWER_APP_PRIVATE_KEY }}
      - uses: C-Hipple/simple-reviewer@main
        with:
          github-token: ${{ steps.app-token.outputs.token }}
          claude-code-oauth-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
```

The check itself still runs as the workflow job. On PRs that already have a `github-actions[bot]` summary, the first run under the App posts a new summary, because the App can't edit the old one.

### Using your own machine's Claude login

Register your machine as a [self-hosted runner](https://docs.github.com/actions/hosting-your-own-runners) and set `runs-on: self-hosted`. Leave both credential inputs empty. The action finds the `claude` already on `PATH` and uses its login.

### Pull requests from forks

GitHub doesn't give secrets or a write token to `pull_request` workflows triggered from forks, so the review can't run there. If you need fork reviews, trigger on `pull_request_target` instead. That event runs with secrets and a write token. This action never runs code from the PR: it only checks the PR out as files for Claude to read, with no shell. But you take on prompt-injection risk from every outside contributor, so pin the action to a commit SHA.

## Running as a GitHub App server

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

### What a review looks like

- **When it runs**: on `opened`, `reopened`, `ready_for_review` and each new push (`synchronize`). Drafts are skipped. If several pushes land while a review is queued, only the newest commit is reviewed. An owner, member or collaborator can comment `/review` on a PR to run it again; this also works on drafts.
- **How**: the server checks out the PR head commit. It runs `claude -p` in that checkout with a line-numbered copy of the diff and a JSON schema for the answer. Claude can read the surrounding code, callers and tests.
- **Rating**: from 1 to 5. 5 means ready to merge, 4 means only nits, 3 means it should be fixed before merging, 2 means significant problems, and 1 means broken or unsafe.
- **Inline comments**: each one is tagged 🔴 critical, 🟠 major, 🟡 minor or ⚪ nit, and may include a ```` ```suggestion ```` block. A comment on a line outside the diff goes in the review body instead.
- **Approval**: the PR is approved when Claude's verdict is "approve", the rating is at least `APPROVE_MIN_RATING` (default 4), and no comment is critical or major. Otherwise the review is a plain comment. The app never sends "request changes", so it never blocks a merge by itself. If a later push gets a non-approving review, the app dismisses its own earlier approval.

### Configuration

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
| `CLAUDE_MODEL` | `claude-opus-5-5` | e.g. `opus`, `sonnet`, or a full model name |
| `CLAUDE_EFFORT` | `high` | `low`, `medium`, `high`, `xhigh` or `max` |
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

The PR is untrusted input, and Claude reads it under your Claude credential. These measures limit the risk:

- Claude Code runs in `--restricted` mode with only the `Read`, `Grep` and `Glob` tools. It has no shell, no network tools, no MCP servers, and no edits. User, project and local settings are ignored, so a PR can't add hooks through `.claude/settings.json`. File access is limited to the checkout.
- The checkout uses no global git config, filters, hooks or LFS. Symlinks are checked out as plain files, so a PR can't point Claude at files outside the repository.
- GitHub credentials, Actions runtime tokens and action inputs (`GITHUB_*`, `ACTIONS_*`, `INPUT_*`, `REVIEWER_*` variables) are not passed to Claude.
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

Code layout: `action.yml` + `src/action.ts` (the GitHub Action), `src/server.ts` (HTTP routes, dashboard), `src/webhooks.ts` (signature check and event routing), `src/reviewer.ts` (the review pipeline), `src/claude.ts` (prompt, schema, CLI invocation), `src/diff.ts` (diff parsing and line numbering), `src/review.ts` (comment placement, approval decision, review text), `src/github.ts` (App auth and REST calls; the Action uses the same client with `GITHUB_TOKEN`), `src/setup.ts` (app-creation flow).
