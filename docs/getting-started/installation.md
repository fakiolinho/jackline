# Installation

This page covers installing Jackline from a release, from source, or as a container, and checking that it works.

Jackline needs **Python 3.11 or newer**. It has no required Python dependencies.
The supported runtimes, platforms, deprecation policy and journal compatibility
rules are on [Versioning and support](../reference/versioning.md).

!!! tip "TypeScript"
    For Node.js (20 or newer), see [Jackline for TypeScript](../typescript/index.md#install).

## From a release

Releases are published on GitHub. Wheels with the compiled Rust kernel are built for:

| Platform | Architectures |
|---|---|
| Linux (manylinux) | x86_64, aarch64 |
| macOS | arm64 (Apple silicon), x86_64 |
| Windows | x64 (experimental) |

Install from [PyPI](https://pypi.org/project/jackline/):

=== "pip"

    ```bash
    pip install --pre jackline
    ```

=== "uv"

    ```bash
    uv pip install --pre jackline
    ```

=== "uv project"

    ```bash
    uv add --prerelease allow jackline
    ```

Every version so far is a pre-release (an alpha), so pip and uv need `--pre` (or `--prerelease allow`), or an exact pin: `jackline==0.1.0a2`. Once 1.0 is out, a plain `pip install jackline` will do.

### From GitHub only

The same wheels are attached to [GitHub Releases](https://github.com/fakiolinho/jackline/releases), and Jackline's own package index on GitHub Pages serves them, with a SHA-256 hash on every link. Use it if you can't reach PyPI, or want packages that come only from this repository:

```bash
pip install --pre jackline --index-url https://fakiolinho.github.io/jackline/simple/
```

Use `--index-url` rather than `--extra-index-url`, so that `jackline` can't come from anywhere else.

### Optional: the Anthropic adapter

The Anthropic adapter uses your own `anthropic` client, so install the SDK alongside Jackline:

```bash
pip install anthropic
```

`pydantic` is only needed if you want typed model output (`run.llm(..., output=MyModel)`).

## From source

You need Rust (stable) and [uv](https://docs.astral.sh/uv/).

```bash
git clone https://github.com/fakiolinho/jackline && cd jackline
```

```bash
uv venv --python 3.12 && uv pip install maturin
```

```bash
.venv/bin/maturin develop --uv --release
```

To build a wheel you can install elsewhere:

```bash
.venv/bin/maturin build --release
```

The wheel is written to `target/wheels/`.

## As a container

Each release also publishes an image with the `jackline` CLI to the GitHub Container Registry, for linux/amd64 and linux/arm64. It's handy for checking journals in CI without a Python setup:

```bash
docker run --rm -v "$PWD:/work" ghcr.io/fakiolinho/jackline:latest verify runs.db
```

## Check the installation

```bash
python -c "import jackline; print(jackline.__version__)"
```

```bash
jackline --help
```

Then try the [Quickstart](quickstart.md).
