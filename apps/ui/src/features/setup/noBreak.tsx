import type { ReactNode } from "react";

/**
 * The sentence with every `word` in a no-break span, so a hyphenated button name such as
 * "Re-check" never splits across two lines. The text itself is unchanged.
 */
export function withNoBreak(text: string, word: string): ReactNode {
  if (!word || !text.includes(word)) return text;
  const parts = text.split(word);
  return parts.flatMap((part, index) =>
    index === 0
      ? [part]
      : [
          <span key={index} className="nobreak">
            {word}
          </span>,
          part,
        ],
  );
}
