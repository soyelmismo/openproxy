import { expect, it } from "vitest";
import { utcHourSplits } from "./builders.js";

it("aligns hourly ticks to UTC even with fractional-hour viewport bounds", () => {
  const start = Date.UTC(2026, 11, 5) / 1000;
  expect(utcHourSplits(start + 1800, start + 3600 * 4 + 2700, 7200)).toEqual([start + 7200, start + 14400]);
});
