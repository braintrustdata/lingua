import { readFileSync } from "fs";
import { expect, test } from "vitest";
import {
  transform_decision_request,
  transform_decision_response,
  validate_decision_request,
  validate_decision_response,
} from "@braintrust/lingua-wasm/full";

// Fixtures are from https://aistudio.google.com/docs/decisions-api.
const request = readFileSync(
  "snapshots/geminiDecisionRequest/google-decisions/request.json",
  "utf-8"
);
const response = readFileSync(
  "snapshots/geminiDecisionRequest/google-decisions/response.json",
  "utf-8"
);

test("Gemini Decisions passes native request and response through WASM", () => {
  expect(() =>
    validate_decision_request(request, "google-decisions")
  ).not.toThrow();
  expect(() =>
    validate_decision_response(response, "google-decisions")
  ).not.toThrow();
  expect(
    transform_decision_request(request, "google-decisions", "google-decisions")
  ).toMatchObject({ passThrough: true, json: request });
  expect(
    transform_decision_response(
      request,
      response,
      "google-decisions",
      "google-decisions"
    )
  ).toMatchObject({ passThrough: true, data: JSON.parse(response) });
});

test.each(["decisions", "typesafe"])(
  "Gemini Decisions rejects routing to %s without a reverse response serializer",
  (target) => {
    expect(() =>
      transform_decision_request(request, "google-decisions", target)
    ).toThrow("Google Decisions response serialization is not implemented");
  }
);

// Gemini may return answers without token counts. Keep unknown usage absent.
test("Gemini answers without usage convert to OpenAI Decisions", () => {
  const source = JSON.stringify({
    model: "gemini-decision-1",
    input: "My package arrived damaged.",
    questions: [
      {
        type: "choice",
        name: "ticket_route",
        instructions: "Which team should handle this ticket?",
        choices: [{ value: "technical_support" }, { value: "billing" }],
      },
    ],
  });
  const answersOnly = JSON.stringify({
    answers: {
      ticket_route: {
        type: "choice",
        choice: "technical_support",
        probabilities: { technical_support: 0.9, billing: 0.1 },
        confidence: 0.9,
      },
    },
  });
  expect(() =>
    validate_decision_response(answersOnly, "google-decisions")
  ).not.toThrow();
  expect(
    transform_decision_response(
      source,
      answersOnly,
      "decisions",
      "google-decisions"
    ).data
  ).toEqual({
    model: "gemini-decision-1",
    answers: [
      {
        type: "choice",
        name: "ticket_route",
        choice: "technical_support",
        confidence: 0.9,
        probabilities: [
          { value: "technical_support", probability: 0.9 },
          { value: "billing", probability: 0.1 },
        ],
      },
    ],
  });
});
