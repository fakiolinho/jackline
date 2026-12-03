# Releasing Jackline

Releases are cut by pushing a version tag. Everything after that is automated by [.github/workflows/release.yml](.github/workflows/release.yml).

## Where releases go

GitHub Packages has no Python registry, so a release is published in three places on GitHub:

| What | Where | Install |
|---|---|---|
| Wheels for Linux (x86_64, aarch64), macOS (arm64, x86_64) and Windows (x64), plus a source archive, `SHA256SUMS` and build provenance | [GitHub Releases](https://github.com/fakiolinho/jackline/releases) | download, or use the index below |
| A pip package index that points at those wheels, with hashes | GitHub Pages: `https://fakiolinho.github.io/jackline/simple/` | `pip install jackline --index-url https://fakiolinho.github.io/jackline/simple/` |
| A container image with the `jackline` CLI (linux/amd64 and linux/arm64) | [GitHub Container Registry](https://github.com/fakiolinho/jackline/pkgs/container/jackline) | `docker pull ghcr.io/fakiolinho/jackline:<version>` |

Publishing to PyPI and crates.io can be added later. It needs accounts and trusted-publishing set up by the owner.

## Versioning

- **The version lives in the root `Cargo.toml`:** `[workspace.package] version`, repeated in the internal crates' entries under `[workspace.dependencies]`. The Python package takes its version from it through maturin, in Python's spelling (`0.1.0-alpha.1` becomes `0.1.0a1`).
- **Semantic versioning.** Before 1.0, a minor bump (0.1 → 0.2) may break the API or the journal format, and the changelog says so under "Breaking".
- **Pre-releases use a hyphen:** `0.2.0-alpha.1`, `0.2.0-rc.1`. They're published as GitHub pre-releases and never tagged `latest` in the container registry. pip installs them only with `--pre` or an exact version.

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
    2. Builds and smoke-tests the wheels.
    3. Creates the GitHub Release.
    4. Pushes the container image.
    5. Rebuilds the package index.
7. **Check that the release installs:**

    ```bash
    pip install jackline==0.2.0 --index-url https://fakiolinho.github.io/jackline/simple/
    ```

## If something goes wrong

- **A step failed before the GitHub Release was created:** nothing was published. Fix the problem on `main`, delete the tag (`git push --delete origin v0.2.0` and `git tag -d v0.2.0`), then tag again.
- **The release was published but is broken:** don't reuse the version number. Release a fixed `0.2.1`. Mark the broken GitHub Release as a pre-release, or delete it, and rerun the Site workflow so the index drops it.

## One-time setup (repository owner)

- **Pages:** in Settings → Pages, set the source to "GitHub Actions".
- **Private vulnerability reporting:** in Settings → Security, enable it so that [SECURITY.md](SECURITY.md) works.
- **Branch protection on `main`:** require the "All checks passed" status.
- **Container visibility:** after the first image is pushed, make the `jackline` package public in the package settings if it isn't already.
