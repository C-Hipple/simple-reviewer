# simple-reviewer

Reviews pull requests with Claude Code. It posts inline comments and a summary with a rating out of 5. When the review finds blocking problems, it fails a CI check, so a required check keeps the PR from merging (the same flow as Greptile or CodeRabbit).

It runs inside the target repository's own CI as a GitHub Action. There is no server to host.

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

1. Create a GitHub App. It needs these repository permissions: *Pull requests: Read and write*, *Contents: Read*. It doesn't need a webhook. The app's name is the name reviews appear under.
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

## Security notes

The PR is untrusted input, and Claude reads it under your Claude credential. These measures limit the risk:

- Claude Code runs in `--restricted` mode with only the `Read`, `Grep` and `Glob` tools. It has no shell, no network tools, no MCP servers, and no edits. User, project and local settings are ignored, so a PR can't add hooks through `.claude/settings.json`. File access is limited to the checkout.
- The checkout uses no global git config, filters, hooks or LFS. Symlinks are checked out as plain files, so a PR can't point Claude at files outside the repository.
- GitHub credentials, Actions runtime tokens and action inputs (`GITHUB_*`, `ACTIONS_*`, `INPUT_*`, `REVIEWER_*` variables) are not passed to Claude.
- Prompt injection is still possible: a PR can contain text meant to talk the reviewer into approving. The prompt tells Claude to treat PR content as data and flag such attempts.
- On a public repository, every PR that can run the workflow starts a review billed to your Claude credential.

## Development

```sh
npm install        # only dev tooling: TypeScript and Node types
npm test           # unit tests and an end-to-end test of the action (fake GitHub API, fake claude binary, real git)
npm run typecheck
```

Code layout: `action.yml` + `src/action.ts` (the action entry point), `src/claude.ts` (prompt, schema, CLI invocation), `src/diff.ts` (diff parsing and line numbering), `src/review.ts` (comment placement, merge gate, review text), `src/github.ts` (REST calls), `src/git.ts` (sandboxed checkout).
