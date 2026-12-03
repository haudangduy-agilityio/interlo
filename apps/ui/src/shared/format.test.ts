import { describe, expect, it } from "vitest";
import { formatClock } from "./format";

// TASK-280 AC-7: the elapsed time of a running meeting, HH:MM:SS, hours not capped.
describe("formatClock", () => {
  it.each([
    [0, "00:00:00"],
    [59, "00:00:59"],
    [61, "00:01:01"],
    [3599, "00:59:59"],
    [3600, "01:00:00"],
    [359999, "99:59:59"],
    [360000, "100:00:00"],
  ])("%i s reads %s", (seconds, text) => {
    expect(formatClock(seconds)).toBe(text);
  });

  it("drops a fraction of a second and floors a negative time at zero", () => {
    expect(formatClock(1.9)).toBe("00:00:01");
    expect(formatClock(-5)).toBe("00:00:00");
    expect(formatClock(-0.4)).toBe("00:00:00");
  });
});
