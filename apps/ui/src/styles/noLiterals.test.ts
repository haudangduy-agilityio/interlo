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

interface CssRule {
  selector: string;
  declarations: string[];
}

/** The selector of a block that opens inside `parent`. An at-rule block keeps the parent selector. */
function nestedSelector(parent: string, prelude: string): string {
  if (prelude.startsWith("@")) return parent;
  if (parent === "") return prelude;
  return prelude.includes("&") ? prelude.split("&").join(parent) : `${parent} ${prelude}`;
}

function readBlock(text: string, selector: string): CssRule[] {
  const own: CssRule = { selector, declarations: [] };
  const nested: CssRule[] = [];
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    if (text[i] === ";") {
      own.declarations.push(text.slice(start, i));
      start = i + 1;
    } else if (text[i] === "{") {
      let depth = 1;
      let end = i + 1;
      for (; end < text.length && depth > 0; end++) {
        depth += text[end] === "{" ? 1 : text[end] === "}" ? -1 : 0;
      }
      const prelude = text.slice(start, i).trim();
      nested.push(...readBlock(text.slice(i + 1, end - 1), nestedSelector(selector, prelude)));
      i = end - 1;
      start = end;
    }
  }
  own.declarations.push(text.slice(start));
  own.declarations = own.declarations.map((d) => d.trim().replace(/\s+/g, " ")).filter(Boolean);
  return own.declarations.length > 0 ? [own, ...nested] : nested;
}

/** Every rule with its declarations; a nested rule carries its parent selectors. */
function rulesOf(css: string): CssRule[] {
  return readBlock(css.replace(/\/\*[\s\S]*?\*\//g, ""), "");
}

// The two-column check reads a `grid`, `grid-template` or `grid-template-columns` declaration in
// a rule whose whole selector holds `.caption`, `.caption--x` or `.captions`, nested rules and
// media queries included. It does not see `display: flex`, `grid-auto-flow: column`,
// `grid-template-areas`, or a rule that reaches the caption box without `.caption` or `.captions`
// in its selector (a rule on `li`, or on a parent class that holds the caption). The reader does
// not track strings: a `{`, `}` or `;` inside a quoted value or `url()` ends its block or
// declaration early.
function captionColumns(css: string): string[] {
  return rulesOf(css)
    .filter(({ selector }) => /\.captions?(?:--[\w-]+)?(?![\w-])/.test(selector))
    .flatMap(({ declarations }) => declarations)
    .filter((declaration) => /^grid(?:-template(?:-columns)?)?\s*:/.test(declaration));
}

describe("caption layout (SL-02)", () => {
  it("caption_columns_are_found_through_every_selector_form", () => {
    const two = "grid-template-columns: 1fr 1fr";
    const forms = [
      `.captions > li { ${two}; }`,
      `.caption:has(> .caption__tgt) { ${two}; }`,
      `.caption { @media (min-width: 600px) { ${two}; } }`,
      `.caption { ${two}; }`,
      `.caption--partial { ${two}; }`,
      `@media (max-width: 760px) { .caption { ${two}; } }`,
      // A descendant of the caption counts too: the check errs toward failing.
      `.caption--partial .caption__src { ${two}; }`,
    ];
    for (const css of forms) expect(captionColumns(css), css).toEqual([two]);
    // Other elements and other class names that only start like the caption.
    const others = [".caption__src", ".caption__tgt", ".captions-log"];
    for (const selector of others) {
      expect(captionColumns(`${selector} { ${two}; }`), selector).toEqual([]);
    }
    expect(captionColumns(others.map((s) => `${s} { ${two}; }`).join("\n"))).toEqual([]);
  });

  it("caption_is_one_column_source_first", () => {
    const css = readFileSync(`${SRC}styles.css`, "utf8");
    // The base rule sets the one column itself.
    expect(css.match(/\.caption\s*\{([^}]*)\}/)?.[1]).toMatch(/grid-template-columns:\s*1fr\s*;/);
    // Every rule that styles the caption box, the ones inside a media query included.
    const columns = captionColumns(css);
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
