# Model catalog draft

- `model-catalog.json` contains examples for decision models and LLMs. This is not a complete list, just enough to get across the general idea and some use cases.
- Lingua will parse and validate the model catalog JSON into Rust types (no code for that yet).
- Lingua will also provide a means to use these parsed types to convert specific requests to and from their respective universal types (e.g. `UniversalRequest`, `UniversalDecisionRequest`).

## Relationship to the universal types

It's an open question as to how this will relate to the universal types. Two proposals are being worked out. The example catalog should be able to support either approach, though some tweaks may be required.

### Option 1: build Braintrust features around the universal types

For the general product, any time we need to do anything with a model, we use Lingua to produce universal types (e.g. `UniversalRequest`, `UniversalDecisionRequest`). We then build the product around those types (e.g. prompts, scorers). The product operates on the universal types instead of the provider-native types.

### Option 2: keep the universal types for translation purposes, but build features around specific models instead

The general product would be aware of the specific model it's working on and build features around native request/response types and catalog schemas. Lingua's universal types would be used only for translation or shared interpretation purposes.

## Use cases

Most data in the example is self-explanatory, but a few cases are worth mentioning:

### Request/response schemas

- Each provider entry defines its input/output schemas in terms of its native provider structure.
- For example, an OpenAI model will simply point to the standard OpenAI spec for its input.
- To convert to and from the universal types, an adapter type is provided for each provider entry.
  - For example: `"adapter": "lingua::providers::typesafe::TypeSafeAdapter"`

### Multiple providers

A single model may be served by multiple providers, each nested under the `providers` section. This allows us to handle cases where different providers have different request/response shapes. For example, Anthropic includes `model` in the request body, while Bedrock selects the model outside the body.

### Pricing and cost calculations

- The `pricing` entry defines standard token prices and cache token prices.
- Lingua will provide code to interpret provider-reported usage and compute cost using the applicable catalog prices.

### UI

- The catalog contains a `ui` entry which provides UI hints (e.g. sliders, numerical inputs with bounds, boolean controls, etc.).

### Similar models

Catalog entries can reference existing provider schemas and adapters, making similar models easy to add.

```
"adapter": "lingua::providers::typesafe::TypeSafeAdapter",
"inputSchema": {
  "$ref": "../../specs/typesafe/openapi.json#/components/schemas/SystemOneRequest",
  "properties": {
    "model": {
      "const": "jev-1.14.0"
    }
  }
}
```
