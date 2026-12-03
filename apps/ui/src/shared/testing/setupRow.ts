import { screen } from "@testing-library/react";

const TITLE = ".step__title";

/**
 * The Setup row with this title. A title can appear twice (the Permissions card repeats
 * "Microphone"): the first row in page order is returned, which is the one in the first card.
 */
export function setupRow(title: string): HTMLElement {
  const [first] = screen.getAllByText(title, { selector: TITLE });
  return first.closest("li") as HTMLElement;
}

/** Same as `setupRow`, for a page that is still loading. */
export async function findSetupRow(title: string): Promise<HTMLElement> {
  const [first] = await screen.findAllByText(title, { selector: TITLE });
  return first.closest("li") as HTMLElement;
}

/**
 * The fix sentences of a row, by their full text. "Re-check" sits in its own no-break span, so
 * `getByText` cannot match the whole sentence: read the text content instead.
 */
export function fixSentences(row: HTMLElement): string[] {
  return [...row.querySelectorAll(".setup-fix")].map((el) => el.textContent ?? "");
}
