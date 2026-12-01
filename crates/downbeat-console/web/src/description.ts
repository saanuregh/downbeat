// A doc comment as the console shows it: paragraphs with inline code. Pure, tested without a
// browser.

export interface Span {
  code: boolean;
  text: string;
}

/** A doc comment's paragraphs (blank-line separated), each line joined, with `inline code`. */
export function paragraphs(text: string): Span[][] {
  return text
    .split(/\n\s*\n/)
    .map((paragraph) =>
      paragraph
        .split("\n")
        .map((line) => line.trim())
        .filter((line) => line !== "")
        .join(" "),
    )
    .filter((paragraph) => paragraph !== "")
    .map((paragraph) => {
      const spans: Span[] = [];
      let rest = paragraph;
      for (;;) {
        const match = /`([^`]+)`/.exec(rest);
        if (!match) break;
        if (match.index > 0)
          spans.push({ code: false, text: rest.slice(0, match.index) });
        spans.push({ code: true, text: match[1] ?? "" });
        rest = rest.slice(match.index + match[0].length);
      }
      if (rest !== "") spans.push({ code: false, text: rest });
      return spans;
    });
}
