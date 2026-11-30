import { describe, expect, test } from "vitest";
import { transform_request } from "@braintrust/lingua-wasm/full";

const model = "claude-sonnet-5-5";
const prompt = {
  model,
  messages: [{ role: "user", content: "Say OK." }],
  max_tokens: 4096,
};
const chatRequest = {
  ...prompt,
  stream_options: { include_usage: true },
  reasoning_mode: "between_tools",
};

describe("Claude Sonnet 5.5 between-tools parameters", () => {
  // Native requests must retain the mode and effort without being rebuilt.
  test.each(["low", "medium", "high"])(
    "passes through native between_tools with %s effort",
    (effort) => {
      const input = {
        ...prompt,
        thinking: { type: "between_tools" },
        output_config: { effort },
      };
      expect(transform_request(JSON.stringify(input), "anthropic")).toEqual({
        passThrough: true,
        data: input,
      });
    }
  );

  // The chat-format extension must become the Anthropic setting without a budget or display field.
  test.each(["low", "medium", "high"])(
    "translates the Playground request at %s effort",
    (effort) => {
      const input = { ...chatRequest, reasoning_effort: effort };
      const result = transform_request(JSON.stringify(input), "anthropic");
      expect(result.data.thinking).toEqual({ type: "between_tools" });
      expect(result.data.output_config).toEqual({ effort });
      expect(result.data).not.toHaveProperty("reasoning_mode");
    }
  );

  // The mode supports lower efforts and must reject the higher adaptive-only values.
  test.each(["xhigh", "max"])("rejects %s effort", (effort) => {
    const input = { ...chatRequest, reasoning_effort: effort };
    expect(() => transform_request(JSON.stringify(input), "anthropic")).toThrow(
      /between_tools thinking supports low, medium, or high effort/
    );
  });

  // A saved legacy opt-out must still skip up-front thinking on Sonnet 5.5.
  test("translates the legacy thinking opt-out", () => {
    const input = { ...prompt, reasoning_enabled: false };
    const result = transform_request(JSON.stringify(input), "anthropic");
    expect(result.data.thinking).toEqual({ type: "between_tools" });
    expect(result.data).not.toHaveProperty("output_config");
  });
});
