import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import { getJson } from "./api";

export interface Loaded<T> {
  data: T | undefined;
  error: Error | undefined;
  loading: boolean;
  reload: () => void;
}

/** How often a screen showing unfinished work reads it again. */
export const LIVE_REFRESH_MS = 5_000;

// Bumped after every action, so every load in view reads its data again.
let everything = 0;
const listeners = new Set<() => void>();

/** Makes every load in view fetch again, such as after an action changed what they show. */
export function reloadAll(): void {
  everything += 1;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/**
 * Fetches JSON from `path` and fetches again when the path changes, when `reload` or `reloadAll`
 * is called, and `LIVE_REFRESH_MS` after each answer while `refreshWhile` says the data shows
 * unfinished work. A null path fetches nothing. Data stays shown while the same path reloads, but
 * data for another path is never shown.
 */
export function useLoad<T>(
  path: string | null,
  options: { refreshWhile?: (data: T) => boolean } = {},
): Loaded<T> {
  const all = useSyncExternalStore(subscribe, () => everything);
  const [generation, setGeneration] = useState(0);
  const [data, setData] = useState<{ path: string; value: T }>();
  const [settled, setSettled] = useState<{ request: string; error?: Error }>();
  const request = path === null ? null : `${all} ${generation} ${path}`;
  const settledNow = request !== null && settled?.request === request;
  const shown =
    data !== undefined && data.path === path ? data.value : undefined;
  const live = shown !== undefined && (options.refreshWhile?.(shown) ?? false);

  useEffect(() => {
    if (path === null || request === null) return undefined;
    const abort = new AbortController();
    getJson<T>(path, abort.signal)
      .then((value) => {
        setData({ path, value });
        setSettled({ request });
      })
      .catch((caught: unknown) => {
        if (abort.signal.aborted) return;
        setSettled({
          request,
          error: caught instanceof Error ? caught : new Error(String(caught)),
        });
      });
    return () => abort.abort();
  }, [path, request]);

  // Timed from the last answer, so a slow answer is never cut off by the next refresh; a hidden
  // tab waits until it is shown again.
  useEffect(() => {
    if (!live || !settledNow) return undefined;
    let due = false;
    const refresh = () => setGeneration((value) => value + 1);
    const timer = window.setTimeout(() => {
      if (document.hidden) due = true;
      else refresh();
    }, LIVE_REFRESH_MS);
    const visible = () => {
      if (due && !document.hidden) refresh();
    };
    document.addEventListener("visibilitychange", visible);
    return () => {
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [live, settledNow]);

  const reload = useCallback(() => setGeneration((value) => value + 1), []);
  return {
    data: shown,
    error: settledNow ? settled?.error : undefined,
    loading: request !== null && !settledNow,
    reload,
  };
}

/** The current time, refreshed every `everyMs` so "now" markers and running durations move on. */
export function useNow(everyMs = 30_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), everyMs);
    return () => window.clearInterval(timer);
  }, [everyMs]);
  return now;
}
