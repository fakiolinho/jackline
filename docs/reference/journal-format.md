# Journal format reference

How a Jackline journal is stored: the SQLite schema, every entry kind, the canonical encoding, the BLAKE3 hash chain, and what verification does and doesn't catch.

This describes journal format version `1`, as written by Jackline 0.1.0-alpha.4 and later (heads were added then; older journals load without them). Format version `1` is frozen for 1.0; breaking changes require a new format version and a migration, and compatible schema/serialization changes are guarded by tests. The source of truth is `crates/jackline-core/src/entry.rs` (entries and the chain), `crates/jackline-core/src/canonical.rs` (encoding) and `crates/jackline-journal/src/lib.rs` (SQLite). For how the journal is used, see [concepts/journal-and-replay.md](../concepts/journal-and-replay.md).

## Overview

- A journal is one SQLite file holding any number of runs. `jl.journal.memory()` uses an in-memory SQLite database with the same layout.
- Each run is an append-only sequence of **entries**, numbered from `0`.
- Each entry's hash covers the previous entry's hash and the entry's canonical encoding, so the entries of a run form a **hash chain**.
- An `intent` entry is written and committed durably **before** the effect runs; its `result` entry is written after.
- Entries are only ever appended. Replay never writes; resume appends to the same run.

## SQLite schema

```sql
CREATE TABLE entries (
    run_id    TEXT    NOT NULL,
    seq       INTEGER NOT NULL,
    kind      TEXT    NOT NULL,
    prev_hash BLOB    NOT NULL,
    hash      BLOB    NOT NULL,
    body      TEXT    NOT NULL,
    PRIMARY KEY (run_id, seq)
);
CREATE TABLE heads (
    run_id    TEXT    PRIMARY KEY,
    seq       INTEGER NOT NULL,   -- the run's last entry
    hash      BLOB    NOT NULL,   -- that entry's hash
    mac       BLOB                -- its signature, when a journal key is set
);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- meta holds one row: ('format_version', '1')  (gateway journals also keep a
-- gateway_next_call_id row and gateway tables, see Gateway calls below)
```

| Column | Meaning |
|---|---|
| `run_id` | The run's ID. |
| `seq` | Position in the run, from 0, with no gaps. |
| `kind` | The entry kind (a copy of `body.kind`, for querying). |
| `prev_hash` | The previous entry's `hash` (32 bytes); 32 zero bytes for `seq = 0`. |
| `hash` | This entry's BLAKE3 hash (32 bytes). |
| `body` | The entry as JSON, with a `kind` field. Human-readable. |

`heads` holds each run's head: the position and hash of its last entry, updated in the same transaction as every append. Journals written before heads existed have no rows there and still load.

The database is opened with `journal_mode=WAL`, `synchronous=FULL` and a five-second `busy_timeout`. Each append is one SQLite transaction, and the call returns only after it is committed, so an intent survives a crash before the effect is allowed to run; concurrent CLI operations such as `prune` or a report writer wait for the lock instead of failing immediately.

You can read a journal with any SQLite client:

```text
$ sqlite3 runs.db "select seq, kind, hex(hash) from entries where run_id='demo-1' and seq < 3"
0|run_started|9A5E7B7691DEEC75C2408B6ADC27499F1F82106CF552CFDCA7B204FAF7C7F0A2
1|grant_issued|FEA30E4A6E8881A555D6C2D51F552EF2263E96D362D9B9DE8D60EC23CA37E3F2
2|intent|3D9C87674CF4E27156785C88DC2EED4A7DD8D82FC63DC51BE2B9A522CC188B7A
```

From Python, `jl.journal.entries(run_id, journal=...)` returns each body as a dict plus `seq` and `hash` (lowercase hex), after verifying the chain.

## Shared types

### Call identity

`{"task_path": "root", "seq": 3}`, written `root#3`. `task_path` is `root`, `root/<n>/<i>` for the `i`th branch of the `n`th `run.gather` call, and `root/s<n>` for the `n`th sub-run; they nest. `seq` counts effects within that task path. Identities don't depend on timing, so parallel branches replay correctly in any order.

### Cost vector

`{"usd_micros": int, "input_tokens": int, "output_tokens": int, "steps": int}`. Money is in micro-dollars (millionths of a dollar). Budget limits use the same keys, with `null` meaning unlimited.

### Label

`{"integrity": "trusted" | "untrusted_typed" | "untrusted", "readers": {"kind": "public"} | {"kind": "only", "principals": [..]}, "tags": [..], "sources": [..]}`. Value labels are `{"base": <label>, "fields": {<top-level field>: <label>}}`.

### Refusal

