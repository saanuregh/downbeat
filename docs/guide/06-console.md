# 6. The console

The console is where people see and control jobs. It is built into the scheduler: a scheduler
started with `--console <file>` (or `--local`) serves it on its `--listen` address, beside the RPC
and the health checks. There is nothing else to install or deploy.

```mermaid
flowchart LR
    browser([Browser]) -- HTTPS --> proxy[TLS proxy]
    proxy --> scheduler["Scheduler<br/>console + RPC"]
    scheduler --> postgres[(Postgres)]
```

- The pages are rendered on the server, as plain HTML: tables, facts and forms. The only script
  is a small vendored copy of htmx, which refreshes the live parts of a page.
- The console calls the same operations as the [RPC](07-api-and-client.md), so it shows and does
  exactly what the RPC does.
- It keeps no database of its own: sessions live in encrypted cookies, and the audit names each
  person by email.
- One console serves its own scheduler. For several environments, open each scheduler's console.

## Try it locally

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct
export DOWNBEAT_ENVIRONMENT=dev
<binary> server worker --queues default=4 --local
```

Then open the address the scheduler logs (`listening`); by default it is
<http://127.0.0.1:7400>.

- `--local` skips sign-in and treats every visitor as one stand-in person, `local@localhost`.
- It refuses to listen on an address that is not loopback, and the console answers only requests
  whose `Host` names this machine, so another site cannot reach it through the browser.
- `mise run demo` does the same with the market example and a throwaway Postgres.

## Deploy it

1. **Register the console with your identity provider** as an OpenID Connect client using the
   authorization-code flow. Its redirect URI is `<public_url>/auth/callback`.
2. **Make a cookie key.** Sessions and sign-ins in progress live in cookies encrypted with this
   key. `openssl rand -base64 64` prints one. Keep it in your secret store. Changing it signs
   everyone out.
3. **Write the console file**:

   ```toml
   public_url = "https://jobs.example.com"
   cookie_key_env = "CONSOLE_COOKIE_KEY"

   [sign_in]
   issuer = "https://login.example.com"
   client_id = "downbeat"
   client_secret_env = "CONSOLE_OIDC_SECRET"
   allowed_domains = ["example.com"]
   ```

   Every field, its default and its checks are in the
   [configuration reference](../reference/configuration.md#the-console-file). Secrets never go in
   this file: the client secret and the cookie key come from the environment variables it names.
4. **Start the scheduler with it**:

   ```sh
   CONSOLE_OIDC_SECRET=… CONSOLE_COOKIE_KEY=… \
     <binary> server --listen 10.0.0.5:7400 --console /etc/market/console.toml
   ```

   `--console` (or `DOWNBEAT_CONSOLE`) needs `--listen`. `--callers` is optional with it; without
   one, the RPC accepts no key. See the [service files](05-running.md#example-service-files).
5. **Put it behind HTTPS.** `public_url` must be `https`, except plain `http` on this machine.
   The session cookie is marked `Secure`, so browsers send it only over an encrypted connection.

A file written for the separate console of earlier versions is refused, naming the first field
it does not know.

## Signing in

The console uses OpenID Connect with the authorization-code flow, PKCE (`S256`), `state` and
`nonce`. It holds no passwords.

- At start it reads the provider's configuration from the issuer's discovery document.
- The identity token must carry a verified `email`; groups are read from the claim named by
  `groups_claim`.
- A person may sign in when their email's domain is in `allowed_domains`, or one of their groups
  is in `allowed_groups`. The console refuses to start with both lists empty.
- **Whoever may sign in may do everything.** There are no access lists or scopes; the identity
  provider decides who gets in. Keep `allowed_domains` and `allowed_groups` to the people who
  run jobs.
- What the callback must check waits for ten minutes in an encrypted `downbeat_sign_in` cookie.
- The session is an encrypted cookie, `downbeat_session`, that scripts cannot read (`HttpOnly`,
  `Secure`, `SameSite=Lax`, with the `__Host-` prefix). It ends after `session_idle_hours` without
  use or after `session_absolute_hours` in all. Signing out clears it; because the console keeps
  no list of sessions, changing the cookie key is the way to end every session at once.
- Every form a page posts carries the session's CSRF token in a hidden field.
- The pages send a strict Content Security Policy: scripts, styles and form posts only from the
  console itself.
- The log records each sign-in, sign-out and refused sign-in, with who it was. What people do to
  jobs is in the scheduler's audit, under their email.

The sign-in flow is tested end to end against a small fake provider
([`tests/e2e/tests/sign_in/signing_in.rs`](../../tests/e2e/tests/sign_in/signing_in.rs)) and against
[Dex](https://dexidp.io) ([`tests/e2e/tests/sign_in/dex.rs`](../../tests/e2e/tests/sign_in/dex.rs)).
The [specification](../spec.md#15-the-console) has the exact rules.

## The screens

The top bar links the sections. Every time a page shows is in the definition's zone, and the line
under each page's heading names that zone.

| Screen | Shows | Actions |
| --- | --- | --- |
| Overview | What needs attention now: how much is running and queued, jobs whose last run failed, schedules that cannot fire, what is running (slow ones marked), overdue jobs, and what is paused. Each count links to what it counts. | |
| Jobs | Every job: its last and next run, pipeline, queue, and whether it is paused or overdue. **Find** keeps jobs whose name, pipeline or description holds the text. | |
| Job | One job: its last run and its reason, its facts, what starts it, its policies, input and output, schedules, recent runs and backfills. | Start, run a schedule now, pause or resume the job or one of its schedules, and backfill (a [dated job](02-jobs.md#dated-jobs) that is not `latest_date_only`). |
| Runs | Runs, filtered by status, why, job, pipeline, queue, starter, date, a time window or an input field, a page at a time. The filters after job and pipeline fold under **More filters**, which opens when one of them is set. | |
| Run | One run: its status, reason and progress first, then its facts, input and output, calls and logs. | Cancel, check now, retry this step, restart from here, mark as succeeded. |
| Chain | One chain job by job, with each run's reason or why a job has none. | Cancel the chain. |
| Pipelines | Every pipeline with its jobs and how its latest chains went. | |
| Pipeline | One pipeline's jobs and links as a table, each job's status in its newest chain, and its recent chains. | |
| Queues | What waits on each queue and why, the workers serving it, and its pause. | Pause or resume a queue, or everything. |
| Calendar | Every occurrence of every schedule on a date, with days off, dated overrides and pauses. A schedule that fires more than once that day is one row that counts what its occurrences became; **Show each** lists them one by one. | Turn a date off for some schedules, and remove such an override. |
| Report | How each job did over the last days: runs and failures per day, failure rate and times, then yesterday's failed runs and runs that succeeded with warnings. | |
| Audit | Who did what to jobs, newest first. | |

While everything is paused, the Overview and every Job screen say so at the top, as Queues does.

Filters, finds and pages live in the address, so a reload, the Back button or a shared link keeps
them.

### Every action shows a preview

Each action is a form. Posting it first shows a preview page: what the action would do, one
sentence per effect, and for a start that ignores conditions, the conditions that are false now.
Nothing changes until **Confirm**, which posts the same fields again. A refusal shows why, with a
link back. This is the same preview the RPC answers to `preview: true`.

### Live refresh

While a page shows queued or running work, its live part reads itself again every few seconds,
so a run's status, a job's runs and the Overview move on by themselves. It stops when nothing shown
is unfinished. Reload the page to read everything at once.

### Starting a job by hand

The Job screen's **Start** opens a form built from the job's input type, filled in from its last
run; a link per schedule fills it with the input that schedule gives a run now:

- One control per field of the input's shape, with its doc comment. An enum field is a select, a
  list of an enum is a set of checkboxes, and an input without fields is a JSON box.
- A dated job's form asks for the date the run is for. Times are read in the definition's zone.
- Each start option says what it does.
- A value that cannot be read shows its error beside the field, and the form keeps what was
  typed.
