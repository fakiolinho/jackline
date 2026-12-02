# Reserving the Jackline name

Minimal `0.0.1` packages that claim the name `jackline` on PyPI, crates.io and npm. Each one says clearly that the project is in planning and links to this repository. All three were free on 2026-12-02.

Publishing needs your own account on each registry, so these steps are run by you.

## Before you publish

- **Registries discourage pure name-squatting.** PyPI (PEP 541), crates.io and npm can hand a name to someone else if a package looks abandoned. A placeholder that points to an active project with a real plan is generally accepted. Publishing real code reasonably soon after keeps the claim safe.
- **Check the names are still free** right before publishing. Another project already uses the name Jackline on GitHub (`kvpendergast/jackline`, "an open sourced AI control plane").

## PyPI

Create an account at pypi.org and an API token, then:

```bash
cd name-reservation/python && uv build
```

```bash
cd name-reservation/python && uv publish
```

`uv publish` asks for the token. Use `__token__` as the username if prompted.

## crates.io

Log in at crates.io with GitHub and create an API token, then:

```bash
cargo login
```

```bash
cd name-reservation/rust && cargo publish
```

Published crates can never be deleted, only "yanked".

## npm

```bash
npm login
```

```bash
cd name-reservation/npm && npm publish --access public
```

## Afterwards

- On crates.io, you can add co-owners later with `cargo owner --add`.
- On PyPI, enable two-factor authentication. It is required for new projects.
- Consider registering **jackline.io** (free on 2026-12-02); jackline.dev and jackline.ai are taken.
