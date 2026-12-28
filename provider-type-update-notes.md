# Provider type update notes

## Blocking issue: the OpenAI spec source URL no longer serves a spec (openai, 2026-12-28)

`pipelines/generate-provider-types.sh` downloads the OpenAI spec from:

```
https://app.stainless.com/api/spec/documented/openai/openapi.documented.yml
```

That endpoint now 302-redirects to `https://www.anthropic.com/news/anthropic-acquires-stainless`
and answers `200 text/html`. `curl -fL` treats this as success, so the pipeline wrote a
137 KB HTML page over `specs/openai/openapi.yml` and type generation failed with:

```
failed to parse OpenAPI spec as YAML: mapping values are not allowed in this context at line 1 column 25743
```

This is an external blocker: no fresh OpenAI specification is reachable from the configured
source. The spec in the tree is the last synchronized revision and was not refreshed.

Resolving it requires a decision that cannot be made from the spec or the tests, because the
candidate replacements are not the same document:

- `https://raw.githubusercontent.com/openai/openai-openapi/main/openapi.yaml` is the public
  OpenAI spec, already used for the `openai-decisions` provider. It is a different and
  narrower document than the Stainless "documented" spec that the current
  `specs/openai/openapi.yml` was synchronized from. Switching sources would drop schemas and
  therefore generated union members, so it must not be done as a silent repair.
- A new Stainless-hosted URL, if one is published.

Until a source is chosen, `./pipelines/generate-provider-types.sh openai` will overwrite
`specs/openai/openapi.yml` with the HTML landing page and then fail at the parse step. A
guard rejecting HTML payloads before the overwrite belongs in `download_provider_spec()`,
but `pipelines/**` is shared automation infrastructure that automated provider updates must
not modify, so it is left for a maintainer. `make generate-provider-types PROVIDER=openai`
does not download and regenerates from the spec already in the tree; that path succeeds and
is idempotent.

## Environment note: `--all-features` build and clippy fail on this runner

`cargo build --all-features` and `cargo clippy --all-targets --all-features` both fail in
the `pyo3-ffi` build script, before any workspace crate is compiled:

```
error: the configured Python interpreter version (3.14) is newer than PyO3's maximum supported version (3.13)
```

The runner has Python 3.14.4 and the workspace pins `pyo3 = "0.24.1"` (`Cargo.toml:58`),
whose maximum supported version is 3.13. `--all-features` enables the `lingua` `python`
feature, which is the only thing that pulls `pyo3` in. This is independent of any provider
change: without `--all-features`, `cargo clippy --all-targets -- -D warnings` is clean.

`.github/workflows/ci.yml:48-50` pins `actions/setup-python` to 3.11, which is why regular
CI does not hit this; `.github/workflows/update-provider-types.yml` has no such step. The
fix is either that pin or a `pyo3` bump to a release supporting 3.14, both of which are
outside the provider boundary and outside the paths an automated provider update may touch.
