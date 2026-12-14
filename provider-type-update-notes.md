# Provider type update notes

## BLOCKING: the OpenAI spec source is decommissioned (openai)

The automated `openai` provider type update cannot refresh the specification. This is an
external blocker, not a generator defect.

**What happens.** `pipelines/generate-provider-types.sh` downloads the OpenAI spec from:

```
https://app.stainless.com/api/spec/documented/openai/openapi.documented.yml
```

That endpoint no longer serves a specification. It now answers `HTTP 301` to
`https://www.stainless.com/`, which redirects again to
`https://www.anthropic.com/news/anthropic-acquires-stainless`:

```
$ curl -sS -L -o /dev/null -w '%{url_effective} %{http_code} %{content_type}\n' \
    https://app.stainless.com/api/spec/documented/openai/openapi.documented.yml
https://www.anthropic.com/news/anthropic-acquires-stainless 200 text/html; charset=utf-8
```

The final response is a 137 KB HTML page returned with status `200`, so `curl -fL` treats
the transfer as a success. The page replaced `specs/openai/openapi.yml`, and generation
then failed parsing it as YAML:

```
❌ Type generation failed: failed to parse OpenAPI spec as YAML:
   mapping values are not allowed in this context at line 1 column 25743
```

The reported "line 1 column 25743" is simply an offset into the single-line HTML document.

**Impact.** `specs/openai/openapi.yml` is pinned at the last known-good revision (102,765
lines, restored from git). Generation, build, and tests all pass against it, so no
specification-referenced union member, discriminator, or required field was lost. However,
any OpenAI API surface added upstream after that revision is not represented, and the
provider spec cannot be updated until a replacement source is chosen.

**Required decision (needs a maintainer).** Pick a new authoritative spec URL. The obvious
candidate is the official repository:

```
https://raw.githubusercontent.com/openai/openai-openapi/main/openapi.yaml
```

This was deliberately *not* adopted here. That document is a different artifact from the
Stainless "documented" variant the committed types were generated from, so switching
sources is a specification change that must be reviewed for removed union members and
changed required fields on its own merits — not folded into a pipeline repair. Note that
`pipelines/generate-provider-types.sh` already uses this URL for the separate
`openai-decisions` provider, where it is consumed only as an input excerpt.

**Guardrail also needs a maintainer.** The download step accepts any non-empty payload, so
a dead endpoint silently destroys a valid spec. A guard that rejects HTML/XML responses and
leaves the existing spec in place would prevent a recurrence, but it belongs in
`pipelines/generate-provider-types.sh`, which automated provider updates may not modify.
It is recorded here as a recommendation rather than applied.
