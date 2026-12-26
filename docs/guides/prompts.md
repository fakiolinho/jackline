# Versioned prompts and dataset playground

Jackline keeps prompt versions and tags in a small, file-backed registry (MIT, no server) and can run one or more prompt versions over an eval dataset with one or more models. This complements the eval/annotation loop without replacing a hosted prompt hub.

## Registry and tags

```bash
# Save a new version (v1, v2, ...) and tag it
jackline prompts --store prompts.json save support \
  --template "{{question}} -> answer from {{value}}" \
  --tag production >> /dev/null
jackline prompts --store prompts.json save support --template-file support-v2.txt --tag staging

jackline prompts --store prompts.json list support
jackline prompts --store prompts.json show support --tag production
jackline prompts --store prompts.json tag support v1 production
```

A store is a JSON file (`jackline-prompts/1`) with append-only versions (`v1`, `v2`, …), each carrying a `content_sha256`, author/note/timestamp and tags; tags map names (`production`, `staging`, ...) to one version. `prompts.resolve(store, name)` picks the `production` tag when present, else the latest version. Updating a tag moves it from the previous version. Writes are atomic and file-locked.

Python API: `jl.prompts.register`, `resolve`, `tag`, `list_prompts`, `render`.

## Render templates

Templates use `{{variable}}` placeholders. `render(template, variables)` fails on missing variables by default (so an unrendered prompt is never sent); pass `strict=False` to leave unknown placeholders literal.

## Playground over a dataset

```bash
jackline prompts --store prompts.json play support \
  --dataset cases.json --journal runs.db \
  --model cheap=app.models:cheap --model strong=app.models:strong \
  --tag production --budget-usd 0.25 --out playground.json
```

For each case in the dataset (`jackline` dataset JSON/JSONL), the playground reads the recorded run's value from `--journal` and renders:

- `{{run_id}}`, `{{value}}`, `{{status}}`
- `{{case_json}}`, `{{expect_json}}`, `{{annotation_json}}`

Each rendered prompt is sent to each configured model through a budgeted, tool-less `jl.start` call (hard `--budget-usd` per call, 2 minutes, 2 steps). The report (`jackline-prompt-playground/1`) contains each prompt version, rendered prompt, per-model status/output/error/spent, and dataset metadata; pass `--out` to save it for comparison or review. Missing variables or unreadable runs are reported per case instead of aborting silently.

Typical workflow: promote failure traces to a dataset in DevTools, save prompt versions with `production`/`staging` tags, run the playground over the dataset, then use `jackline gate`/calibration on the resulting eval cases before retagging `production`.
