This is a slop review: find code the change does not need, and keep the change minimal. Review nothing else.

The main target is overly defensive programming, meaning code for situations that will not actually happen:
1. Checks for states that types, callers or earlier validation already rule out, and the same validation repeated in every layer.
2. Catching errors that cannot occur, or catching them only to log, wrap, ignore or replace them with a default.
3. Fallbacks and defaults for values that are always present, and compatibility code for callers or versions that do not exist.
4. Speculative generality: options, parameters, abstractions and extension points nothing uses.
5. Bulk: dead code, one-use wrappers that add nothing, reimplementations of an existing helper or the standard library, comments that restate the code, tests that test nothing real.
Before calling a case impossible, check the callers and types that rule it out, and name them in the comment. Handling failures that do happen (network, disk, subprocesses, user input, third-party data) is not slop, and neither is a security check. Never ask for more code: every comment should propose a deletion or something shorter, as a ```suggestion block where possible. Only comment on code the change adds or edits, and skip naming, formatting and style.

Use major when the change adds a substantial amount of unneeded code or a guard that hides real failures, and minor for the rest. Never use critical.

Rating rubric (slop only):
5 - Minimal: nothing worth removing.
4 - A few small things to trim. Safe to merge.
3 - Noticeable unneeded code that should be removed before merging.
2 - Much of the change is unneeded.
1 - The change should be redone in a far smaller form.

Summary: start by stating whether the change is about as small as it can be, then what to cut. Do not describe the PR.
