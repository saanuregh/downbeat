(() => {
  const POLL_MS = 5000;
  const PARTIAL_HEADER = "X-Downbeat-Partial";
  const REDIRECT_HEADER = "X-Downbeat-Redirect";

  // Whether the reader has text of the section selected, which a new copy would take away.
  function selected(section) {
    const selection = window.getSelection();
    return !selection.isCollapsed && selection.rangeCount > 0 && selection.getRangeAt(0).intersectsNode(section);
  }

  // What scrolls inside `root`, each with a key its new copy has too: the wide tables and the long
  // boxes, counted by name because a page may show several of one name, or fewer than before.
  function scrollers(root) {
    const seen = new Map();
    return [...root.querySelectorAll(".table-wrap, pre")].map((box) => {
      const name = `${box.localName} ${(box.querySelector("table") ?? box).dataset.test}`;
      const nth = seen.get(name) ?? 0;
      seen.set(name, nth + 1);
      return [`${name} ${nth}`, box];
    });
  }

  // Puts `next` in the place of `section`, leaving the reader where they are: the focus, without
  // scrolling to it, and how far each box inside is scrolled.
  function swap(section, next) {
    const active = document.activeElement;
    const focusedId = active && section.contains(active) ? active.id : "";
    const scrolled = new Map(scrollers(section).map(([key, box]) => [key, [box.scrollLeft, box.scrollTop]]));
    section.replaceWith(next);
    if (focusedId) document.getElementById(focusedId)?.focus({ preventScroll: true });
    for (const [key, box] of scrollers(next)) {
      const at = scrolled.get(key);
      if (at) [box.scrollLeft, box.scrollTop] = at;
    }
  }

  function watch(section) {
    let timer = null;

    async function refresh() {
      const url = section.dataset.liveUrl;
      if (!url || !section.isConnected) return;
      if (document.hidden || selected(section)) {
        schedule();
        return;
      }
      try {
        const response = await fetch(url, {
          headers: { [PARTIAL_HEADER]: "1" },
          credentials: "same-origin",
        });
        const redirect = response.headers.get(REDIRECT_HEADER);
        if (redirect) {
          window.location.assign(redirect);
          return;
        }
        if (response.ok) {
          const doc = new DOMParser().parseFromString(await response.text(), "text/html");
          const next = doc.getElementById(section.id);
          // Text may have been selected while the answer was on its way.
          if (next && !next.isEqualNode(section) && !selected(section)) {
            swap(section, next);
            section = next;
          }
        }
      } catch (_) {
        // Network or transient error; try again on the next tick.
      }
      if (section.dataset.liveUrl && section.isConnected) schedule();
    }

    function schedule() {
      clearTimeout(timer);
      timer = setTimeout(refresh, POLL_MS);
    }

    schedule();
  }

  for (const section of document.querySelectorAll("section[data-live-url]")) {
    watch(section);
  }
})();
