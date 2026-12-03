# Installation

This page covers installing Jackline from a release, from source, or as a container, and checking that it works.

Jackline needs **Python 3.11 or newer**. It has no required Python dependencies.

!!! tip "TypeScript"
    For Node.js, see [Jackline for TypeScript](../typescript/index.md#install).

## From a release

Releases are published on GitHub. Wheels with the compiled Rust kernel are built for:

| Platform | Architectures |
|---|---|
| Linux (manylinux) | x86_64, aarch64 |
| macOS | arm64 (Apple silicon), x86_64 |
| Windows | x64 (experimental) |

Install from Jackline's package index, which serves the wheels attached to [GitHub Releases](https://github.com/fakiolinho/jackline/releases):

=== "pip"

    ```bash
    pip install jackline --index-url https://fakiolinho.github.io/jackline/simple/
    ```

=== "uv"

    ```bash
    uv pip install jackline --index-url https://fakiolinho.github.io/jackline/simple/
    ```

=== "uv project"

    ```toml title="pyproject.toml"
    [project]
    dependencies = ["jackline"]

    [[tool.uv.index]]
    name = "jackline"
    url = "https://fakiolinho.github.io/jackline/simple/"
    explicit = true

    [tool.uv.sources]
    jackline = { index = "jackline" }
    ```

Use `--index-url` rather than `--extra-index-url`. That way `jackline` can only come from this index, never from a package of the same name somewhere else. Every link in the index carries a SHA-256 hash, and pip checks it.

To install a pre-release, add `--pre`, or pin it exactly: `jackline==0.2.0a1`.

!!! note "Not on PyPI yet"
    Jackline isn't published on PyPI or crates.io yet. GitHub's own package registry has no Python support, so releases are served from GitHub. Until the first release is tagged, install [from source](#from-source).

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
