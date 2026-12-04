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

test("Gemini Decisions question types convert through the WASM adapter", () => {
  expect(
    transform_decision_request(request, "google-decisions", "decisions")
  ).toMatchObject({
    data: {
      questions: [
        { type: "predicate", name: "is_defect" },
        { type: "choice", name: "next_action" },
        { type: "score", name: "churn_risk" },
      ],
    },
  });
});
