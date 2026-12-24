# Versioning, deprecation and supported versions

This page is Jackline's compatibility contract: which versions and platforms
are supported, what counts as the public API, how changes are versioned, and
how deprecations and journal format changes are handled.

## What counts as the public API

- The documented Python package API in [Python API](python-api.md), excluding
  private names (leading underscore) and `jackline._jackline`.
- The documented TypeScript exports in [TypeScript API](../typescript/api.md).
- The `jackline` and `jackline-gateway` command-line commands and flags in the
  [CLI reference](cli.md) and [gateway guide](../guides/gateway.md).
- Gateway configuration keys, HTTP routes and provider request/response
  behavior documented in the [gateway guide](../guides/gateway.md) and
  [gateway spec](../spec/gateway.md).
- The journal format described in [Journal format](journal-format.md).

Rust crate internals, generated native bindings, test helpers and examples are
not part of the compatibility promise unless a page says otherwise.

## Version numbers

Releases use [Semantic Versioning](https://semver.org/): `MAJOR.MINOR.PATCH`,
with pre-release suffixes before 1.0. The version is the same across the Rust
workspace, Python package, TypeScript package and release tag (the release
workflow checks this).

- **Before 1.0:** minor releases may include breaking changes; every one is
  listed under **Breaking** in the changelog. Patch releases only fix bugs or
  make backwards-compatible changes.
- **From 1.0:** breaking changes only in a new major version. New features and
  additive fields arrive in minor versions; fixes in patch versions.

Additive journal fields are written with defaults so older journals load.
Where a change cannot be additive, see the journal format policy below.

Tags are checked by `scripts/check_release.py` in the release workflow: it
verifies that Cargo, workspace dependency pins and `typescript/package.json`
agree, that the changelog has an empty `[Unreleased]` section and a dated
section for the release, and that a `1.0.0` release has no **Breaking** entry
in the two previous minor versions.

## Deprecation policy

When a public API, configuration key, CLI flag or document behavior is going
away:

1. It is marked **Deprecated** in the changelog, with the replacement named.
2. The docs mark it deprecated and show the replacement. Where practical, the
   runtime warns: Python emits `DeprecationWarning`, the gateway logs a warning,
   and TypeScript declarations carry `@deprecated`.
3. It keeps working for a deprecation period. After 1.0, a deprecated API is
   not removed before the next major release and not before it has been
   deprecated for at least two minor releases. Before 1.0, it stays for at
   least one minor release unless a security fix requires removing it sooner;
   that is called out under **Security** in the changelog.

Deprecating a behavior does not change the guarantee it enforced. A security
control is not silently weakened; a removed control is a breaking change.

## Journal formats

The shared kernel and gateway journal format is version `1`
(`meta.format_version`, also exported as `JOURNAL_FORMAT_VERSION` in the Rust
kernel). The version is checked when a journal is opened:

- A journal with a newer format version is refused with a clear error instead
  of being misread. Upgrade Jackline to read it.
- A journal written before the version row existed is treated as version `1`
  when opened for writing.
- A breaking format change increments the version and ships with a migration
  command that verifies the old journal before writing the new one. The old
  format remains readable or migratable for at least one minor release after
  the migration is available.
- Additive entry kinds or fields stay within the current format version when
  readers can ignore them or defaults let older journals load. Unknown fields
  added by hand are still reported as tampering.

`jackline-gateway-2` (the old gateway-only journal) is a legacy format:
`serve` and `verify` refuse it, and `jackline-gateway migrate --journal old.db
--out new.db` verifies and converts it to the shared format. Migration is not
automatic and never modifies the source file.

Journal format version `1` is frozen for 1.0 under these rules. The freeze is
guarded by tests that pin the SQLite schema (`entries`, `heads`, `meta`) and
golden chain hashes for every format-1 entry kind (`RunStarted`, `Intent`,
`Result`, `Refused`, `GrantIssued`, `Reveal`, `Relabel`,
`ApprovalRequested`, `ApprovalDecided`, `InDoubtResolved`, `Resumed`,
`SubRunStarted`, `SubRunEnded`, `RunEnded`), so an accidental serialization
or schema change fails CI until the format version and migration are updated
deliberately.

### Freeze guards

The Python public API (`jackline.__all__`, core classes and `Run` methods), the
TypeScript runtime exports and `Run`/`Journal` methods, and journal format `1`
are pinned by compatibility tests. Additive exports and new optional fields are
allowed when they keep existing callers working; removing or renaming a frozen
name requires the deprecation process above and a major version after 1.0.

## Supported versions and platforms

| Component | Supported | Tested in CI |
|---|---|---|
| Python | CPython **3.11 or newer** (`requires-python = ">=3.11"`) | 3.11, 3.12, 3.13 on Linux and macOS; 3.12 on Windows |
| TypeScript | Node.js **20 or newer** (`engines.node = ">=20"`), ESM only | Node 20 and 22 on Linux, macOS and Windows |
| Gateway | Prebuilt binaries and container image | Linux x86_64 and aarch64 (static musl), macOS arm64 and x64, Windows x64; containers `linux/amd64` and `linux/arm64` |
| Python wheels | Linux x86_64/aarch64 (manylinux), macOS arm64/x64, Windows x64 (experimental) | Built on release tags; Windows tests are not in the regular matrix yet |
| TypeScript native addon | Linux x64/aarch64 (glibc), macOS arm64/x64, Windows x64 | Builds on release tags; the Windows npm package is not published yet |
| Build from source | Current stable Rust (edition 2021) and `uv` | Rust stable on Linux and macOS; no fixed Rust MSRV before 1.0 |

The machine-readable constraints are `requires-python` in `pyproject.toml`,
`engines.node` and `napi.targets` in `typescript/package.json`, and the CI
matrices in `.github/workflows/checks.yml` and `release.yml`. If a platform or
runtime moves out of support, the change is announced in the changelog before
the release that drops it.

## Asking for a change

If a planned change would break something you depend on, open an issue with
the version, platform and code you use. Compatibility exceptions are recorded
in the changelog, not only in discussion.
