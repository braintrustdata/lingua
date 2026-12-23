# Provider type update notes

## openai — BLOCKING: the upstream spec URL no longer serves a specification

**Status: blocked on an external service. The automated update cannot fetch a new OpenAI spec.**

`pipelines/generate-provider-types.sh` downloads the OpenAI spec from:

```
https://app.stainless.com/api/spec/documented/openai/openapi.documented.yml
```

That host now answers `200 OK` with `text/html`, redirecting to
`https://www.anthropic.com/news/anthropic-acquires-stainless`. `api.stainless.com`
returns `522`. Because the response is a successful HTTP status, `curl -fL` did not
fail, and the 137 KB HTML landing page was written over
`specs/openai/openapi.yml`. Generation then failed while parsing the HTML:

```
❌ Type generation failed: failed to parse OpenAPI spec as YAML:
   mapping values are not allowed in this context at line 1 column 25743
```

The YAML error was a symptom. The generator and the committed spec are both healthy.

### What this repair did

- Restored `specs/openai/openapi.yml` from `HEAD` (the HTML had replaced all 102,765 lines).
- Regenerated `crates/lingua/src/providers/openai/generated.rs` from the restored spec.

### Still needed, but not in this PR: a download content guard

An earlier pass added a `validate_downloaded_spec` guard to
`pipelines/generate-provider-types.sh` so a non-spec payload fails loudly and leaves
the committed spec untouched. That change was reverted here because
`pipelines/**` is shared automation infrastructure, which the provider-update path
policy forbids an automated provider PR from touching. It needs to land as its own
human-reviewed pull request. Restate of what it should do, placed just before
`download_provider_spec` and called in place of the existing
`[ ! -s "$SPEC_DOWNLOAD_DIR/spec" ]` emptiness check:

- reject an empty download;
- reject a payload whose first 512 bytes begin with `<!doctype html` or `<html>`,
  naming `$SPEC_URL` and stating that `$SPEC_FILE` is left unchanged;
- reject a payload missing a provider-appropriate marker —
  `discovery#restDescription` for `google`, otherwise `^openapi:` or `"openapi":`.

Until that guard exists, every run of `make generate-provider-types PROVIDER=openai`
will overwrite `specs/openai/openapi.yml` with the HTML landing page again, because
`curl -fL` treats the `200 OK` as success. Recover with
`git checkout -- specs/openai/openapi.yml`.

### What is still blocked

A genuinely *newer* OpenAI specification cannot be synchronized until a replacement
source URL is chosen. This needs a human decision; it is not safe to pick automatically.

**Do not switch the source to `https://raw.githubusercontent.com/openai/openai-openapi/main/openapi.yaml`
without a migration plan.** That spec drops union members Lingua depends on:

| Dropped from `Tool` oneOf | Impact |
| --- | --- |
| `LocalShellToolParam` (`type: local_shell`) | Removes `Tool::LocalShell` |

It also drops the schemas `LocalShellToolCall`, `LocalShellToolCallOutput`,
`LocalShellExecAction`, `BetaLocalShellToolParam`, `BetaLocalShellToolCall`,
`BetaLocalShellToolCallOutput`, `BetaLocalShellExecAction`, and `BetaServiceTier`.

`local_shell` is load-bearing today — `crates/lingua/src/providers/openai/convert.rs`
and `crates/lingua/src/processing/stream.rs` both branch on
`InputItemType::LocalShellCall` / `OutputItemType::LocalShellCall`, and
`payloads/scripts/providers/openai-responses.ts` exercises it. Adopting that spec
would be a compatibility regression, not a routine update.

## Unrelated: `cargo build/clippy --all-features` cannot pass on this runner

`cargo build --all-features` and `cargo clippy --all-targets --all-features` both fail
on the `update-provider-types` runner, and neither failure comes from the provider diff:

```
error: failed to run custom build command for `pyo3-ffi v0.24.2`
  error: the configured Python interpreter version (3.14) is newer than
         PyO3's maximum supported version (3.13)
```

`--all-features` turns on `lingua/python`, which pulls in `pyo3` 0.24
(`Cargo.toml:58`). The build script aborts before any workspace crate is compiled, so
no source change can affect it. The cause is environmental: `.github/workflows/ci.yml`
pins Python 3.11 through `actions/setup-python` (`:47-50`, `:194-197`), while
`.github/workflows/update-provider-types.yml` sets up Rust and Node but never Python,
so the image default (3.14) is used.

Everything `--all-features` would cover apart from `lingua/python` is clean — no other
workspace crate declares features, and both of these pass:

```
cargo build --workspace --features lingua/bedrock,lingua/typesafe,lingua/wasm-full
cargo clippy --workspace --all-targets \
  --features lingua/bedrock,lingua/typesafe,lingua/wasm-full -- -D warnings
```

Two possible fixes, both outside an automated provider update's allowed paths:

1. Add an `actions/setup-python` step pinned to 3.11 in
   `.github/workflows/update-provider-types.yml`, matching `ci.yml`. Smallest fix.
2. Upgrade `pyo3` past 0.24 in `Cargo.toml`. Larger — 0.25/0.26 carry breaking API
   changes for `bindings/python`.
