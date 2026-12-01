// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { CaptionList, formatMs } from "./CaptionList";
import type { Caption } from "../../protocol";

const base: Caption = {
  segmentId: "seg_1",
  sourceId: "incoming",
  startMs: 9200,
  sourceText: "We can ship this on Friday.",
  sourceStatus: "final",
  targetText: "Chúng ta có thể phát hành vào thứ Sáu.",
  targetLanguage: "vi",
  translationStatus: "final",
};

describe("CaptionList", () => {
  const outgoing = (
    targetText: string | null,
    translationStatus: Caption["translationStatus"],
    delayMs: number,
    targetDelayMs?: number,
  ): Caption & { delayMs: number; targetDelayMs?: number } => ({
    segmentId: "translation-row",
    sourceId: "outgoing",
    startMs: 0,
    sourceText: "Xin chào, cả nhóm.",
    sourceStatus: "final",
    targetText,
    targetLanguage: targetText ? "en" : null,
    translationStatus,
    delayMs,
    targetDelayMs,
  });

  it("incoming_line_swaps_the_delay_labels", () => {
    const incoming = { ...outgoing("Hello", "final", 450, 1200), sourceId: "incoming" };
    const { container } = render(<CaptionList captions={[incoming]} />);
    expect(container.querySelector(".caption__meta")?.textContent).toBe(
      "00:00 · Partner · EN 450 ms · VI 1200 ms",
    );
  });

  it("shows_translating_then_english_with_two_delays", () => {
    const { rerender, container } = render(
      <CaptionList captions={[outgoing(null, "pending", 450)]} />,
    );
    const item = container.querySelector(".caption")!;
    expect(item.querySelector(".caption__tgt")?.textContent).toBe("translating");
    expect(item.querySelector(".caption__meta")?.textContent).toBe("00:00 · You · VI 450 ms");
    rerender(<CaptionList captions={[outgoing("Hello, everyone.", "final", 450, 1200)]} />);
    const rows = container.querySelectorAll(".caption");
    expect(rows).toHaveLength(1);
    expect(rows[0].querySelector(".caption__tgt")?.textContent).toBe("Hello, everyone.");
    expect(rows[0].querySelector(".caption__meta")?.textContent).toBe(
      "00:00 · You · VI 450 ms · EN 1200 ms",
    );
    expect(rows[0].querySelector("button")).toBeNull();
  });

  it("failed_line_keeps_source_without_banner", () => {
    const { container } = render(<CaptionList captions={[outgoing(null, "failed", 450)]} />);
    const item = container.querySelector(".caption")!;
    const failed = item.querySelector(".caption__tgt span");
    expect(item.querySelector(".caption__src span:last-child")?.textContent).toBe(
      "Xin chào, cả nhóm.",
    );
    expect(failed?.textContent).toBe("translation failed");
    expect(failed?.className).toContain("caption__failed");
    expect(item.querySelector(".caption__meta")?.textContent).toBe("00:00 · You · VI 450 ms");
    expect(container.querySelector('[role="alert"]')).toBeNull();
    expect(item.querySelector("button")).toBeNull();
  });

  it("empty_translation_reads_not_translated", () => {
    const { container } = render(<CaptionList captions={[outgoing(null, null, 450)]} />);
    const item = container.querySelector(".caption")!;
    expect(item.querySelector(".caption__tgt")?.textContent).toBe("not translated");
    expect(item.querySelector(".caption__meta")?.textContent).toBe("00:00 · You · VI 450 ms");
  });

  it("shows the empty state when there are no captions", () => {
    const html = renderToStaticMarkup(<CaptionList captions={[]} />);
    expect(html).toContain("Waiting for speech.");
  });

  it("renders source and translation side by side", () => {
    const html = renderToStaticMarkup(<CaptionList captions={[base]} />);
    expect(html).toContain("We can ship this on Friday.");
    expect(html).toContain("Chúng ta có thể phát hành vào thứ Sáu.");
    expect(html).not.toContain("badge");
  });

  it("marks partial source and shows a placeholder while translating", () => {
    const html = renderToStaticMarkup(
      <CaptionList
        captions={[
          { ...base, sourceStatus: "partial", targetText: null, translationStatus: "pending" },
        ]}
      />,
    );
    expect(html).toContain("caption--partial");
    expect(html).toContain("translating");
  });

  it("never shows a null target as text", () => {
    const html = renderToStaticMarkup(
      <CaptionList captions={[{ ...base, targetText: null, translationStatus: null }]} />,
    );
    expect(html).toContain('class="muted">…<');
  });
});

describe("formatMs", () => {
  it("formats milliseconds as mm:ss", () => {
    expect(formatMs(9200)).toBe("00:09");
    expect(formatMs(3_725_000)).toBe("62:05");
  });
});
