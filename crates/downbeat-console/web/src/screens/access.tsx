// What the signed-in person may do on each scheduler. Grants are set in the console's
// configuration file, so this screen only shows them.
import { PageHeader } from "../components/ui";
import { Link } from "../router";
import { screenPath, useSession } from "../session";
import type { Scope } from "../types";

const allowed: Record<Scope, string> = {
  read: "See everything.",
  operate: "See everything; start, cancel and retry runs.",
  administer:
    "Everything: also pause, override, backfill and mark runs as succeeded.",
};

export function AccessScreen() {
  const { me } = useSession();
  return (
    <>
      <PageHeader
        title="Access"
        subtitle={`What ${me.person.email} may do on each scheduler.`}
      />
      <div className="table-scroll">
        <table className="table">
          <thead>
            <tr>
              <th scope="col">Scheduler</th>
              <th scope="col">Scope</th>
              <th scope="col">You may</th>
            </tr>
          </thead>
          <tbody>
            {me.schedulers.map((scheduler) => (
              <tr key={scheduler.name}>
                <td>
                  {scheduler.scope ? (
                    <Link to={screenPath(scheduler.name)}>
                      {scheduler.label}
                    </Link>
                  ) : (
                    scheduler.label
                  )}
                </td>
                <td>
                  {scheduler.scope ?? <span className="muted">none</span>}
                </td>
                <td>
                  {scheduler.scope ? (
                    allowed[scheduler.scope]
                  ) : (
                    <span className="muted">Nothing; it is listed only.</span>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="note note-neutral">
        {me.local
          ? "This console runs with --local: everyone administers every scheduler, with no sign-in."
          : "Grants are set in the console's configuration file. To change yours, ask whoever runs this console."}
      </p>
    </>
  );
}
