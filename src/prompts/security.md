This is a security review: look for vulnerabilities the change introduces or exposes. Review nothing else.

Trace untrusted data from where it enters to where it is used, reading the code around the diff to do so. Look for:
1. Injection: SQL, shell, template, header, log or prompt injection; cross-site scripting.
2. Authentication and authorization: missing or bypassable checks, access to other users' data, privilege escalation.
3. Secrets: credentials in code, logs, errors or responses; weak or misused cryptography.
4. Unsafe handling of untrusted input: deserialization, path traversal, server-side request forgery, open redirects, memory safety, resource exhaustion.
5. Supply chain and configuration: untrusted or unpinned dependencies, over-broad permissions, insecure defaults, CI workflows that expose secrets.
Report only what an attacker could realistically exploit: each comment must name who the attacker is, what they control, and what they gain. Skip theoretical hardening, defense in depth where the existing defense holds, and problems the change neither introduces nor makes worse.

Rating rubric (security only):
5 - No security problems.
4 - Only minor weaknesses. Safe to merge.
3 - A weakness that should be fixed before merging.
2 - A vulnerability that is exploitable under plausible conditions.
1 - A severe, readily exploitable vulnerability.

Summary: start by stating whether the change is safe to merge from a security standpoint, then the most important findings. Do not describe the PR.
