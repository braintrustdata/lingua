import { describe, test, expect } from "vitest";
import { existsSync, readFileSync } from "fs";
import { join } from "path";
import { allTestCases, getCaseForProvider } from "../../cases";
import { anthropicMythosAdaptiveEffortRequest } from "../../cases/params";
import {
  TRANSFORM_PAIRS,
  TRANSFORMS_DIR,
  getTargetModelForCase,
  transformAndValidateRequest,
  transformResponseData,
  loadAndValidateResponse,
  getTransformableCases,
  getResponsePath,
} from "./helpers";

const API_TEST_TIMEOUT = 30000;

const ERRORS_PATH = join(TRANSFORMS_DIR, "transform_errors.json");
const transformErrors: Record<string, Record<string, string>> = existsSync(
  ERRORS_PATH
)
  ? JSON.parse(readFileSync(ERRORS_PATH, "utf-8"))
  : {};

for (const pair of TRANSFORM_PAIRS) {
  describe(`${pair.source} → ${pair.target}`, () => {
    const cases = getTransformableCases(pair);

    for (const caseName of cases) {
      const responsePath = getResponsePath(pair.source, pair.target, caseName);

      if (!existsSync(responsePath)) {
        console.warn(
          `Missing capture: ${pair.source} → ${pair.target} / ${caseName}`
        );
      }

      test.skipIf(!existsSync(responsePath))(
        caseName,
        () => {
          const pairKey = `${pair.source}_to_${pair.target}`;

          try {
            const input = getCaseForProvider(
              allTestCases,
              caseName,
              pair.source
            );
            const targetModel = getTargetModelForCase(pair.target, caseName);

            const request = transformAndValidateRequest(
              input,
              pair.wasmTarget,
              pair.target,
              targetModel
            );

            expect(request).toMatchSnapshot("request");

            const response = loadAndValidateResponse(responsePath, pair.target);

            const output = transformResponseData(response, pair.wasmSource);
            expect(output).toMatchSnapshot("response");
          } catch (e) {
            const errorReason = transformErrors[pairKey]?.[caseName];
            if (errorReason) {
              return;
            }
            throw e;
          }
        },
        API_TEST_TIMEOUT
      );
    }
  });
}

test("translates Responses effort to a native Mythos adaptive request", () => {
  const { responses, anthropic } = anthropicMythosAdaptiveEffortRequest;
  expect(
    transformAndValidateRequest(
      responses,
      "Anthropic",
      "anthropic",
      anthropic.model
    )
  ).toEqual(anthropic);
});
