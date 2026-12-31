// The console's keyboard: the command palette (Ctrl K, ⌘K, / or ?), "g" then a section's key to go
// there, j and k to move between the rows of the page's tables, x to tick the row, f to the page's
// first filter, [ and ] to the first and the next page of a list, and on a page about a day p, n and
// t to the day before, the day after and today. It also ticks several rows at once. The pages work
// without it.
(() => {
  // A whole run id, or the short one the pages show: its last eight characters.
  const RUN_ID = /^(?:[0-9a-f]{8}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i;
  const MAX_MATCHES = 50;
  const GO_PREFIX_MS = 1200;
  // The keys that follow a link of the page, by the link's id.
  const LINK_KEYS = { "[": "pager-first", "]": "pager-next", p: "previous-day", n: "next-day", t: "today" };

  const sections = [...document.querySelectorAll("nav[data-test=sections] a[data-key]")].map((link) => ({
    label: link.textContent.trim(),
    href: link.getAttribute("href"),
    key: link.dataset.key,
    kind: "Page",
  }));
  const template = document.getElementById("palette-items");
  const named = template
    ? [...template.content.querySelectorAll("a")].map((link) => ({
        label: link.textContent.trim(),
        href: link.getAttribute("href"),
        kind: link.dataset.kind,
      }))
    : [];

  if (/Mac|iPhone|iPad/.test(navigator.platform)) {
    for (const kbd of document.querySelectorAll("a.search kbd")) kbd.textContent = "⌘K";
  }

  // Whether keys typed at `target` are text: a field takes them, a checkbox or button does not.
  const NOT_TEXT = new Set(["checkbox", "radio", "button", "submit", "reset", "hidden", "file", "range", "color"]);
  function typing(target) {
    if (!(target instanceof HTMLElement)) return false;
    if (target.isContentEditable || target.closest("textarea, select")) return true;
    return target instanceof HTMLInputElement && !NOT_TEXT.has(target.type);
  }

  // --- The palette ---

  let dialog = null;
  let input = null;
  let list = null;
  let shown = [];
  let selected = 0;

  function build() {
    dialog = document.createElement("dialog");
    dialog.className = "palette";
    dialog.setAttribute("aria-label", "Go to");
    input = document.createElement("input");
    input.type = "text";
    input.placeholder = "Go to a page, task or pipeline, or paste a run id";
    input.setAttribute("aria-label", "Go to");
    input.setAttribute("autocomplete", "off");
    input.setAttribute("spellcheck", "false");
    input.setAttribute("role", "combobox");
    input.setAttribute("aria-controls", "palette-list");
    input.setAttribute("aria-expanded", "true");
    list = document.createElement("ul");
    list.id = "palette-list";
    list.setAttribute("role", "listbox");
    const foot = document.createElement("div");
    foot.className = "palette-foot";
    foot.append(
      keycap("↑"), keycap("↓"), " to move  ", keycap("↵"), " to open  ", keycap("esc"), " to close",
      " · on a page: ", keycap("j"), keycap("k"), " rows  ", keycap("f"), " filter  ", keycap("["), keycap("]"), " pages  ",
      keycap("x"), " tick  ", keycap("p"), keycap("n"), keycap("t"), " days",
    );
    dialog.append(input, list, foot);
    document.body.append(dialog);
    input.addEventListener("input", () => render(input.value));
    input.addEventListener("keydown", onPaletteKey);
    dialog.addEventListener("click", (event) => {
      if (event.target === dialog) dialog.close();
    });
    list.addEventListener("click", (event) => {
      const row = event.target.closest("li[data-index]");
      if (row) open(Number(row.dataset.index), event.ctrlKey || event.metaKey);
    });
  }

  function keycap(text) {
    const kbd = document.createElement("kbd");
    kbd.textContent = text;
    return kbd;
  }

  // Lower case, with underscores and spaces alike, so "daily prices" finds daily_prices.
  function plain(text) {
    return text.toLowerCase().replace(/[\s_]+/g, " ");
  }

  // Whether every character of `query` (already plain) appears in `text` in order, and how
  // tightly: a lower score is a better match, and a plain substring beats a scattered one.
  function score(text, query) {
    const haystack = plain(text);
    const at = haystack.indexOf(query);
    if (at >= 0) return at;
    let position = -1;
    let spread = 0;
    for (const char of query) {
      const next = haystack.indexOf(char, position + 1);
      if (next < 0) return null;
      if (position >= 0) spread += next - position - 1;
      position = next;
    }
    return 100 + spread;
  }

  function items(query) {
    const text = query.trim();
    const needle = plain(text);
    const matches = [...sections, ...named]
      .map((item) => ({ item, rank: needle ? score(item.label, needle) : 0 }))
      .filter((entry) => entry.rank !== null)
      .sort((a, b) => a.rank - b.rank)
      .slice(0, MAX_MATCHES)
      .map((entry) => entry.item);
    const runs = RUN_ID.test(text) ? [{ label: `Open run ${text}`, href: `/runs/${text.toLowerCase()}`, kind: "Run" }] : [];
    const searches = [];
    if (text) {
      searches.push({ label: `Find tasks matching “${text}”`, href: `/tasks?find=${encodeURIComponent(text)}`, kind: "Search" });
      // A link to a task's runs names it whole, so only a task's own name gets this.
      const task = named.find((item) => item.kind === "Task" && item.label.toLowerCase() === text.toLowerCase());
      if (task) {
        searches.push({ label: `Runs of ${task.label}`, href: `/runs?task=${encodeURIComponent(task.label)}`, kind: "Search" });
      }
    }
    return [...runs, ...matches, ...searches];
  }

  function render(query) {
    shown = items(query);
    selected = 0;
    list.replaceChildren(
      ...shown.map((item, index) => {
        const row = document.createElement("li");
        row.id = `palette-item-${index}`;
        row.dataset.index = String(index);
        row.setAttribute("role", "option");
        const label = document.createElement("span");
        label.className = "palette-label";
        label.textContent = item.label;
        const meta = document.createElement("span");
        meta.className = "palette-meta";
        if (item.key) {
          meta.append(keycap("g"), keycap(item.key));
        } else {
          meta.textContent = item.kind;
        }
        row.append(label, meta);
        return row;
      }),
    );
    highlight();
  }

  function highlight() {
    for (const row of list.querySelectorAll("li[data-index]")) {
      const on = Number(row.dataset.index) === selected;
      row.setAttribute("aria-selected", on ? "true" : "false");
      if (on) row.scrollIntoView({ block: "nearest" });
    }
    if (shown.length) {
      input.setAttribute("aria-activedescendant", `palette-item-${selected}`);
    } else {
      input.removeAttribute("aria-activedescendant");
    }
  }

  function open(index, newTab) {
    const item = shown[index];
    if (!item) return;
    if (newTab) {
      window.open(item.href, "_blank", "noopener");
    } else {
      window.location.assign(item.href);
    }
    dialog.close();
  }

  function onPaletteKey(event) {
    // An input method finishing a word sends Enter too; that Enter is the word's, not ours.
    if (event.isComposing || event.keyCode === 229) return;
    const down = event.key === "ArrowDown";
    const up = event.key === "ArrowUp";
    if (down || up) {
      event.preventDefault();
      if (shown.length) selected = (selected + (down ? 1 : shown.length - 1)) % shown.length;
      highlight();
    } else if (event.key === "Enter") {
      event.preventDefault();
      open(selected, event.ctrlKey || event.metaKey);
    }
  }

  function showPalette() {
    if (!dialog) build();
    if (dialog.open) return;
    input.value = "";
    render("");
    dialog.showModal();
    input.focus();
  }

  for (const trigger of document.querySelectorAll("[data-palette]")) {
    trigger.addEventListener("click", (event) => {
      event.preventDefault();
      showPalette();
    });
  }

  // --- Moving between table rows ---

  function rowLinks() {
    return [...document.querySelectorAll("main table tr")]
      .map((row) => row.querySelector("a[href]:not(.button)"))
      // A row folded away cannot take the focus; a browser that cannot tell keeps every row.
      .filter((link) => link && (link.checkVisibility?.() ?? true));
  }

  function moveRow(step) {
    const links = rowLinks();
    if (links.length === 0) return;
    const current = links.findIndex((link) => link.closest("tr")?.contains(document.activeElement));
    const next = current < 0 ? (step > 0 ? 0 : links.length - 1) : Math.min(links.length - 1, Math.max(0, current + step));
    links[next].focus();
    links[next].closest("tr")?.scrollIntoView({ block: "nearest" });
  }

  // --- Ticking rows ---

  // A box with `data-ticks` ticks every row box in the part of the page it heads. It does nothing
  // without this script, so the page leaves it hidden.
  const tickers = [...document.querySelectorAll("input[data-ticks]")].map((all) => ({
    all,
    part: all.closest(".pipeline, .board"),
  }));

  function rowBoxes(part) {
    return [...part.querySelectorAll("td.tick input[type=checkbox]")];
  }

  function countTicks() {
    for (const { all, part } of tickers) {
      const boxes = rowBoxes(part);
      const ticked = boxes.filter((box) => box.checked).length;
      all.hidden = boxes.length === 0;
      all.checked = ticked > 0 && ticked === boxes.length;
      all.indeterminate = ticked > 0 && ticked < boxes.length;
    }
    // Those ticked before that have no row now are posted too.
    const count = document.querySelectorAll("td.tick input:checked, .choices input:checked").length;
    for (const said of document.querySelectorAll("[data-ticked]")) said.textContent = count ? ` ${count}` : "";
    for (const said of document.querySelectorAll("[data-ticked-said]")) said.textContent = count ? `${count} ticked` : "";
  }

  document.addEventListener("change", (event) => {
    const ticker = tickers.find(({ all }) => all === event.target);
    if (ticker) for (const box of rowBoxes(ticker.part)) box.checked = ticker.all.checked;
    if (ticker || event.target.closest?.("td.tick, .choices")) countTicks();
  });
  // The browser may bring ticks back when the reader comes back to the page.
  window.addEventListener("pageshow", countTicks);
  countTicks();

  // --- The keys ---

  let goPending = 0;

  document.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "k") {
      event.preventDefault();
      if (dialog?.open) {
        dialog.close();
      } else {
        showPalette();
      }
      return;
    }
    // AltGr, which some layouts need for / [ and ], reports itself as Ctrl and Alt on Windows.
    const modified = event.ctrlKey || event.metaKey || event.altKey;
    if ((modified && !event.getModifierState("AltGraph")) || event.defaultPrevented) return;
    if (dialog?.open || typing(event.target)) return;
    if (goPending && Date.now() - goPending < GO_PREFIX_MS) {
      goPending = 0;
      const section = sections.find((item) => item.key === event.key);
      if (section) {
        event.preventDefault();
        window.location.assign(section.href);
      }
      return;
    }
    goPending = 0;
    switch (event.key) {
      case "/":
      case "?":
        event.preventDefault();
        showPalette();
        break;
      case "g":
        goPending = Date.now();
        break;
      case "j":
        event.preventDefault();
        moveRow(1);
        break;
      case "k":
        event.preventDefault();
        moveRow(-1);
        break;
      case "f": {
        const filter = document.querySelector(
          "main form.filters :is(input:not([type=hidden]), select)",
        );
        if (filter) {
          event.preventDefault();
          filter.focus();
        }
        break;
      }
      case "x": {
        const box = document.activeElement?.closest("tr")?.querySelector("td.tick input[type=checkbox]");
        if (box) {
          event.preventDefault();
          box.click();
        }
        break;
      }
      case "[":
      case "]":
      case "p":
      case "n":
      case "t": {
        const link = document.getElementById(LINK_KEYS[event.key]);
        if (link) {
          event.preventDefault();
          link.click();
        }
        break;
      }
      default:
    }
  });
})();
