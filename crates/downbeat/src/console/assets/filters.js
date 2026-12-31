// Applies a filter as soon as it is chosen, where the page alone needs its Apply button. A choice made with the
// pointer applies at once. From the keyboard, where a select changes with every arrow key, Enter applies it, and
// a box that was typed in also applies with a press on the page outside it. The filters are forms of class "filters"
// (`filters.rs`), and the controls that belong to one from elsewhere.
(() => {
  const FOCUS = "downbeat-filter-focus";
  // The keys that open a control's list. What is picked there ends in a change without another key of the page's.
  // On a Mac the arrows alone open a select's; in a date they step it everywhere.
  const OPENERS = new Set(["Enter", " ", "F4"]);
  const ARROWS_OPEN = /Mac|iPhone|iPad/.test(navigator.platform);
  // What the last press was on, or the control a key opened the list of: a change of that control was picked.
  // Firefox also reports a date typed before when a press leaves it, which is no pick.
  let used = null;
  let byKeyboard = false;

  const selects = (control) => control instanceof HTMLSelectElement;
  const opens = ({ key, altKey, target }) =>
    OPENERS.has(key) || (key.startsWith("Arrow") && (altKey || (ARROWS_OPEN && selects(target))));
  // Find has a button of its own, and leaves the focus to the list it brings.
  const typed = (control) => control instanceof HTMLInputElement && control.type !== "search";
  const isFilter = (control) => (selects(control) || typed(control)) && control.form?.matches(".filters");

  function changed(control) {
    return selects(control) ? !control.selectedOptions[0]?.defaultSelected : control.value !== control.defaultValue;
  }

  // Goes to the list the form asks for. The focus comes back to `control` only after the keyboard, as j, k and
  // the page's other keys do nothing while a filter has it.
  function apply(control) {
    if (!control.reportValidity()) return;
    // A reason belongs to its status, so another status drops it.
    for (const other of control.form.elements) if (other.dataset.of === control.name) other.value = "";
    if (byKeyboard) sessionStorage.setItem(FOCUS, control.id);
    control.form.requestSubmit();
  }

  document.addEventListener("pointerdown", (event) => {
    used = event.target;
    byKeyboard = false;
    const control = document.activeElement;
    if (!typed(control) || !isFilter(control) || !changed(control)) return;
    // A press on another control or a link is for that one: applying would take it away.
    if (!event.target.closest("a, button, input, select, textarea, summary, label")) apply(control);
  }, true);

  document.addEventListener("keydown", (event) => {
    used = opens(event) ? event.target : null;
    byKeyboard = true;
    const control = event.target;
    // An input method finishing a word sends Enter too; that Enter is the word's.
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter" && isFilter(control) && changed(control)) {
      event.preventDefault();
      apply(control);
    }
  }, true);

  document.addEventListener("change", (event) => {
    const control = event.target;
    if (!isFilter(control) || !changed(control) || !control.closest(".field")?.contains(used)) return;
    // A time is picked in parts, so it waits for Enter or a press outside.
    if (selects(control) || control.type === "date") apply(control);
  });

  // An address says only what differs from the page without it: for most filters, that they are set.
  document.addEventListener("formdata", (event) => {
    if (!event.target.matches(".filters")) return;
    for (const [name, value] of [...event.formData]) {
      const usual = event.target.elements.namedItem(name)?.dataset?.usual ?? "";
      if (value === usual) event.formData.delete(name);
    }
  });

  // --- The list under "More" ---

  document.addEventListener("click", (event) => {
    for (const more of document.querySelectorAll("details.more[open]")) {
      if (!more.contains(event.target)) more.open = false;
    }
  });

  document.addEventListener("keydown", (event) => {
    const more = event.key === "Escape" && event.target.closest?.("details.more[open]");
    if (!more) return;
    more.open = false;
    more.querySelector("summary").focus();
  });

  // --- Coming back to the page ---

  // A filter that was cleared waits under "More" again, where it cannot take the focus.
  const back = sessionStorage.getItem(FOCUS);
  if (back) {
    sessionStorage.removeItem(FOCUS);
    const control = document.getElementById(back);
    (control?.closest("details.more")?.querySelector("summary") ?? control)?.focus({ preventScroll: true });
  }
  // A page the browser kept shows what was chosen on the way out; the address says what it lists.
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) for (const form of document.querySelectorAll("form.filters")) form.reset();
  });
})();
