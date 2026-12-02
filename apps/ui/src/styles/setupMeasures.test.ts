import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// TASK-272 AC-2, AC-10, D8: the measures of the Setup page follow the wireframe, as tokens.
const css = readFileSync(fileURLToPath(new URL("../styles.css", import.meta.url)), "utf8");

/** The declarations of every rule whose selector list contains exactly this selector. */
function declarations(selector: string, source = css): string[] {
  const rules = source.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^{}]*)\}/g);
  const found: string[] = [];
  for (const [, selectors, body] of rules) {
    const list = selectors.split(",").map((s) => s.trim());
    if (list.includes(selector))
      found.push(
        ...body
          .split(";")
          .map((d) => d.trim().replace(/\s+/g, " "))
          .filter(Boolean),
      );
  }
  return found;
}

/** The text of the `@media` block that starts with this query. */
function media(query: string): string {
  const start = css.indexOf(`@media (${query}) {`);
  if (start < 0) return "";
  let depth = 0;
  for (let i = css.indexOf("{", start); i < css.length; i++) {
    if (css[i] === "{") depth++;
    if (css[i] === "}" && --depth === 0) return css.slice(css.indexOf("{", start) + 1, i);
  }
  return "";
}

describe("Setup measures (AC-10)", () => {
  it("the step row is a 28px / 1fr / auto grid with a 12px gap and 12px 0 padding", () => {
    const d = declarations(".step");
    expect(d).toContain("display: grid");
    expect(d).toContain("grid-template-columns: 28px 1fr auto");
    expect(d).toContain("gap: 12px");
    expect(d).toContain("padding: 12px 0");
    expect(d).toContain("align-items: center");
  });

  it("no later rule overrides the step measures", () => {
    const d = declarations(".step");
    for (const property of ["display", "grid-template-columns", "gap", "padding", "align-items"]) {
      expect(
        d.filter((x) => x.startsWith(`${property}:`)),
        property,
      ).toHaveLength(1);
    }
    expect(declarations(".step__n").filter((x) => x.startsWith("width:"))).toHaveLength(1);
    expect(declarations(".step__n").filter((x) => x.startsWith("height:"))).toHaveLength(1);
  });

  it("a line sits above every row but the first", () => {
    expect(declarations(".step + .step")).toContain("border-top: 1px solid var(--line)");
    expect(declarations(".step")).not.toContain("border-top: 1px solid var(--line)");
  });

  it("the circle is 26px, a pill, 12px and bold, on sunk; done is accent on acc-soft", () => {
    const d = declarations(".step__n");
    expect(d).toContain("width: 26px");
    expect(d).toContain("height: 26px");
    expect(d).toContain("border-radius: var(--radius-pill)");
    expect(d).toContain("font-size: var(--size-12)");
    expect(d).toContain("font-weight: 700");
    expect(d).toContain("background: var(--sunk)");
    expect(declarations(".step__n--done")).toEqual([
      "background: var(--acc-soft)",
      "color: var(--acc)",
    ]);
  });

  it("the description is muted at 12.5px", () => {
    const d = declarations(".step__desc");
    expect(d).toContain("color: var(--mute)");
    expect(d).toContain("font-size: var(--size-12-5)");
  });

  it("the card title is 16px", () => {
    expect(declarations(".card h2")).toContain("font-size: var(--size-16)");
  });

  it("the card subtitle is 13px, muted, with margin 2px 0 10px", () => {
    const d = declarations(".card__sub");
    expect(d).toContain("font-size: var(--size-13)");
    expect(d).toContain("color: var(--mute)");
    expect(d).toContain("margin: 2px 0 10px");
  });

  it("the header row has a 12px gap and centres its items", () => {
    const d = declarations(".setup__head");
    expect(d).toContain("display: flex");
    expect(d).toContain("gap: 12px");
    expect(d).toContain("align-items: center");
  });

  it("the actions cell pushes its content to the right edge", () => {
    expect(declarations(".step__act")).toContain("justify-content: flex-end");
  });

  it("the setup steps list spans the whole row, under the title and the actions", () => {
    expect(declarations(".step > .steps")).toContain("grid-column: 1 / -1");
  });

  it("the loading spinner is 20px with a 3px ring, and the one inside a chip is 12px with 2px", () => {
    const d = declarations(".spin");
    expect(d).toContain("width: 20px");
    expect(d).toContain("height: 20px");
    expect(d).toContain("border: 3px solid var(--sunk)");
    const chip = declarations(".chip .spin");
    expect(chip).toContain("width: 12px");
    expect(chip).toContain("height: 12px");
    expect(chip).toContain("border-width: 2px");
  });

  it("the spinner is a token-coloured ring that stops for reduced motion", () => {
    const d = declarations(".spin");
    expect(d).toContain("border-radius: var(--radius-pill)");
    expect(d.join(";")).toContain("var(--acc)");
    expect(d.join(";")).toContain("animation: spin");
    expect(declarations(".spin", media("prefers-reduced-motion: reduce"))).toContain(
      "animation: none",
    );
  });
});

describe("Setup grid (AC-2, D8)", () => {
  it("has two equal columns with a 14px gap", () => {
    expect(declarations(".grid--2")).toContain("grid-template-columns: 1fr 1fr");
    expect(declarations(".grid")).toContain("gap: 14px");
  });

  it("switches to one column at 980px and below, and not before", () => {
    expect(declarations(".grid--2", media("max-width: 980px"))).toContain(
      "grid-template-columns: 1fr",
    );
    const widths = [...css.matchAll(/@media \(max-width: (\d+)px\) \{\s*\.grid--2/g)].map(
      (m) => m[1],
    );
    expect(widths).toEqual(["980"]);
  });
});