`{"code", "message", "dimension", "needed", "available", "findings"}`, as described in the [errors reference](errors.md#refused). The `model_message` seen in Python is not stored; it is derived from `code`.

## Entry kinds

Every body has `kind` plus the fields below. Every field is always written (absent values as `null`).

### `run_started`

Always entry 0.

| Field | Meaning |
|---|---|
| `input` | `{"args": [...]}`: the agent's arguments. |
| `code_version` | Host-provided code version, or `null`. |
| `jackline_version` | The kernel version that recorded the run. |
| `started_at_ms` | Unix time in milliseconds. |
| `budget` | `{"limits": <cost limits>, "deadline_ms", "max_call_input_tokens", "max_tool_result_tokens", "max_approvals", "approval_ttl_ms"}`. `deadline_ms` is absolute. |
| `price_table` | Built-in price table version, e.g. `anthropic-2026-11-03`. |
| `prices` | `{"overrides": {...}}`: prices passed with `prices=`, in micro-dollars per million tokens. |
| `policy` | `{"rules": [...]}`. |
| `allowed_tools` | Grant patterns from `jl.start(grants=...)`, or `null` (any tool). |
| `approvals_enabled` | Whether an approver was configured. |

### `intent`

Written durably before an effect runs.

| Field | Meaning |
|---|---|
| `effect_id` | Links the `result` to this intent. Unique within a run: a resume continues the numbering. (Journals written by earlier development versions restart it at 0 on every resume, so an `effect_id` can repeat there; a `result` belongs to the most recent `intent` with its `effect_id`.) |
| `identity` | Call identity. |
| `effect_kind` | `llm`, `tool` or `host` (`now`, `random`, `uuid`). |
| `target` | Model target (`anthropic:claude-opus-5-5`, `mock:mock`), tool name, or host function. |
| `args` | The request: for LLM calls the full request data, for tools the arguments. |
| `digest` | Hex BLAKE3 of the canonical `{"kind": effect_kind, "target": target, "args": args}`. Used to match calls in replay. |
| `effect_class` | `read_only`, `idempotent` or `irreversible`. LLM and host effects are `read_only`. |
| `idempotency_key` | The first 32 hex characters of BLAKE3(`run_id` + `"\0"` + identity as text). |
| `mocked` | `true` for mock models. |
| `account` | Budget account: `0` is the run, `1`, `2`, ... are sub-runs. |
| `cost_bound` | The worst-case cost reserved. |
| `call_label` | The context label the call was decided in. |
| `capability` | Capability number used, for tool calls. |

### `result`

| Field | Meaning |
|---|---|
| `effect_id` | The `intent` this completes. |
| `outcome` | `{"status": "ok", "value": ...}` or `{"status": "error", "error_type": "...", "message": "..."}`. |
| `cost` | The actual cost charged. |
| `overshoot` | `true` if the actual cost exceeded the reservation (should never happen; reported if it does). |
| `oversized` | `true` if a tool result was larger than `max_tool_result_tokens`. |
| `labels` | The value's labels. |

### `refused`

An effect refused before it ran. Written instead of an `intent`.

| Field | Meaning |
|---|---|
| `identity`, `effect_kind`, `target`, `args`, `digest` | As in `intent`. A refused sub-run has `effect_kind: "spawn"`, `target: "sub-run"`. |
| `refusal` | The refusal. |

### `grant_issued`

A capability was granted or narrowed.

| Field | Meaning |
|---|---|
| `capability` | The new capability's number. |
| `tool` | Tool name. |
| `account` | Holder account. |
| `parent` | For a narrowing, the capability it narrows; `null` for a grant. |
| `max_calls`, `expires_ms` | Limits, or `null`. `expires_ms` is absolute. |
| `constraints` | `{arg: [{"op": "at_most", "value": 200.0}, ...]}`. |
| `manifest_digest` | For MCP tools on grant: the pinned manifest's hex digest. |

### `reveal`

Host code read a value and the account's context label rose. Written only when the label actually changed.

| Field | Meaning |
|---|---|
| `account` | Run or sub-run account. |
| `label` | The label of the value revealed. |

### `relabel`

An explicit `run.endorse` or `run.declassify`.

| Field | Meaning |
|---|---|
| `account` | Account. |
| `action` | `endorse` or `declassify`. |
| `reason` | The reason given. |
| `evidence` | For a checked endorsement, the source of the check's result (e.g. `order_belongs_to@root#4`). |
| `before`, `after` | The label before and after. |

### `approval_requested`

| Field | Meaning |
|---|---|
| `identity`, `account`, `target` | The call. |
| `digest` | Hex BLAKE3 of the canonical `{"effect": <intent digest>, "args": {name: <label>}, "call": <call label>, "run": <run id>, "capability": <capability id or null>}`. A decision applies only to a call with the same digest. |
| `summary` | The text shown to the human, written by the kernel. |
| `findings` | Why a human is asked. |
| `requested_at_ms`, `expires_ms` | Unix milliseconds. |

### `approval_decided`

| Field | Meaning |
|---|---|
| `identity` | The call. |
| `approved` | `true` or `false`. A late approval is recorded as `false` with reason `the approval request expired`. |
| `by`, `reason` | From the decision. |
| `decided_at_ms` | Unix milliseconds. |

If approved, an `intent` for the call follows; otherwise a `refused` entry.

### `in_doubt_resolved`

An irreversible call cut off by a crash was settled, by `reconcile` during a resume or by `jl.resolve`.

| Field | Meaning |
|---|---|
| `identity`, `effect_id` | The call, and the effect ID of its original intent. |
| `committed` | `true`: it happened (a `result` entry with the supplied value follows). `false`: it didn't, and may run again. |
| `by` | `reconcile`, or the `by` passed to `jl.resolve`. |

### `resumed`

Written at the start of each `jl.resume`.

| Field | Meaning |
|---|---|
| `code_version` | The version passed to `resume`. |
| `code_changed` | `true` if it differs from the recorded one (only possible with `allow_code_change=True`). |
| `jackline_version` | Kernel version doing the resume. |
| `resumed_at_ms` | Unix milliseconds. |

### `sub_run_started`, `sub_run_ended`

| Kind | Fields |
|---|---|
| `sub_run_started` | `identity` (position in the parent), `parent_account`, `account`, `budget` (as in `run_started`), `digest` (of the sub-run's limits). |
| `sub_run_ended` | `account`, `spent`. Written by `end()`, or automatically when the run ends. |

### `run_ended`

| Field | Meaning |
|---|---|
| `status` | `completed`, `failed`, `paused` or `in_doubt`. |
| `output` | The agent's return value (for `completed`), else `null`. |
| `output_digest` | Hex BLAKE3 of the canonical output. Replay compares it. |
| `error` | For `failed` and `in_doubt`: a one-line description. |
| `spent` | Total cost of the run. |

A resumed run has more than one `run_ended`; the last one is current. A run with no `run_ended`, or whose last entry is `resumed`, crashed or is still running.

### Gateway calls

A gateway journal is the same format and SQLite schema. Each client run ID is
a run: its first call writes `run_started` with `input` containing
`{"gateway": true, "scope": ..., "endpoint": ...}`, each model call writes an
`intent` with `effect_kind: "gateway_call"` and `target:
"<endpoint>:<model>"`, and its finish writes a `result`. Gateway call metadata
is in the intent's `args` (`scope`, `endpoint`, `model`, `price_key`, `stream`,
`mode`, `key_id`, `verdict`, `detail`, `reserved_micros`, `input_bound`,
`output_cap`, `request_hash`, `overhead_us`, `payload_mode`, `started_ms`) and
in the result's `outcome.value` (`gateway_call: true`, `finished_ms`, `status`,
`cost_micros`, `estimated`, token counts, `ttfb_ms`, `response_hash`, `note`,
`tool_verdict`, `tool_detail`, `upstream_host`, `tls_version`, `tls_group`,
`egress`, `response_id`, `response_meta`); prompt and output text is only in
the separate gateway `payloads` table in `full` mode, redacted. A refused call
still writes an intent and result pair (with its HTTP refusal status and no
provider call). Gateway runs usually have no `run_ended` because the gateway
doesn't know when a conversation ends; `jackline runs` shows their status as
`gateway`.

