(() => {
  const POLL_MS = 5000;
  const TIMEOUT_MS = 30000;
  const PARTIAL_HEADER = "X-Downbeat-Partial";
  const REDIRECT_HEADER = "X-Downbeat-Redirect";
  const PAUSED = "paused while text is selected";
  const OFFLINE = "not updating, trying again";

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

  // Says beside the section's headings why it stands still, where they say it is live. The next
  // new copy says it is live again.
  function standsStill(section, why) {
    for (const mark of section.querySelectorAll(".live")) {
      mark.classList.add("still");
      mark.textContent = ` · ${why}`;
    }
  }

  function watch(section) {
    let timer = null;

    async function refresh() {
      const url = section.dataset.liveUrl;
      if (!url || !section.isConnected) return;
      if (document.hidden) {
        schedule();
        return;
      }
      if (selected(section)) {
        standsStill(section, PAUSED);
        schedule();
        return;
      }
      let answered = false;
      try {
        const response = await fetch(url, {
          headers: { [PARTIAL_HEADER]: "1" },
          credentials: "same-origin",
          signal: AbortSignal.timeout(TIMEOUT_MS),
        });
        const redirect = response.headers.get(REDIRECT_HEADER);
        if (redirect) {
          window.location.assign(redirect);
          return;
        }
        if (response.ok) {
          const doc = new DOMParser().parseFromString(await response.text(), "text/html");
          answered = true;
          const next = doc.getElementById(section.id);
          // Text may have been selected while the answer was on its way.
          if (selected(section)) {
            standsStill(section, PAUSED);
          } else if (next && !next.isEqualNode(section)) {
            swap(section, next);
            section = next;
          }
        }
      } catch (_) {
        // Network or transient error, or no answer in time; try again on the next tick.
      }
      if (!answered) standsStill(section, OFFLINE);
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
