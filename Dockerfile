# The Jackline CLI in a container, built by the release workflow from the
# release's Linux wheels (dist/). pip picks the wheel matching the platform.
#
#   docker run --rm -v "$PWD:/work" ghcr.io/fakiolinho/jackline verify runs.db
FROM python:3.12-slim

LABEL org.opencontainers.image.source="https://github.com/fakiolinho/jackline" \
      org.opencontainers.image.description="Jackline: a safety line for AI agents" \
      org.opencontainers.image.licenses="MIT"

COPY dist/ /tmp/dist/
RUN pip install --no-cache-dir --pre --no-index --find-links /tmp/dist jackline \
    && rm -rf /tmp/dist \
    && useradd --create-home --uid 1000 jackline

USER jackline
WORKDIR /work
ENTRYPOINT ["jackline"]
CMD ["--help"]
