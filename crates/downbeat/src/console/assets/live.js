(() => {
  const POLL_MS = 5000;
  const PARTIAL_HEADER = "X-Downbeat-Partial";
  const REDIRECT_HEADER = "X-Downbeat-Redirect";

  function watch(section) {
    let timer = null;

    async function refresh() {
      const url = section.dataset.liveUrl;
      if (!url || !section.isConnected) return;
      if (document.hidden) {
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
          if (next) {
            const active = document.activeElement;
            const focusedId = active && section.contains(active) && active.id ? active.id : null;
            section.replaceWith(next);
            section = next;
            if (focusedId) {
              const target = document.getElementById(focusedId);
              if (target) target.focus();
            }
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
