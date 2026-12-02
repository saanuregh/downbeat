// Who is signed in, which scheduler is in view, what they may do there, and their time zone.
import {
  createContext,
  useContext,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { schedulerPath } from "./api";
import { browserTimeZone } from "./format";
import type { Me, SchedulerAccess, Scope } from "./types";

const rank: Record<Scope, number> = { read: 1, operate: 2, administer: 3 };

/** Whether a person holding `have` may do what needs `need`. No grant allows nothing. */
export function allows(have: Scope | null | undefined, need: Scope): boolean {
  return have ? rank[have] >= rank[need] : false;
}

interface Session {
  me: Me;
  zone: string;
  setZone: (zone: string) => void;
}

const SessionContext = createContext<Session | null>(null);

const zoneKey = "downbeat.time_zone";

/** The zone this browser chose before, if storage is on and holds one. */
function savedZone(): string | null {
  try {
    return window.localStorage.getItem(zoneKey);
  } catch {
    return null;
  }
}

function saveZone(zone: string) {
  try {
    window.localStorage.setItem(zoneKey, zone);
  } catch {
    // Storage can be off, as in a private window; the zone then holds until the page reloads.
  }
}

export function SessionProvider(props: { me: Me; children: ReactNode }) {
  const [zone, setZoneState] = useState(() => savedZone() ?? browserTimeZone());
  const value = useMemo<Session>(
    () => ({
      me: props.me,
      zone,
      setZone: (next) => {
        saveZone(next);
        setZoneState(next);
      },
    }),
    [props.me, zone],
  );
  return (
    <SessionContext.Provider value={value}>
      {props.children}
    </SessionContext.Provider>
  );
}

export function useSession(): Session {
  const session = useContext(SessionContext);
  if (!session) throw new Error("useSession is used outside SessionProvider");
  return session;
}

/** The time zone times are shown in. */
export function useZone(): string {
  return useSession().zone;
}

type Query = Record<string, string | number | boolean | null | undefined>;

interface SchedulerInView {
  scheduler: SchedulerAccess;
  can: (need: Scope) => boolean;
  /** A screen of this scheduler: href("/runs") is "/s/<name>/runs". */
  href: (path: string) => string;
  /** An endpoint of this scheduler's control API: api("/runs") is ".../v1/runs". */
  api: (path: string, query?: Query) => string;
  /** The screens of one job, run, pipeline or chain of this scheduler. */
  jobHref: (name: string) => string;
  runHref: (id: string) => string;
  pipelineHref: (name: string) => string;
  chainHref: (id: string) => string;
}

/** The path of a screen of a scheduler. */
export function screenPath(scheduler: string, path = ""): string {
  return `/s/${encodeURIComponent(scheduler)}${path}`;
}

/** The screen of one thing of a scheduler: one("prod", "jobs", "a b") is "/s/prod/jobs/a%20b". */
function one(scheduler: string, kind: string, key: string): string {
  return screenPath(scheduler, `/${kind}/${encodeURIComponent(key)}`);
}

const SchedulerContext = createContext<SchedulerInView | null>(null);

export function SchedulerProvider(props: {
  scheduler: SchedulerAccess;
  children: ReactNode;
}) {
  const value = useMemo<SchedulerInView>(
    () => ({
      scheduler: props.scheduler,
      can: (need) => allows(props.scheduler.scope, need),
      href: (path) => screenPath(props.scheduler.name, path),
      api: (path, query) => schedulerPath(props.scheduler.name, path, query),
      jobHref: (name) => one(props.scheduler.name, "jobs", name),
      runHref: (id) => one(props.scheduler.name, "runs", id),
      pipelineHref: (name) => one(props.scheduler.name, "pipelines", name),
      chainHref: (id) => one(props.scheduler.name, "chains", id),
    }),
    [props.scheduler],
  );
  return (
    <SchedulerContext.Provider value={value}>
      {props.children}
    </SchedulerContext.Provider>
  );
}

export function useScheduler(): SchedulerInView {
  const value = useContext(SchedulerContext);
  if (!value) throw new Error("useScheduler is used outside SchedulerProvider");
  return value;
}
