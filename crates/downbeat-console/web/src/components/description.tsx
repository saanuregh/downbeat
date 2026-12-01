// A job's or field's doc comment, as written in the product: paragraphs with inline code.
import { useLayoutEffect, useRef, useState } from "react";
import { paragraphs } from "../description";

export function Description(props: {
  text: string;
  /** Show three lines, with a button for the rest when there is more. */
  clamp?: boolean;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const [longer, setLonger] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const clamped = props.clamp === true && !open;

  // Measured whenever the box is laid out again: a dialog lays it out after it opens.
  useLayoutEffect(() => {
    const element = box.current;
    if (!props.clamp || !element || open) return undefined;
    const measure = () =>
      setLonger(element.scrollHeight > element.clientHeight + 1);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [props.clamp, open]);

  return (
    <div className={props.className}>
      <div
        ref={box}
        className={clamped ? "description description-clamped" : "description"}
      >
        {paragraphs(props.text).map((spans, index) => (
          <p key={index}>
            {spans.map((span, at) =>
              span.code ? (
                <code key={at} className="code-inline">
                  {span.text}
                </code>
              ) : (
                <span key={at}>{span.text}</span>
              ),
            )}
          </p>
        ))}
      </div>
      {props.clamp && (longer || open) && (
        <button
          type="button"
          className="button button-quiet button-small description-toggle"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          {open ? "Show less" : "Show all"}
        </button>
      )}
    </div>
  );
}
