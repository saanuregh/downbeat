// Refreshes the page's live section as often as the sidebar's choice says, which it keeps in a cookie
// for the server to show again, and says under the choice when the page is from.
(() => {
  // How soon to look again while text on the page is selected.
  const HELD_MS = 5000;
  const TIMEOUT_MS = 30000;
  const YEAR_S = 31536000;
  const PARTIAL_HEADER = "X-Downbeat-Partial";
  const REDIRECT_HEADER = "X-Downbeat-Redirect";
  const PAUSED = "Paused while text is selected";
  const OFFLINE = "Not updating, trying again";
  const GONE = "No longer found";
  const NOTHING_LIVE = "This page does not refresh";

  const choice = document.querySelector("select[data-refresh]");
  const said = document.querySelector("[data-refresh-said]");
  let section = document.querySelector("section[data-live-url]");
  let timer = null;
  let stopped = false;
  // Counts the choices made, so an answer asked for under an earlier one is dropped.
  let round = 0;

  if (!choice) return;

  const every = () => Number(choice.value) * 1000;

  // The time of day in the zone of the page's other times.
  function clock() {
    const parts = { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" };
    try {
      return new Date().toLocaleTimeString("en-GB", { ...parts, timeZone: choice.dataset.zone });
    } catch (_) {
      return new Date().toLocaleTimeString("en-GB", parts);
    }
  }

  const updated = () => `Updated ${clock()}`;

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

  // What the reader ticked and unfolded in `root`, each by its id.
  function choices(root) {
    const boxes = [...root.querySelectorAll("input[type=checkbox][id]")].map((box) => [box.id, box, "checked"]);
    const folds = [...root.querySelectorAll("details > summary[id]")].map((head) => [head.id, head.parentElement, "open"]);
    return [...boxes, ...folds];
  }

  // Puts `next` in the place of `section`, leaving the reader where they are: the focus, without
  // scrolling to it, how far each box inside is scrolled, and what is ticked and unfolded.
  function swap(section, next) {
    const active = document.activeElement;
    const focusedId = active && section.contains(active) ? active.id : "";
    const scrolled = new Map(scrollers(section).map(([key, box]) => [key, [box.scrollLeft, box.scrollTop]]));
    const chosen = new Map(choices(section).map(([id, element, what]) => [id, element[what]]));
    for (const [id, element, what] of choices(next)) if (chosen.has(id)) element[what] = chosen.get(id);
    section.replaceWith(next);
    if (focusedId) document.getElementById(focusedId)?.focus({ preventScroll: true });
    for (const [key, box] of scrollers(next)) {
      const at = scrolled.get(key);
      if (at) [box.scrollLeft, box.scrollTop] = at;
    }
    document.dispatchEvent(new Event("downbeat:swapped"));
  }

  // Asks for the page again and swaps in the section's new copy; what to say of it.
  async function refresh(mine) {
    try {
      const response = await fetch(section.dataset.liveUrl, {
        headers: { [PARTIAL_HEADER]: "1" },
        credentials: "same-origin",
        signal: AbortSignal.timeout(TIMEOUT_MS),
      });
      if (mine !== round) return "";
      const redirect = response.headers.get(REDIRECT_HEADER);
      if (redirect) {
        window.location.assign(redirect);
        return "";
      }
      if (response.status === 404) {
        stopped = true;
        return GONE;
      }
      if (!response.ok) return OFFLINE;
      const doc = new DOMParser().parseFromString(await response.text(), "text/html");
      if (mine !== round) return "";
      const next = doc.getElementById(section.id);
      if (!next) return OFFLINE;
      // Text may have been selected while the answer was on its way.
      if (selected(section)) return PAUSED;
      if (!next.isEqualNode(section)) {
        swap(section, next);
        section = next;
      }
      return updated();
    } catch (_) {
      // The network failed, or no answer came in time; the next tick tries again.
      return OFFLINE;
    }
  }

  async function tick(mine) {
    clearTimeout(timer);
    if (stopped || document.hidden) return;
    const now = selected(section) ? PAUSED : await refresh(mine);
    if (mine !== round) return;
    said.textContent = now;
    if (!stopped && !document.hidden) schedule(now === PAUSED ? HELD_MS : every());
  }

  function schedule(delay) {
    const mine = round;
    clearTimeout(timer);
    timer = setTimeout(() => tick(mine), delay);
  }

  function start() {
    round += 1;
    stopped = false;
    clearTimeout(timer);
    if (every() === 0) said.textContent = "";
    else if (!section) said.textContent = NOTHING_LIVE;
    else if (!document.hidden) schedule(every());
  }

  document.addEventListener("visibilitychange", () => {
    round += 1;
    clearTimeout(timer);
    if (!document.hidden && !stopped && every() > 0 && section) tick(round);
  });

  choice.addEventListener("change", () => {
    const secure = window.location.protocol === "https:" ? "; secure" : "";
    document.cookie = `${choice.dataset.refresh}=${choice.value}; path=/; max-age=${YEAR_S}; samesite=lax${secure}`;
    start();
    // The page may be old by now, so a new choice brings it up to date at once.
    if (every() > 0 && section && !document.hidden) tick(round);
  });

  if (every() > 0 && section) said.textContent = updated();
  start();
})();