Gateway-specific tables live in the same SQLite file but aren't part of the
kernel format: `payloads`, `erasures` (its own hash-chained log),
`endorsements`, `run_labels`, `suspensions`, `gateway_controls`,
`upstream_brakes`, `approvals`, plus a `calls` view that exposes gateway entries
in the gateway's row shape. Erasure and retention remove approval, endorsement
and sticky-label rows for erased runs alongside payloads and entries. Old gateway-only journals (format
`jackline-gateway-2`, with a `calls` table and a different row chain) are
refused; `jackline-gateway migrate --journal old.db --out new.db` verifies the
old calls, heads and erasure log, then writes them in the shared format (call
ids and timestamps preserved; payloads, erasures, labels, approvals and
controls copied) without changing the source.

## Canonical encoding

Every value Jackline hashes is first encoded as **deterministic CBOR** (RFC 8949, section 4.2.1), so the same data gives the same bytes in any language:

| Value | Encoding |
|---|---|
| `null`, `false`, `true` | `0xf6`, `0xf4`, `0xf5` |
| Non-negative integer | Major type 0, shortest head |
| Negative integer *n* | Major type 1 with argument `-1 - n`, shortest head |
| Any non-integer number | `0xfb` + 8-byte big-endian IEEE 754 double (never shortened) |
| String | Major type 3, UTF-8 bytes |
| Array | Major type 4, definite length |
| Object | Major type 5, definite length; entries sorted by the bytewise order of their **encoded** keys |

