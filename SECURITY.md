# Security policy

Jackline exists to enforce limits on AI agents, so a way around those limits is a security vulnerability. Examples:

- a run spends more than its budget, beyond the documented conditions in the [guarantees](docs/spec/guarantees.md) (spec G2);
- a tool is called without a capability that allows it, or with arguments outside its constraints;
- data labelled untrusted or secret reaches a tool the policy forbids it from reaching;
- an approval is reused for a different call, or a model-written summary is shown to an approver;
- a journal edit that the hash chain is documented to catch goes unnoticed (the [journal format](https://fakiolinho.github.io/jackline/reference/journal-format/) page lists what it does and doesn't cover: it's tamper-evident against casual edits, not a signature);
- an irreversible call is re-run automatically on resume.

## Reporting a vulnerability

**Please don't open a public issue.** Report it privately through GitHub: go to the repository's [Security tab](https://github.com/fakiolinho/jackline/security/advisories/new) and choose "Report a vulnerability".

Please include:

- what the problem is and which guarantee it breaks;
- a minimal reproduction (an agent using `jackline.mock` is ideal);
- the Jackline version, Python version and operating system.

## What happens next

- We aim to acknowledge reports within 3 working days.
- We'll confirm the problem, agree on a disclosure timeline with you (normally within 90 days), and keep you informed.
- Fixes are released as a new version with a GitHub security advisory. We credit reporters unless they prefer not to be named.

## Supported versions

Jackline is pre-1.0. Only the latest release gets security fixes.

## Known limits that are not vulnerabilities

Some things Jackline doesn't promise, by design. These are documented in the [security model](https://fakiolinho.github.io/jackline/security-model/):

- **It's a library.** It can't stop your own code from calling an API directly instead of through Jackline (spec N1).
- **Wrong declarations aren't caught.** Guarantees assume a tool's declared effect and cost are true, and that the price table is right.
- **Strict labels are conservative.** Refusing legitimate work is a usability problem, not a security one.
