# Provider type update notes

## BLOCKING: the OpenAI spec source URL no longer serves a spec

**Provider:** `openai`
**Status:** blocked — the `openai` type update cannot be completed until a spec source is restored.

### What happens

`pipelines/generate-provider-types.sh openai` downloads from:

```
https://app.stainless.com/api/spec/documented/openai/openapi.documented.yml
```

That endpoint now redirects to `https://www.stainless.com/` and answers `200 OK` with
`content-type: text/html` — a Framer landing page titled "Stainless has joined Anthropic"
(published 2026-03-24). Stainless was acquired by Anthropic and the documented-spec API
appears to have been retired. No OpenAPI document is served from this host anymore.

### Why it surfaced as a parse error

The download succeeded from `curl`'s point of view (`-f` only rejects HTTP >= 400), and the
staging step only checked that the result was non-empty. The 288 KB HTML page therefore
passed validation and overwrote `specs/openai/openapi.yml`, replacing 102,765 lines of spec
with 393 lines of markup. Generation then failed with a misleading message:

```
failed to parse OpenAPI spec as YAML: mapping values are not allowed in this context at line 10 column 17
```

Line 10 of the HTML page, not of any spec.

### What was repaired

- `specs/openai/openapi.yml` was restored from git. The synchronized spec is intact.

### Recommended follow-up, not applied here

A staged-download guard in `pipelines/generate-provider-types.sh` would stop the HTML page from
overwriting the committed spec: reject markup, require provider-appropriate top-level keys
(`openapi:`/`components:` for openai, `discoveryVersion`/`schemas` for google), and fail on a
>50% line-count shrink behind an `ALLOW_SPEC_SHRINK=1` escape hatch. Such a guard was drafted
and then reverted: `pipelines/` is shared automation infrastructure that an automated provider
update must not modify, and the update workflow's path policy rejects any change there. Until a
human lands it, re-running the pipeline for `openai` will still overwrite
`specs/openai/openapi.yml` with the landing page and fail with the misleading parse error above.

### What is still blocked

No new OpenAI spec content was obtained, so **no provider type update was applied**. Generated
types still reflect the last synchronized spec. Resolving this needs a human decision on the
replacement source, because the candidates are not equivalent documents:

1. `https://raw.githubusercontent.com/openai/openai-openapi/main/openapi.yaml` — OpenAI's
   official spec repo. Already used by this script for the `openai-decisions` provider. This is
   a *different document* from the Stainless "documented" bundle, so switching will produce a
   large generated diff that needs real review, not a rubber stamp.
2. A new Anthropic-hosted Stainless endpoint, if one is published.
3. Vendoring the spec and updating it deliberately.

Do not pick one of these automatically. The diff must be reviewed for dropped union members,
renamed discriminators, and changed required fields before it lands.

## Observation: committed `generated.rs` is not reproducible from the committed spec

Independent of the blocker above. Running `cargo run --bin generate-types -- openai` against the
*unchanged* committed spec produces an 84-insertion / 84-deletion diff in
`crates/lingua/src/providers/openai/generated.rs`. The diff is **field reordering only** — the
committed file orders struct fields alphabetically, the generator now emits them in spec
declaration order. No struct, enum variant, union member, discriminator, field type, or
optionality changes.

Verified benign: `cargo build` succeeds and `cargo test -p lingua` passes 1591/1591 with the
regenerated file. This reordering is the only change in the current working tree.

This is latent, not urgent, but it should be settled before the next real spec update: whoever
lands that update will otherwise see the reordering mixed into the substantive diff. Likely
cause is the vendored `serde_json` being built with `preserve_order` (see `serde_json/Cargo.toml`),
which changed map iteration from sorted to insertion order after the committed file was generated.

## Observation: `--all-features` build and clippy fail on the update-provider-types runner

Unrelated to the provider diff. `cargo build --all-features` and
`cargo clippy --all-targets --all-features -- -D warnings` both fail in the `pyo3-ffi v0.24.2`
build script:

```
error: the configured Python interpreter version (3.14) is newer than PyO3's maximum supported version (3.13)
```

`--all-features` turns on the `python` feature of `crates/lingua` (`python = ["dep:pyo3"]`), and
the runner's default interpreter is Python 3.14. `.github/workflows/ci.yml` pins Python 3.11 with
`actions/setup-python` before its clippy job; `.github/workflows/update-provider-types.yml` has no
such step, so its build and clippy gates fail regardless of what the provider update contains.

The failure is in a third-party build script and precedes compilation of any workspace crate.
With the `python` feature off, `cargo clippy --all-targets --features typesafe -- -D warnings`
passes clean, so no repository code is implicated. Fixing it means either adding a
`setup-python@v5` step pinned to 3.11 to the update workflow or raising the `pyo3` pin in
`Cargo.toml` to a release that supports 3.14 — both outside the scope an automated provider
update is allowed to touch.