Differences from RFC 8949's "preferred serialization": floats are always 64-bit, never shortened to 16 or 32 bits. No tags, byte strings or indefinite lengths are used.

Consequences:

- Key order in the source data doesn't matter. Because keys are compared as encoded bytes, a shorter key sorts first: `"b"` (`61 62`) comes before `"aa"` (`62 61 61`).
- `1` and `1.0` are different values and hash differently.
- Integers must fit in 64 bits; NaN and infinity can't be recorded.

Examples (from the kernel's tests):

| Value | Canonical CBOR (hex) |
|---|---|
| `0` | `00` |
| `24` | `1818` |
| `1000` | `1903e8` |
| `-1000` | `3903e7` |
| `1.5` | `fb3ff8000000000000` |
| `{"b": [2, 3], "a": 1}` | `a26161016162820203` |
| `{"aa": 1, "b": 2}` | `a261620262616101` |

Python values become this data model before encoding: `dict` (string keys only), `list` and `tuple` become maps and arrays; pydantic models and dataclasses are converted to dicts by the Python layer; anything else is rejected with `TypeError`.

## Hash chain

The hash of entry *n* of a run is:

```text
hash[n] = BLAKE3( hash[n-1] || CBOR({"run_id": run_id, "seq": n, "entry": entry}) )
hash[-1] = 32 zero bytes
```

- `||` is concatenation of the raw 32-byte previous hash and the canonical CBOR bytes.
- `entry` is the entry as the JSON object stored in `body` (with its `kind` field).
- BLAKE3 is unkeyed, with the default 32-byte output.

Other digests use the same encoding:

| Digest | Input |
|---|---|
| Effect `digest` | `{"kind", "target", "args"}` |
| Approval `digest` | `{"effect", "args" (labels), "call" (label), "run", "capability"}` |
| `output_digest` | the agent's output |
| `manifest_digest` | the MCP manifest `{"name", "description", "input_schema"}` |
| Sub-run `digest` | the effect digest of kind `spawn`, target `sub-run`, args = the sub-run's limits |

## Verification

A run's entries are verified when they are read: by `jl.replay`, `jl.resume`, `jl.resolve`, `jl.journal.entries` and every CLI command that reads a run. Verification fails at the first entry where:

1. `seq` isn't the next number (an entry was removed or reordered), or
2. `prev_hash` isn't the previous entry's `hash`, or
3. recomputing the hash from the stored body doesn't give `hash` (the entry was edited), or
4. the body has a field its entry kind doesn't define (a field added by hand, or a journal written by a newer Jackline), or
5. the `kind` column doesn't match the body.

Then it compares the run's last entry with its head in `heads`. If they differ, the run's last entries were removed or changed. With a journal key, it also checks the head's signature.

Failure raises `JournalTampered` naming what was found:

```text
$ sqlite3 runs.db "UPDATE entries SET body=replace(body,'42.0','4200.0') WHERE run_id='demo-1' AND seq=3"
$ jackline --journal runs.db show demo-1
error: the journal for run `demo-1` is damaged or was edited, starting at entry 3
```

### Signing run heads with a journal key

Set `JACKLINE_JOURNAL_KEY` to a secret (32 random characters or more) in every process that writes or reads the journal: the agent's host, the CLI, the gateway. Each run's head is then signed with a keyed BLAKE3 hash (`mac`), so cutting a run short, or rewriting its entries and recomputing the chain, also needs the key. Keep the key somewhere the agent's host can read but its journal's other users can't, such as a secrets manager.

Set the key when you create the journal. With a key set, a run without a signed head (written before the key, or with its head deleted) fails verification, because removed entries can't be ruled out.

### What verification does not detect

- **A deleted run.** Removing all of a run's rows, its head included, removes it without trace inside the journal. Export a signed anchor manifest off-host with `jackline-gateway anchor export` and verify with `jackline-gateway anchor verify` (see the [gateway guide](../guides/gateway.md#external-run-head-anchors)) to detect whole-run deletion.
- **Without a key, a rewritten head.** Someone who can write the file can cut a run short and update its head to match, or rewrite the whole chain. The run then looks crashed (`jackline runs` shows `crashed or running`). The head alone stops accidental damage and naive edits; the key stops deliberate ones.
- **Encryption.** Journals aren't encrypted: they hold prompts, tool arguments and results in plain text.

## Compatibility

- Fields added in later milestones have defaults, so older journals still load: an M1 `result` entry with only `effect_id` and `outcome` reads with `overshoot: false` and no labels.
- The `meta.format_version` row is `1` and is checked on open: journals with a newer format version are refused with a clear error, and a missing row gets `1` when opened for writing. Breaking changes increment the version and ship with a migration (see [Versioning and support](versioning.md#journal-formats)).
- Entries are matched in replay by call identity and effect digest, not by `effect_id`, which is not unique across resumes.
