# Releasing Jackline

Releases are cut by pushing a version tag. Everything after that is automated by [.github/workflows/release.yml](.github/workflows/release.yml).

## Where releases go

GitHub Packages has no Python registry, so the Python release is published in three places on GitHub, and to PyPI. The TypeScript package goes to npmjs.org and the Rust crates to crates.io. The three public registries each publish only once the owner has done the one-time setup below (done for PyPI and crates.io; npm is still pending):

| What | Where | Install |
|---|---|---|
| Wheels for Linux (x86_64, aarch64), macOS (arm64, x86_64) and Windows (x64), plus a source archive, SBOMs (SPDX and CycloneDX), `SHA256SUMS` and build provenance | [GitHub Releases](https://github.com/fakiolinho/jackline/releases) | download, or use the index below |
| A pip package index that points at those wheels, with hashes | GitHub Pages: `https://fakiolinho.github.io/jackline/simple/` | `pip install jackline --index-url https://fakiolinho.github.io/jackline/simple/` |
| A container image with the `jackline` CLI (linux/amd64 and linux/arm64) | [GitHub Container Registry](https://github.com/fakiolinho/jackline/pkgs/container/jackline) | `docker pull ghcr.io/fakiolinho/jackline:<version>` |
| The Python wheels and source archive | [PyPI](https://pypi.org/project/jackline/) | `pip install jackline` |
| The Rust crates `jackline-budget`, `jackline-policy`, `jackline-core` and `jackline-journal` | [crates.io](https://crates.io/crates/jackline-core) | `cargo add jackline-core` |
| The `jackline-gateway` binary for Linux (static, x86_64 and aarch64), macOS (arm64, x86_64) and Windows (x64), as `.tar.gz` or `.zip` | GitHub Releases | download |
| A container image with the gateway (linux/amd64 and linux/arm64) | [GitHub Container Registry](https://github.com/fakiolinho/jackline/pkgs/container/jackline-gateway) | `docker pull ghcr.io/fakiolinho/jackline-gateway:<version>` |
| npm packages: `jackline` plus one native package per platform (`jackline-linux-x64-gnu`, `jackline-linux-arm64-gnu`, `jackline-darwin-arm64`, `jackline-darwin-x64`, `jackline-win32-x64-msvc`), also attached to the GitHub Release as `.tgz` files | [npmjs.org](https://www.npmjs.com/package/jackline), once the one-time setup below is done | `npm install jackline` |

## Versioning

- **The version lives in the root `Cargo.toml`:** `[workspace.package] version`, repeated in the internal crates' entries under `[workspace.dependencies]`. The Python package takes its version from it through maturin, in Python's spelling (`0.1.0-alpha.1` becomes `0.1.0a1`). The npm package uses it as is; `typescript/scripts/sync-version.mjs` copies it into `typescript/package.json` and `package-lock.json`, and CI and the release workflow refuse a mismatch.
- **Semantic versioning.** Before 1.0, a minor bump (0.1 → 0.2) may break the API or the journal format, and the changelog says so under "Breaking".
- **Releases are plain `0.x` versions** (0.2.0, 0.3.0): before 1.0, semantic versioning already allows breaking changes in a minor release, and pip and cargo install them without asking. **Pre-releases use a hyphen** (`0.3.0-rc.1`) and are kept for release candidates. They're published as GitHub pre-releases and never tagged `latest` in the container registry. pip installs them only with `--pre` or an exact version.
- **Compatibility policy.** [Versioning and support](docs/reference/versioning.md) defines the public API, deprecation period, journal format versioning and supported runtimes. Breaking changes before 1.0 go under **Breaking** in the changelog. A 1.0.0 tag must have no **Breaking** entry in the two previous minor versions.
- **Release preflight.** The release workflow runs `python3 scripts/check_release.py --version "$version"`, which checks the Cargo/workspace/npm versions agree, the changelog has an empty `[Unreleased]` section and a dated section for the release, and the 1.0 rule above holds. Run it yourself before tagging.

## Steps

1. **Make sure `main` is green.** The last run of the Main workflow passed.
2. **Pick the version** and set it in the root `Cargo.toml`, in both places:

    ```toml
    [workspace.package]
    version = "0.2.0"

    [workspace.dependencies]
    jackline-budget = { version = "=0.2.0", path = "crates/jackline-budget" }
    # ...and the other jackline-* lines
    ```

    Then copy it into the npm package and regenerate the napi-rs loader, which embeds it:

    ```bash
    npm --prefix typescript run version:sync
    ```

    ```bash
    npm --prefix typescript run build:native
    ```

    The release workflow refuses a tag if any of these don't match.

3. **Update `CHANGELOG.md`:** rename "Unreleased" to `[0.2.0] - YYYY-MM-DD` and add a fresh empty "Unreleased" section above it. The release notes are taken from this section.
4. **Commit, then merge to `main`:**

    ```bash
    git commit -am "Release 0.2.0"
    ```

5. **Tag the merged commit and push the tag:**

    ```bash
    git tag -a v0.2.0 -m "Jackline 0.2.0"
    ```

    ```bash
    git push origin v0.2.0
    ```

6. **Watch the Release workflow.** It runs these steps in order:
    1. Runs every check, and refuses if the tag doesn't match `Cargo.toml`.
    2. Builds and smoke-tests the wheels, and the npm packages.
    3. Creates the GitHub Release.
    4. Pushes the container image.
    5. Rebuilds the package index.
    6. Publishes to npm, PyPI and crates.io, each only if its variable is set (see below). Pre-releases get the npm tag `next`, so `latest` doesn't move; pip and cargo skip pre-releases unless asked for one.
7. **Check that the release installs:**

    ```bash
    pip install jackline==0.2.0
    ```

    ```bash
    npm install jackline@0.2.0
    ```

## If something goes wrong

- **A step failed before the GitHub Release was created:** nothing was published. Fix the problem on `main`, delete the tag (`git push --delete origin v0.2.0` and `git tag -d v0.2.0`), then tag again.
- **Publishing to a registry failed part-way:** rerun the `npm-publish`, `pypi-publish` or `crates-publish` job. Each skips what is already published at this version. Nothing published to PyPI or crates.io can be replaced: a broken version can only be yanked.
- **The release was published but is broken:** don't reuse the version number. Release a fixed `0.2.1`. Mark the broken GitHub Release as a pre-release, or delete it, and rerun the Site workflow so the index drops it.

## One-time setup (repository owner)

- **Pages:** in Settings → Pages, set the source to "GitHub Actions".
- **Private vulnerability reporting:** in Settings → Security, enable it so that [SECURITY.md](SECURITY.md) works.
- **Branch protection on `main`:** require the "All checks passed" status.
- **Container visibility:** after the first image is pushed, make the `jackline` and `jackline-gateway` packages public in the package settings if they aren't already.
- **npm (trusted publishing).** The `npm-publish` job publishes with npm's trusted publishing: GitHub Actions proves its identity with OIDC, so no npm token is stored in the repository, and every package gets build provenance. Trusted publishing can only be configured on a package that already exists, so the first version of each of the six packages is published by hand:

    1. Cut a release as usual. The `npm-publish` job is skipped, but the GitHub Release has the six `.tgz` files.
    2. Download them and publish them from your machine, platform packages first. Leave out `--tag next` for a version without a hyphen:

        ```bash
        gh release download v0.2.0 --repo fakiolinho/jackline --pattern 'jackline-*.tgz' --dir npm-dist
        ```

        ```bash
        npm login
        ```

        ```bash
        for tgz in npm-dist/jackline-[a-z]*.tgz npm-dist/jackline-[0-9]*.tgz; do npm publish "$tgz" --access public --tag next; done
        ```

        Instead of `npm login`, a short-lived granular access token with publish rights works too (`NPM_TOKEN=... npm publish ...` with `//registry.npmjs.org/:_authToken=${NPM_TOKEN}` in `~/.npmrc`); revoke it afterwards.

    3. On npmjs.com, for each package (`jackline`, `jackline-linux-x64-gnu`, `jackline-linux-arm64-gnu`, `jackline-darwin-arm64`, `jackline-darwin-x64`, `jackline-win32-x64-msvc`), open Settings → Trusted Publisher, choose GitHub Actions, and enter owner `fakiolinho`, repository `jackline`, workflow `release.yml`, no environment. Then, under Publishing access, require two-factor authentication and disallow tokens.
    4. Turn the job on:

        ```bash
        gh variable set NPM_PUBLISH --body true --repo fakiolinho/jackline
        ```

    From the next release on, the workflow publishes every package. If a package still does not exist on npm (for example the Windows native package while its first publish is blocked by npm's spam check), the job warns and skips that package; publish it manually once, add its trusted publisher, and rerun the failed npm job.

- **PyPI (trusted publishing).** PyPI lets you register a trusted publisher before the project exists, so nothing is uploaded by hand. (Done: `jackline` was created on PyPI by 0.1.0-alpha.2.)

    1. Sign in at [pypi.org](https://pypi.org) (two-factor authentication is required), open [Your account → Publishing](https://pypi.org/manage/account/publishing/), and add a pending GitHub publisher: project name `jackline`, owner `fakiolinho`, repository `jackline`, workflow `release.yml`, environment left empty.
    2. Turn the job on:

        ```bash
        gh variable set PYPI_PUBLISH --body true --repo fakiolinho/jackline
        ```

    The next release creates the project on PyPI. To publish a release that already exists, rerun its Release workflow's `pypi-publish` job after setting the variable.

- **crates.io (trusted publishing).** (Done: trusted publishing has published every crate since 0.1.0-alpha.4.) Like npm, trusted publishing can only be configured on a crate that already exists, so the first version of each of the four crates is published by hand:

    1. Sign in at [crates.io](https://crates.io) with GitHub, verify your email address, and create an API token with the `publish-new` and `publish-update` scopes, expiring in a day or so.
    2. Publish from a clean checkout of the release tag. `cargo publish --workspace` publishes the four crates in dependency order and skips the ones marked `publish = false`:

        ```bash
        git checkout v0.2.0
        ```

        ```bash
        cargo login
        ```

        ```bash
        cargo publish --workspace
        ```

    3. On crates.io, for each crate (`jackline-budget`, `jackline-policy`, `jackline-core`, `jackline-journal`), open Settings → Trusted Publishing and add GitHub: owner `fakiolinho`, repository `jackline`, workflow `release.yml`, no environment. Then revoke the token, and run `cargo logout`.
    4. Turn the job on:

        ```bash
        gh variable set CRATES_PUBLISH --body true --repo fakiolinho/jackline
        ```

    Published crates can never be deleted, only yanked.
