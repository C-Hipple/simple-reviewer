# simple-reviewer

Reviews pull requests with Claude Code, or with [Hermes Agent](https://github.com/NousResearch/hermes-agent) and any model on [OpenRouter](https://openrouter.ai). It posts inline comments and a summary with a rating out of 5. When the review finds blocking problems, it fails a CI check, so a required check keeps the PR from merging (the same flow as Greptile or CodeRabbit).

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

### Reviewing with OpenRouter (Hermes Agent)

Set `agent: hermes` to review with [Hermes Agent](https://github.com/NousResearch/hermes-agent) instead of Claude Code. Hermes calls the model through OpenRouter, so any model OpenRouter serves can do the review. The action installs Hermes from PyPI (and Python 3.13 if the runner has no Python 3.11–3.14).

1. Add an OpenRouter API key as the secret `OPENROUTER_API_KEY`.
2. Optionally, add repository **variables** (*Settings → Secrets and variables → Actions → Variables*) to pick the agent and model without editing the workflow: `REVIEWER_AGENT` (`claude` or `hermes`) and `REVIEWER_MODEL` (an OpenRouter slug such as `anthropic/claude-opus-5.5`, `openai/gpt-5.5` or `google/gemini-3.6-flash` for Hermes; a Claude model for Claude Code).
3. Pass them to the action:

```yaml
      - uses: C-Hipple/simple-reviewer@main
        with:
          agent: ${{ vars.REVIEWER_AGENT || 'claude' }}
          model: ${{ vars.REVIEWER_MODEL }}   # empty = the agent's default
          openrouter-api-key: ${{ secrets.OPENROUTER_API_KEY }}
          claude-code-oauth-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
```

Everything else works the same: inline comments, the summary, the gate and the outputs. Comments and the summary are titled "Hermes" instead of "Claude Code". With Hermes, `effort` is passed on as the reasoning effort where OpenRouter supports it for the model, and `max-budget-usd` is ignored (use `timeout-minutes` and an OpenRouter credit limit on the key instead). The job's check name comes from your workflow, so a required check keeps working when you switch agents.

### What happens on each PR

- **When it runs**: on open, reopen, each push, and when a draft is marked ready. A draft passes without being reviewed. A new push cancels the review of the commit it replaces. To review again without pushing, re-run the job.
- **Inline comments**: a review (never an approval) with one comment per finding, tagged 🔴 critical, 🟠 major, 🟡 minor or ⚪ nit. Critical and major findings also show as error annotations on the check.
- **Summary comment**: one comment with the rating, the verdict and anything that couldn't go inline. Each push edits this comment in place, so new comments don't pile up. The same text goes into the job summary.
- **The gate**: the job fails when there is any critical or major finding, when the rating is below `min-rating`, or when the reviewer asks for changes. It also fails if the review can't run, so a broken setup can't let a PR through. Set `blocking: false` to only warn.

### Inputs

| Input | Default | Meaning |
| --- | --- | --- |
| `agent` | `claude` | `claude` (Claude Code) or `hermes` (Hermes Agent on OpenRouter) |
| `claude-code-oauth-token` / `anthropic-api-key` | | Claude credential for `agent: claude` (one is needed unless the runner is already logged in) |
| `openrouter-api-key` | | OpenRouter key, needed for `agent: hermes` |
| `github-token` | `github.token` | Needs `pull-requests: write` and `contents: read` |
| `min-rating` | `4` | Lowest rating that passes |
| `blocking` | `true` | `false` turns failures into warnings |
| `model` | `claude-opus-5-5` (claude), `anthropic/claude-opus-5.5` (hermes) | A Claude model name, or an OpenRouter model slug for Hermes |
| `effort` | `high` | `low` … `max` |
| `max-budget-usd` | | Spending cap per review (Claude Code only) |
| `timeout-minutes` | `20` | Kill a review that runs longer |
| `instructions` | | Extra guidance added to the reviewer prompt |
| `review-drafts` | `false` | Also review draft PRs |
| `checkout` | `true` | `false` reviews from the diff alone |
| `pr-number` | | PR to review on non-`pull_request` triggers such as `workflow_dispatch` |
| `claude-version` | `latest` | Claude Code version to install if the runner has none. Any other value always installs that version |
| `hermes-version` | `latest` | Hermes Agent version to install from PyPI if the runner has none. Any other value always installs that version |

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

Register your machine as a [self-hosted runner](https://docs.github.com/actions/hosting-your-own-runners) and set `runs-on: self-hosted`. Leave both credential inputs empty. The action finds the `claude` already on `PATH` and uses its login. Prebuilt binaries cover Linux and macOS on x64 and arm64; on other machines the action builds the reviewer with cargo (see [How the binary gets to the runner](#how-the-binary-gets-to-the-runner)).

### Pull requests from forks

GitHub doesn't give secrets or a write token to `pull_request` workflows triggered from forks, so the review can't run there. If you need fork reviews, trigger on `pull_request_target` instead. That event runs with secrets and a write token. This action never runs code from the PR: it only checks the PR out as files for Claude to read, with no shell. But you take on prompt-injection risk from every outside contributor, so pin the action to a commit SHA.

## Security notes

The PR is untrusted input, and Claude reads it under your Claude credential. These measures limit the risk:

- Claude Code runs in `--restricted` mode with only the `Read`, `Grep` and `Glob` tools. It has no shell, no network tools, no MCP servers, and no edits. User, project and local settings are ignored, so a PR can't add hooks through `.claude/settings.json`. File access is limited to the checkout.
- The checkout uses no global git config, filters, hooks or LFS. Symlinks are checked out as plain files, so a PR can't point Claude at files outside the repository.
- GitHub credentials, Actions runtime tokens and action inputs (`GITHUB_*`, `ACTIONS_*`, `INPUT_*`, `REVIEWER_*` variables) are not passed to Claude.
- With `agent: hermes`, Hermes gets only its `file` toolset (read, search, write, patch: no terminal, web, browser or code execution), a fresh throwaway home (no user config, memory, skills, plugins or MCP servers), and `--ignore-rules`, so `AGENTS.md` and similar files in the PR aren't loaded as instructions. Writes are confined to the checkout, which is deleted after the run. Hermes's file tools can **read** outside the checkout (it does block reading process environments under `/proc`), so don't run `actions/checkout` with persisted credentials earlier in the same job. Anthropic credentials are not passed to Hermes.
- The GitHub token and the Claude/OpenRouter keys are redacted from anything the reviewer writes before it is posted.
- Prompt injection is still possible: a PR can contain text meant to talk the reviewer into approving. The prompt tells Claude to treat PR content as data and flag such attempts.
- On a public repository, every PR that can run the workflow starts a review billed to your Claude credential.

## How the binary gets to the runner

The reviewer is a single Rust binary, and the action doesn't compile it on each run. `scripts/install.sh` downloads the prebuilt binary for the runner (Linux x64 or arm64, macOS x64 or arm64) from this repository's GitHub release for the version in `Cargo.toml`, which takes a second or two. It only uses a release built from exactly the action's own source: it compares a hash of `src/`, `Cargo.toml` and `Cargo.lock` with the one stored in the release. When there is no matching release (a commit between releases, a fork with its own changes, or another platform), it builds the binary from source with cargo, which adds about a minute, and installs Rust first if the runner has none. Self-hosted runners keep the binary in their tool cache between jobs.

Use `@main` to follow along, or pin a release tag such as `C-Hipple/simple-reviewer@v0.2.0`.

## Development

```sh
cargo test                        # unit tests, and end-to-end tests of the binary (fake GitHub API, fake claude and hermes CLIs, real git)
cargo clippy --all-targets
cargo fmt
```

**Releasing.** A PR that changes `src/` or `Cargo.*` must also bump `version` in `Cargo.toml` (CI checks this). When it merges, the Release workflow builds the binaries and publishes release `v<version>` with them. If a change lands without a bump, that workflow fails, and the action builds from source until the next bump. Releases carry build provenance: `gh attestation verify simple-reviewer-<target>.tar.gz -R C-Hipple/simple-reviewer`.

Code layout: `action.yml` + `scripts/install.sh` (fetches or builds the binary), `src/action.rs` (the entry point), `src/claude.rs` (prompt, schema, Claude Code invocation and output parsing), `src/hermes.rs` (Hermes Agent invocation and output parsing), `src/diff.rs` (diff parsing and line numbering), `src/review.rs` (comment placement, merge gate, review text), `src/github.rs` (REST calls), `src/git.rs` (sandboxed checkout), `src/process.rs` (running a CLI with a timeout).
