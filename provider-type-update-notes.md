# Provider type update notes

## openai — BLOCKING: spec source decommissioned

The configured OpenAI spec source no longer serves a specification:

```
SPEC_URL=https://app.stainless.com/api/spec/documented/openai/openapi.documented.yml
```

It now 302-redirects to `https://www.stainless.com/` and returns
`HTTP 200`, `content-type: text/html` (page title: "Stainless has joined
Anthropic"). Because the response is a successful, non-empty transfer,
`curl -fL` reported success and the pipeline overwrote
`specs/openai/openapi.yml` with 393 lines of HTML. Generation then failed
downstream in the YAML parser:

```
❌ Type generation failed: failed to parse OpenAPI spec as YAML:
   mapping values are not allowed in this context at line 10 column 17
```

This is an external blocker, not a generator defect. **No new OpenAI
specification was obtained, so no provider type update was actually
performed.** The working tree has been restored to a self-consistent state
against the last known-good committed spec (see "Repairs applied" below),
but it does not incorporate any upstream OpenAI API changes published since
commit `fbe60554`.

### Human decision required: replacement spec source

`https://raw.githubusercontent.com/openai/openai-openapi/main/openapi.yaml`
is reachable and reports the same `info.version: 2.3.0`, but it is **not a
drop-in replacement** for the Stainless "documented" variant:

| | committed (Stainless) | official (openai-openapi) |
| --- | --- | --- |
| lines | 102,765 | 129,899 |
| `components/schemas` | 1,394 | 2,400 |

Relative to the committed spec the official document adds 1,007 schemas
(Agents, Access Programs, Realtime, and other surfaces the documented
variant filtered out) and drops one, `BetaServiceTier`. `BetaServiceTier` is
referenced 4 times in the committed spec but is not currently reachable from
the generated type set, so dropping it has no immediate effect on
`generated.rs`.

Switching sources would materially change which schemas the generator sees
and how unions resolve. That is a specification-scope decision, so it was
deliberately **not** made here. Restore a documented-equivalent feed or
explicitly approve the official spec, then re-run:

```
./pipelines/generate-provider-types.sh openai
```

### Repairs applied

1. `specs/openai/openapi.yml` restored from `HEAD` (the HTML page was
   discarded; no fabricated or substitute spec content was introduced).
2. `pipelines/generate-provider-types.sh` was **reverted to `HEAD`** and is
   unchanged by this update. An earlier pass added download validation here
   (reject markup responses; require the expected root key — `openapi:` for
   OpenAI/Anthropic/TypeSafe, `discoveryVersion:` for Google Discovery — and
   leave the existing spec untouched on failure). That hardening is still
   worth doing, but `pipelines/**` is shared automation infrastructure that
   automated provider updates must not modify, so the path policy rejected
   it. **Recommended human follow-up:** apply that guard in a separate,
   infrastructure-scoped change, so a decommissioned endpoint fails at
   download with a named cause instead of silently overwriting the spec and
   surfacing later as an unrelated YAML parse error.
3. `crates/lingua/src/providers/openai/generated.rs` regenerated from the
   restored spec. The diff is **pure field reordering** (84 insertions / 84
   deletions; the sorted line multiset is identical, and the sets of types,
   fields, enum variants, and serde renames are unchanged). It is backlog
   from generator commit `b3e14fb2` ("preserve JSON schema property order",
   2026-11-18), which landed after the last OpenAI type refresh
   (`fbe60554`, 2026-09-22). No union member, discriminator, or required
   field was added or removed.
