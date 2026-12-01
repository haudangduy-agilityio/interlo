import { readFileSync, readdirSync, statSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { createElement } from "react";
import { CaptionList } from "../features/live/CaptionList";

// AC-03: a colour, radius, shadow or type size is a token. Only the token file holds literal values.
const SRC = fileURLToPath(new URL("../", import.meta.url));
const SELF = "noLiterals.test.ts";
const TOKEN_FILE = "styles/tokens.css";

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = `${dir}${name}`;
    if (statSync(path).isDirectory()) return files(`${path}/`);
    return /\.(tsx?|css)$/.test(name) ? [path] : [];
  });
}

const HEX = /#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{3,4})(?![0-9a-zA-Z_-])/;
const FUNCTION_COLOUR = /\b(?:rgb|rgba|hsl|hsla)\(/;
const SHAPE_DECLARATION = /(?:border-radius|box-shadow|font-size)\s*:\s*([^;}]+)[;}]/g;
const ALLOWED_SHAPE = /^(?:var\(--[a-z0-9-]+\)|0|none|inherit)(?: (?:var\(--[a-z0-9-]+\)|0))*$/;

interface Source {
  path: string;
  text: string;
}

/** Every source file except the token file and this test. */
function sourceFiles(): Source[] {
  return files(SRC)
    .filter((p) => !p.endsWith(TOKEN_FILE) && !p.endsWith(SELF))
    .map((path) => ({ path, text: readFileSync(path, "utf8") }));
}

function literalProblems(sources: Source[]): string[] {
  const problems: string[] = [];
  for (const { path, text } of sources) {
    const rel = path.replace(SRC, "");
    if (/\.test\.tsx?$/.test(rel)) continue;
    if (HEX.test(text)) problems.push(`${rel}: hex colour`);
    if (FUNCTION_COLOUR.test(text)) problems.push(`${rel}: rgb or hsl colour`);
    if (rel.endsWith(".css")) {
      for (const m of text.matchAll(SHAPE_DECLARATION)) {
        const value = m[1].trim().replace(/\s+/g, " ");
        const parts = value.split(/,(?![^(]*\))/).map((p) => p.trim());
        if (!parts.every((p) => ALLOWED_SHAPE.test(p))) problems.push(`${rel}: ${m[0].trim()}`);
      }
    }
  }
  return problems;
}

describe("tokens only (AC-03)", () => {
  it("finds no literal colour, radius, shadow or type size outside the token file", () => {
    expect(literalProblems(sourceFiles())).toEqual([]);
  });

  it("fails on a planted hex colour, an rgba colour and a literal radius", () => {
    const planted = [
      { path: `${SRC}a.css`, text: ".a { color: #fff; }" },
      { path: `${SRC}b.css`, text: ".b { background: rgba(0, 0, 0, 0.5); }" },
      { path: `${SRC}c.css`, text: ".c { border-radius: 50%; font-size: 13px; }" },
    ];
    expect(literalProblems(planted)).toHaveLength(4);
  });
});

describe("caption layout (SL-02)", () => {
  it("caption_is_one_column_source_first", () => {
    const css = readFileSync(`${SRC}styles.css`, "utf8");
    // The base rule sets the one column itself.
    expect(css.match(/\.caption\s*\{([^}]*)\}/)?.[1]).toMatch(/grid-template-columns:\s*1fr\s*;/);
    // Every rule that styles the caption box, the ones inside a media query included.
    const columns = [...css.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^{}]*)\}/g)]
      .filter(([, selectors]) =>
        selectors.split(",").some((selector) => {
          const subject =
            selector
              .trim()
              .split(/[\s>+~]+/)
              .at(-1) ?? "";
          return /\.caption(?:--[\w-]+)?(?![\w-])/.test(subject);
        }),
      )
      .flatMap(([, , body]) => body.split(";"))
      .map((declaration) => declaration.trim())
      .filter((declaration) => /^grid(?:-template(?:-columns)?)?\s*:/.test(declaration));
    expect(columns).not.toEqual([]);
    expect(columns.filter((declaration) => declaration !== "grid-template-columns: 1fr")).toEqual(
      [],
    );
    const html = renderToStaticMarkup(
      createElement(CaptionList, {
        captions: [
          {
            segmentId: "layout",
            sourceId: "outgoing",
            startMs: 0,
            sourceText: "Vietnamese",
            sourceStatus: "final",
            targetText: "English",
            targetLanguage: "en",
            translationStatus: "final",
          },
        ],
      }),
    );
    expect(html.indexOf("caption__src")).toBeLessThan(html.indexOf("caption__tgt"));
    const sourceRule = css.match(/\.caption__src\s*\{([^}]*)\}/)?.[1] ?? "";
    expect(sourceRule).toContain("color: var(--mute)");
    // The class has a rule of its own and shares one with the source.
    const targetRule = [...css.matchAll(/\.caption__tgt\s*\{([^}]*)\}/g)].map((m) => m[1]).join("");
    expect(targetRule).toContain("font-size: var(--size-15)");
    expect(targetRule).toMatch(/font-weight:\s*(?:bold|[6-9]00)/);
    expect(css).toMatch(/\.caption__failed\s*\{[^}]*color:\s*var\(--warn\)/s);
  });
});
