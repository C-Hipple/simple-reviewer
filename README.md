# simple-reviewer

<img src="assets/icon.png" alt="simple-review icon: a checkmark between code brackets" width="128">

Reviews pull requests with Claude Code, or with its own built-in agent harness, which calls the Claude API or any model on [OpenRouter](https://openrouter.ai) directly. It posts inline comments and a summary with a rating out of 5. When the review finds blocking problems, it fails a CI check, so a required check keeps the PR from merging (the same flow as Greptile or CodeRabbit).

It runs inside the target repository's own CI as a GitHub Action. There is no server to host.

```
pull_request ──▶ Actions job ──▶ checkout of PR head ──▶ claude -p (read-only)
                                                          or the built-in agent (API + read-only tools)
                                                              │
   PR ◀── inline comments + one summary comment (★ rating) ◀──┤
   check ◀── ✅ pass  /  ❌ fail on critical/major findings or a low rating
```

## GitHub Action

**1. Add a Claude credential to the target repository** under *Settings → Secrets and variables → Actions*. Use one of these:

- `CLAUDE_CODE_OAUTH_TOKEN`: run `claude setup-token` locally. Reviews are billed to your Claude subscription.
- `ANTHROPIC_API_KEY`: an API key from the Claude Console.

**2. Add the workflow.** Copy [`examples/simple-review.yml`](examples/simple-review.yml) to `.github/workflows/simple-review.yml` in the target repository:

```yaml
name: simple-review
on:
  pull_request:
    types: [opened, synchronize, reopened, ready_for_review]
concurrency:
  group: simple-review-${{ github.event.pull_request.number }}
  cancel-in-progress: true
permissions:
  contents: read
  pull-requests: write
jobs:
  review:
    name: simple-review
    runs-on: ubuntu-latest
    timeout-minutes: 30
    steps:
      - uses: C-Hipple/simple-reviewer@main
        with:
          claude-code-oauth-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
```

**3. Make it block merges.** Open a PR so the check runs once. Then go to *Settings → Rules → Rulesets* (or *Branches → Branch protection*), require status checks to pass, and add **simple-review**.

### Choosing the reviews

By default one general review runs. Set `reviews` to run more, each as its own agent with its own prompt:

| Review | What it checks |
| --- | --- |
| `general` | Bugs, security, breaking changes, missing tests |
| `architecture` | Whether the change is in line with the project's structure: placement, boundaries, existing patterns, reuse |
| `security` | Vulnerabilities the change introduces that an attacker could realistically exploit |
| `slop` | Code the change doesn't need, above all defensive code for things that won't happen. It aims to keep the change minimal |

Name the ones you want (`reviews: general, security`), or configure each one with YAML:

```yaml
      - uses: C-Hipple/simple-reviewer@main
        with:
          claude-code-oauth-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
          instructions: This is a multi-tenant billing service.   # every review gets this
          reviews: |
            general:
            architecture:
              instructions: HTTP handlers stay thin; business logic belongs in services/.
            security:
              effort: max
              min-rating: 5
            slop:
              model: sonnet
              blocking: false
```

A review can set `model`, `effort`, `instructions`, `min-rating`, `blocking` and `max-budget-usd`. Its `instructions` are added to the action's; the others replace the action's input of the same name. The agent, provider credentials and timeout are shared.

The reviews run at the same time, and each is told what the others cover so they don't report the same problem. The results are joined: one summary comment with a section per review, and one set of inline comments, each marked with the review it came from. The overall rating is the lowest one. The check fails when any review with `blocking: true` fails its gate, or when any review can't run. Each review is billed separately, so four reviews cost roughly four times as much as one.

### The built-in agent

Set `agent: builtin` to review without Claude Code. The action then runs its own agent harness: it calls the model's API directly, gives the model three read-only tools of its own (`Read`, `Grep` and `Glob`, confined to the checkout), and takes the review from a `submit_review` tool whose input is the review. Claude Code stays the default; the built-in agent is for specialized reviews you want full control over (the prompt, the tools, the loop, the model and provider).

It runs on one of two providers:

- **The Claude API** (`provider: anthropic`): add an API key from the Claude Console as the secret `ANTHROPIC_API_KEY`. A `claude setup-token` OAuth token only works with Claude Code. The default model is `claude-opus-5-5`.
- **OpenRouter** (`provider: openrouter`): add an OpenRouter key as the secret `OPENROUTER_API_KEY`. Any OpenRouter model that supports tool calling works; the default is `anthropic/claude-opus-5.5`.

You rarely need to set `provider`: an OpenRouter slug (`vendor/model`) means OpenRouter, any other model name means the Claude API, and with no model the provider is whichever key you passed. To pick the agent and model without editing the workflow, add repository **variables** (*Settings → Secrets and variables → Actions → Variables*) `REVIEWER_AGENT` (`claude` or `builtin`) and `REVIEWER_MODEL`, and pass them in:

```yaml
      - uses: C-Hipple/simple-reviewer@main
        with:
          agent: ${{ vars.REVIEWER_AGENT || 'claude' }}
          model: ${{ vars.REVIEWER_MODEL }}   # empty = the agent's default
          anthropic-api-key: ${{ secrets.ANTHROPIC_API_KEY }}
          openrouter-api-key: ${{ secrets.OPENROUTER_API_KEY }}
          claude-code-oauth-token: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}
```

Everything else works the same: inline comments, the summary, the gate and the outputs. Comments and the summary are titled with the model's name instead of "Claude Code". The job's check name comes from your workflow, so a required check keeps working when you switch agents.

How it runs:

- **Effort** is sent as the Claude API's `output_config.effort` (with adaptive thinking) or as OpenRouter's `reasoning.effort`.
- **Limits**: `timeout-minutes` ends the review. After 60 model turns, or once the cost reaches `max-budget-usd`, the model is told to submit what it has, and gets two more turns to do so.
- **Cost** (`cost-usd`): OpenRouter reports it. For the Claude API it is estimated from list prices and the token counts, including cache reads and writes; it is left out for models without a known price.
- **Caching and retries**: the conversation is only ever appended to, and the prompt cache is on (for Claude models on OpenRouter too), so each turn re-reads earlier turns from the cache. Rate limits, overloads, server errors and dropped connections are retried with backoff.
- **Refusals**: on Claude models that support it, a request that Anthropic's safety classifiers decline is re-run on the fallback model Anthropic recommends (`fallbacks: "default"`), so a false positive on security-sensitive code doesn't fail the review.
- **Proxies**: set `ANTHROPIC_BASE_URL` or `OPENROUTER_BASE_URL` in the job's `env` to send requests through a gateway.

`agent: hermes` from earlier versions still works. It now means the built-in agent on OpenRouter and logs a deprecation warning; Hermes itself is no longer installed.

### What happens on each PR

- **When it runs**: on open, reopen, each push, and when a draft is marked ready. A draft passes without being reviewed. A new push cancels the review of the commit it replaces. To review again without pushing, re-run the job.
- **Inline comments**: a review (never an approval) with one comment per finding, tagged 🔴 critical, 🟠 major, 🟡 minor or ⚪ nit. Critical and major findings also show as error annotations on the check.
- **Summary comment**: one comment with the rating, the verdict, each review's findings and anything that couldn't go inline. Each push edits this comment in place, so new comments don't pile up. The same text goes into the job summary.
- **The gate**: the job fails when there is any critical or major finding, when the rating is below `min-rating`, or when the reviewer asks for changes. It also fails if the review can't run, so a broken setup can't let a PR through. Set `blocking: false` to only warn.

### Inputs

| Input | Default | Meaning |
| --- | --- | --- |
| `reviews` | `general` | Which reviews to run, and their settings (see [Choosing the reviews](#choosing-the-reviews)) |
| `agent` | `claude` | `claude` (Claude Code) or `builtin` (the built-in agent) |
| `provider` | inferred | Where the built-in agent's model runs: `anthropic` or `openrouter` (see [The built-in agent](#the-built-in-agent)) |
| `claude-code-oauth-token` / `anthropic-api-key` | | Claude credential for `agent: claude` (one is needed unless the runner is already logged in). The built-in agent needs `anthropic-api-key` for `provider: anthropic` |
| `openrouter-api-key` | | OpenRouter key, needed for the built-in agent with `provider: openrouter` |
| `github-token` | `github.token` | Needs `pull-requests: write` and `contents: read` |
| `min-rating` | `4` | Lowest rating that passes, for each review |
| `blocking` | `true` | `false` turns failures into warnings |
| `model` | `claude-opus-5-5` (`anthropic/claude-opus-5.5` on OpenRouter) | A Claude model name, or an OpenRouter model slug for the built-in agent |
| `effort` | `high` | `low` … `max` |
| `max-budget-usd` | | Spending cap per review. The built-in agent asks the model to wrap up once the cost reaches it |
| `timeout-minutes` | `20` | Kill a review that runs longer. Applies to each review; they run at once |
| `instructions` | | Extra guidance added to the reviewer prompt |
| `review-drafts` | `false` | Also review draft PRs |
| `checkout` | `true` | `false` reviews from the diff alone |
| `pr-number` | | PR to review on non-`pull_request` triggers such as `workflow_dispatch` |
| `claude-version` | `latest` | Claude Code version to install if the runner has none. Any other value always installs that version |

Outputs: `rating` and `verdict` (the worst of the reviews, not set when one couldn't run), `passed`, `cost-usd` (all reviews together), `summary-url`.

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
- With `agent: builtin`, the model's only tools are the action's own `Read`, `Grep` and `Glob`. They read and never write, and every path is resolved (through `..` and symlinks) and refused unless it lands inside the checkout (or the action's file holding a diff too large to inline). Nothing runs code, and no files from the PR (such as `CLAUDE.md` or `AGENTS.md`) are loaded as instructions. Only the selected provider's key leaves the runner, in the request to that provider.
- The GitHub token and the Claude/OpenRouter keys are redacted from anything the reviewer writes before it is posted.
- The built-in agent's job log shows each tool call it makes, with the arguments escaped so that text from the PR can't inject workflow commands.
- Prompt injection is still possible: a PR can contain text meant to talk the reviewer into approving. The prompt tells Claude to treat PR content as data and flag such attempts.
- On a public repository, every PR that can run the workflow starts a review billed to your Claude credential.

## How the binary gets to the runner

The reviewer is a single Rust binary, and the action doesn't compile it on each run. `scripts/install.sh` downloads the prebuilt binary for the runner (Linux x64 or arm64, macOS x64 or arm64) from this repository's GitHub release for the version in `Cargo.toml`, which takes a second or two. It only uses a release built from exactly the action's own source: it compares a hash of `src/`, `Cargo.toml` and `Cargo.lock` with the one stored in the release. When there is no matching release (a commit between releases, a fork with its own changes, or another platform), it builds the binary from source with cargo, which adds about a minute, and installs Rust first if the runner has none. Self-hosted runners keep the binary in their tool cache between jobs.

Use `@main` to follow along, or pin a release tag such as `C-Hipple/simple-reviewer@v0.2.0`.

## Development

```sh
cargo test                        # unit tests, and end-to-end tests of the binary (fake GitHub API, fake claude CLI, fake Claude and OpenRouter APIs, real git)
cargo clippy --all-targets
cargo fmt
```

**Releasing.** A PR that changes `src/` or `Cargo.*` must also bump `version` in `Cargo.toml` (CI checks this). When it merges, the Release workflow builds the binaries and publishes release `v<version>` with them. If a change lands without a bump, that workflow fails, and the action builds from source until the next bump. Releases carry build provenance: `gh attestation verify simple-reviewer-<target>.tar.gz -R C-Hipple/simple-reviewer`.

Code layout: `action.yml` + `scripts/install.sh` (fetches or builds the binary), `src/action.rs` (the entry point), `src/kind.rs` and `src/prompts/` (the reviews and their prompts), `src/claude.rs` (user prompt, schema, Claude Code invocation and output parsing), `src/builtin.rs` (the review on the built-in agent harness), `src/harness/` (the agent harness: the tool loop in `mod.rs`, the Claude API and OpenRouter clients, the built-in tools), `src/diff.rs` (diff parsing and line numbering), `src/review.rs` (comment placement, merge gate, review text), `src/github.rs` (REST calls), `src/git.rs` (sandboxed checkout), `src/process.rs` (running a CLI with a timeout).

**Adding a review.** Write its prompt in `src/prompts/<name>.md` (what to look for, a rating rubric, what the summary says) and add an entry to `KINDS` in `src/kind.rs`. It is then available in `reviews`; add it to the table above and to the input's description in `action.yml`.

The harness is general: a task is a system prompt, a prompt, a set of tools (anything that implements `harness::tools::Tool`) and optionally a finish tool whose validated input is the task's result. To build another specialized reviewer, give it its own prompt, tools and finish schema, the way `src/builtin.rs` does for the review.
