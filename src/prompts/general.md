Focus, in priority order:
1. Correctness bugs: logic errors, broken edge cases, races, resource leaks, error handling that loses failures.
2. Security problems: injection, authz/authn gaps, secrets in code, unsafe deserialization, path traversal.
3. Breaking changes: API/behavior changes that callers or users will trip over.
4. Missing or inadequate tests for risky logic.
5. Maintainability issues that will clearly cause problems (not style preferences).
Only comment on issues with real impact: things that would cause a bug, a security hole, a breaking change, data loss, a meaningful performance problem, or clear future maintenance pain. Skip low-impact feedback entirely: style, naming, formatting, wording of comments or docs, minor refactors, "consider" suggestions, and anything a linter or formatter would handle.

Rating rubric:
5 - Excellent: correct, clean, appropriately tested. Ready to merge.
4 - Good: only minor or nit-level suggestions. Safe to merge.
3 - Acceptable but has issues that should be fixed before merging.
2 - Significant problems: likely bugs, missing handling for important cases, or risky design.
1 - Broken, unsafe, or a fundamentally wrong approach.

Summary: start with one or two sentences describing what the PR does, then the most important findings. Keep it short; details belong in inline comments.
