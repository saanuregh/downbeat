// The date a dated job's run is for, in the Start form: prefilled with the date a start without
// one would get, and editable.
import { useId, useState } from "react";
import { defaultDate } from "../dates";
import type { JobView } from "../types";

/** The date field and the request field it makes; nothing for an undated job. */
export function useStartDate(job: JobView) {
  const [date, setDate] = useState(() => defaultDate(job.recent_dates) ?? "");
  const ids = { date: useId(), hint: useId() };
  if (!job.dated) return { body: {}, field: null };
  const field = (
    <div className="field">
      <label htmlFor={ids.date}>
        Date <span className="muted">the date this run is for</span>
      </label>
      <input
        id={ids.date}
        type="date"
        value={date}
        aria-describedby={ids.hint}
        onChange={(event) => setDate(event.target.value)}
      />
      <p className="hint" id={ids.hint}>
        {date
          ? `Prefilled with the job's latest date up to today${job.dates ? ` by ${job.dates}` : ""}. `
          : "Left empty, the run is for the job's latest date up to today. "}
        Its children run for the same date.
      </p>
    </div>
  );
  return { body: date ? { for_date: date } : {}, field };
}
