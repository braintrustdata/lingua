# Gemini Decisions support

The Google provider serves GenerateContent and OpenAI-compatible chat, but has no native Decisions format or adapter.
Add generated typed request and response boundaries from the official Gemini Decisions reference, a decision adapter, and native routing through `google` to `/v1beta/decisions`.

Target files are the Google provider modules, the provider-format enum and exhaustive matches, the decision adapter registry, the type generator, and generated TypeScript bindings.
The adapter maps text, images, PDF documents, inline MP3/WAV audio, and the three question types when universal types preserve their meaning.
Reject noul outcome criteria, media processing and resolution, annotations, video, unsupported audio, provider parameters without equivalents, and blocked feedback without a universal representation.
Validate keyed answers against the original questions, preserve the score legend and usage modalities, and do not invent a response model.

Add documentation fixtures before implementation under `payloads/snapshots/geminiDecisionRequest/google-decisions`.
Add tests for native passthrough, request round trips, answer ordering and validation, unsupported fields, and router URL, authentication, and byte preservation.
No expected-difference changes are planned.

Validation commands are `make capture FILTER=geminiDecisionRequest`, focused Google decision tests, re-capture, crate tests, `make generate-types`, `make test-payloads`, cross-provider coverage, clippy with `-D warnings`, and both typed-boundary checks against `main`.
The existing capture harness does not have a Gemini Decisions API client; use the documented fixtures for offline adapter checks.

Native noul confidence is redundant and is validated against `max(noul, 1 - noul)` before conversion.
Google responses do not report a model, so the universal response model remains absent.
Usage `initial_input_tokens` and `grounding_tool_count` return explicit unsupported-mapping errors; all documented token totals and modality breakdowns map to the existing universal usage types.
The reverse Gemini response conversion is not implemented.
Media without a required MIME type, provider-managed URIs, and audio URI/channel/sample-rate settings return explicit unsupported-mapping errors.
Outbound requests require shared content, named questions, string choice IDs, plain score levels, and no provider-specific decision options or content metadata.

## Review fixes

The cross-format response context currently discards the request model, but Google responses omit it and OpenAI responses require it. Retain the sent model in `processing/decisions.rs` and supply it for Google decision responses only; native bytes and models reported by other providers remain unchanged.
Google usage serialization in `universal/response.rs` must use the inclusive input count so cache-exclusive Anthropic and Converse usage does not lose cached tokens.
Correct the Google Decisions output paths in `pipelines/generate-provider-types.sh`.
Add router round trips covering rewritten and preserved request models, and cached-usage regression cases in `tests/google_decisions.rs`. No payload snapshot or expected-difference changes are needed: outbound wire semantics are unchanged.
The existing unknown-model HTTP fixture reuses idle connections across destroyed test runtimes. Disable idle pooling for that fixture only, retaining all status, streaming, and body assertions.
Validate focused decision processing, Google decision and usage tests, router decision tests and the failing unknown-model test, shell output and syntax, formatting, and typed-boundary checks. Use the existing offline fixtures because the capture harness has no Gemini Decisions client.
Google-source cross-format routing must also reject before preparing an upstream request: the Google response serializer is explicitly unsupported. Extend the existing TypeSafe preflight check and cover OpenAI and TypeSafe targets in Rust and WASM tests; retain native passthrough and the supported OpenAI-to-Google route.
