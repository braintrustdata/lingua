# Model catalog draft

`model-catalog.json` drives this proposal. `spec.rs` stays a stub until the shape settles; Lingua would eventually deserialize the catalog into Rust types.

## Use cases captured

- **Decision models and traditional LLMs:** pinned Jev 1.14 and 1.13 alongside Claude Opus 5.5.
- **One model, multiple providers:** Opus on Anthropic and AWS Bedrock, with separate native IDs, adapters, prices, limits, and availability.
- **Equivalent names:** the Bedrock native ID resolves through `aliases` to the same Opus model and its Bedrock provider. This identifies the model, not interchangeable request payloads. Jev versions share a profile, not an equivalence claim.
- **Adding similar models:** both Jev versions reuse `typesafe-decisions`; both Opus providers reuse `opus-5-5`. A new version with the same behavior needs identity and provider metadata, not another UI definition.
- **Native and canonical contracts:** profiles name existing universal request/response types; provider entries name existing adapters that own native parsing and conversion. Bedrock keeps its own adapter rather than pretending its invoke body is an Anthropic Messages request.
- **Usage and billing:** profiles identify native usage types and `UniversalUsage`. Existing adapters retain ownership of normalization, including Anthropic's input-token count excluding cache reads/writes and its aggregate versus TTL-specific cache-write counts.
- **Provider-specific prices:** USD per million tokens, including Jev's free output tokens and Opus's input, output, cache reads, and cache writes. Anthropic includes 5-minute and 1-hour cache-write prices, plus batch rates with geographic conditions.
- **Availability:** provider listings and Anthropic's recorded Opus deprecation date. `listed` means present in the source catalog, not live availability or permission to use the provider.
- **Limits:** provider-specific input and output token limits; the output limit bounds the max-tokens control. Jev's one-question editor restriction remains a UI limit, not a provider limit.
- **Reasoning and thinking:** Opus's adaptive/disabled thinking modes and effort levels. Disabled thinking permits only low, medium, or high effort; it cannot silently replace xhigh or max.
- **Specialized UI:** Jev exposes state, questions, and images without a system-message editor. Opus exposes system content, messages, tools, bounded max tokens, and selectors driven by supported reasoning settings.
- **Safe model switching:** retain the original request and reject unsupported or lossy mappings. Sharing a profile, model identity, or capability does not establish that a particular request converts losslessly.

## How to read the example

A model selects one shared profile. Provider entries supply routing, pricing, availability, and limits; there is no recursive inheritance or implicit merging of profiles. An alias selects an existing model/provider pair without changing its native `modelId`.

A UI `path` addresses the native request. A UI `setting` selects a named entry under the profile's `reasoning`, reusing its path and allowed values. Reasoning constraints narrow those values. `maxFrom` reads the selected provider's limits. These controls describe supported editing; they are not an allowlist for serializing a request or permission to discard unrendered fields.

Type and adapter names describe intended bindings to existing Rust code, not a runtime type lookup or embedded JSON Schema. The new profile, UI, and switching fields are proposal data; this example does not implement their consumers. Model changes must leave the source request intact until conversion and target validation succeed. Errors must identify incompatible fields instead of dropping them.

## Data sources and unknowns

Prices, token limits, provider IDs, and the deprecation date come from the current [proxy catalog](../../../proxy/packages/proxy/schema/model_list.json). Reasoning constraints follow Lingua's [Anthropic adapter](../../crates/lingua/src/providers/anthropic/adapter.rs) and [capability rules](../../crates/lingua/src/providers/anthropic/capabilities.rs). Native types and usage normalization remain in Lingua's provider modules and [universal usage implementation](../../crates/lingua/src/universal/response.rs).

The source catalog has Anthropic's Opus cache-write prices of $5/M tokens for 5 minutes and $8/M for 1 hour. Bedrock only records an aggregate $5/M cache-write rate, so its TTL-specific prices are omitted rather than copied from Anthropic. Missing prices, limits, dates, or regions mean unknown, not zero, unlimited, never retiring, or globally available. Aggregate and TTL-specific cache-write counts describe overlapping usage and must not be charged twice; incomplete TTL breakdowns must not be assigned an invented price.
