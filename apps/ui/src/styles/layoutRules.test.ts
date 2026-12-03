import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// TASK-280: jsdom has no layout, so each layout rule that the Setup page and the shell depend on
// is pinned here by its CSS text. The real-browser check of the same rules is in e2e/layout.spec.ts.
const css = readFileSync(fileURLToPath(new URL("../styles.css", import.meta.url)), "utf8");

/** The declarations of the first rule whose selector list is exactly `selector`. */
function declarationsOf(selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\>]/g, "\\$&");
  const match = new RegExp(`(?:^|\\})\\s*${escaped}\\s*\\{([^}]*)\\}`, "m").exec(css);
  return match ? match[1].replace(/\s+/g, " ").trim() : "";
}

describe("Setup layout rules (TASK-280)", () => {
  it("keeps the word Re-check on one line (AC-1)", () => {
    expect(declarationsOf(".nobreak")).toContain("white-space: nowrap");
  });

  it("lets the progress line of a model row span the whole row (AC-2)", () => {
    expect(declarationsOf(".step > .download")).toContain("grid-column: 1 / -1");
  });

  it("sets the Live clock in figures of one width (AC-7)", () => {
    expect(declarationsOf(".topbar__clock")).toContain("font-variant-numeric: tabular-nums");
  });
});
