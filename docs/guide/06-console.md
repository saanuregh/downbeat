# 6. The console

The console is where people see and control jobs. It is a separate program, `downbeat-console`,
the same for every product. It signs people in, decides what each person may do, serves the
screens, and talks to one or more schedulers through their control API. It contains no product
code, has no credentials to your product's data and keeps no database: it holds a signing key per
scheduler and a key for its cookies, and reads who may do what from its configuration file.

```mermaid
flowchart LR
    browser([Browser]) -- HTTPS --> console[downbeat-console]
    console -- signed requests --> scheduler["Scheduler<br/>control API"]
    scheduler --> postgres[(Postgres)]
```

The browser never talks to a scheduler and never holds a scheduler token. For every request, the
console checks the person's grants, then signs a request naming that person as the actor, with
exactly the scope they hold. The scheduler checks it again.

## Try it locally

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct
export DOWNBEAT_ENVIRONMENT=dev
<binary> scheduler worker --queues default=4 --local
downbeat-console --local
```

`--local` on the scheduler makes it trust a published development key and listen on
`127.0.0.1:7400`. On the console, it uses that key, skips sign-in, and treats every visitor as
one stand-in person who administers everything. It listens on `127.0.0.1:7401` and connects to
`http://127.0.0.1:7400` (change these with `--listen` and `--scheduler`). Both programs refuse
`--local` unless they listen on a loopback address, so the development key is worthless anywhere
else.

## Get it

Each release attaches the console to the repository's
[GitHub releases](https://github.com/downbeat-rs/downbeat/releases), for Linux on x86_64 and
aarch64, with the screens built in. It is not on crates.io, because a crate would come without
them.

```sh
version=v0.1.0 target=x86_64-unknown-linux-gnu
base=https://github.com/downbeat-rs/downbeat/releases/download/$version
curl -LO "$base/downbeat-console-$version-$target.tar.gz"
curl -LO "$base/downbeat-console-$version-$target.tar.gz.sha256"
sha256sum -c "downbeat-console-$version-$target.tar.gz.sha256"
tar -xzf "downbeat-console-$version-$target.tar.gz"
```

The archive holds the `downbeat-console` binary, its README and the license. It needs glibc 2.35
or newer (Ubuntu 22.04, Debian 12 and later).

To build it yourself instead: the screens are a React app built with Bun, and their built files
are compiled into the binary, so there is still one file to deploy:

```sh
cd crates/downbeat-console/web && bun install --frozen-lockfile && bun run build && cd -
cargo build --release -p downbeat-console
```

`mise run web` does the first step. A console built without the screens still serves its API,
and its pages say that the screens were not built.

## Deploy it

1. **Make a cookie key.** Sessions and sign-ins in progress live in cookies the console encrypts
   with this key, so it needs no database:

   ```sh
   downbeat-console keygen --cookie-key
   ```

   This prints 64 random bytes in base64. Keep it in your secret store and give it to the console
   in the variable `cookie_key_env` names. Changing it signs everyone out.
2. **Make a key pair** for each scheduler it will connect to (or one for all):

   ```sh
   downbeat-console keygen /secrets/console-production.pem
   ```

   This writes the private key (PKCS#8 PEM, readable by its owner only, and never overwriting an
   existing file) and prints the public key. Keep the private key in your secret store.
3. **Trust the console on each scheduler.** Add it to the scheduler's
   [callers file](../reference/configuration.md#the-callers-file):

   ```toml
   audience = "market-production"

   [[caller]]
   name = "console"
   keys = ["<the printed public key>"]
   max_scope = "administer"
   acts_for_people = true
   ```

   `acts_for_people = true` lets the console's tokens name a person as the actor. Without it, a
   caller may only act as itself. `max_scope` caps what any person can do through this console on
   this scheduler.
4. **Register the console with your identity provider** as an OpenID Connect client using the
   authorization-code flow. Its redirect URI is `<public_url>/auth/callback`.
5. **Write the configuration file** and start it:

   ```sh
   CONSOLE_OIDC_SECRET=… CONSOLE_COOKIE_KEY=… \
     downbeat-console --config /etc/downbeat/console.toml
   ```

6. Put it behind HTTPS. The session cookie is marked `Secure`, so browsers send it only over an
   encrypted connection.

### Configuration file

```toml
listen = "0.0.0.0:7401"
public_url = "https://jobs.example.com"
first_administrators = ["ops-lead@example.com"]
cookie_key_env = "CONSOLE_COOKIE_KEY"

[sign_in]
issuer = "https://login.example.com"
client_id = "downbeat-console"
client_secret_env = "CONSOLE_OIDC_SECRET"
allowed_domains = ["example.com"]

[[scheduler]]
name = "production"
url = "https://scheduler.internal:7400"
audience = "market-production"
key_file = "/secrets/console-production.pem"

[[grant]]
scheduler = "production"
to_group = "job-operators"
scope = "operate"
```

Every field, its default and its checks are in the
[configuration reference](../reference/configuration.md#the-console-configuration-file). Secrets
never go in this file: the client secret, the cookie key and the signing keys come from the
environment or from files it names.

## Signing in

The console uses OpenID Connect with the authorization-code flow, PKCE (`S256`), `state` and
`nonce`. It holds no passwords.

- At start it reads the provider's configuration from the issuer's discovery document. It accepts
  identity tokens signed with any asymmetric algorithm the provider lists, never `none` or a
  shared-secret (HMAC) algorithm.
- It asks for the `openid`, `email` and `profile` scopes. The identity token must carry an
  `email`; groups are read from the claim named by `groups_claim`.
- A person may sign in when their email's domain is in `allowed_domains`, or one of their groups
  is in `allowed_groups`. The console refuses to start with both lists empty.
- What the callback must check (the state, the PKCE verifier and the nonce) waits for ten minutes
  in an encrypted `downbeat_sign_in` cookie, which the callback clears.
- The session is an encrypted cookie that scripts cannot read
  (`HttpOnly; Secure; SameSite=Strict`), holding the person's email, name, the groups some grant
  names, and its times. A session ends after `session_idle_hours` without use or after
  `session_absolute_hours` in all. Signing out clears the browser's cookie; because the console
  keeps no list of sessions, a copy of the cookie taken earlier works until those limits, and
  changing the cookie key is the way to end every session at once. A sign-in whose session would
  not fit in the 4 KB browsers keep for a cookie (a very long name, or very many long granted
  groups) is refused with a message, rather than lost silently.
- Every request that is not a GET, and signing out, must carry the session's CSRF token in an
  `x-csrf-token` header.
- The console's log is its audit: each sign-in and sign-out, each refused sign-in with its reason,
  and each refused request, with who it was
  ([`RUST_LOG`](../reference/cli.md#downbeat-console) keeps them at the default `info`).

The sign-in flow is tested end to end against a small fake provider that checks PKCE and signs
Ed25519 tokens ([`tests/e2e/tests/sign_in.rs`](../../tests/e2e/tests/sign_in.rs)), and against a
real one, [Dex](https://dexidp.io), whose login form the test fills in
([`tests/e2e/tests/sign_in_dex.rs`](../../tests/e2e/tests/sign_in_dex.rs); it needs
`DOWNBEAT_TEST_DEX`, which `mise-tasks/test-rust` sets when `dex` is on `PATH`, and CI always runs it).

## Who may do what: grants

A **grant**, a `[[grant]]` table in the configuration file, gives a person (`to`, by email) or a
group the identity provider reports (`to_group`) a scope on one scheduler: `read`, `operate` or
`administer`, the same words as the control API. It covers the whole scheduler: every pipeline and
job.

- With no grant, a person sees the scheduler listed and nothing in it.
- The **first administrators**, listed by email in the configuration, administer every scheduler
  without any grant, so the console can never be locked.
- Grants are read on every request. To give or take away access, edit the file and restart the
  console; a removed grant stops counting at the person's next request. A session keeps only the
  groups some grant named when the person signed in, so a group named in a new grant counts after
  they sign in again.
- Each request carries exactly the scope it needs. A read is signed for `read`; a change for
  `operate`, and again for `administer` if the scheduler says the action needs it.
- The identity provider must report the person's email as verified; grants follow emails.
- The Access screen shows each signed-in person their own scope on every scheduler.

The [specification](../spec.md#15-the-consoles-access-model) has the exact rules, and the
[console contract](../reference/console-contract.md) the console's own HTTP API.

## The screens

Each screen is a view of control API endpoints, and shows only what the person may see. An
action they lack the scope for is not offered, and every action shows its preview before it is
confirmed. When the console connects to several schedulers, one is in view at a time.

| Screen | Answers |
| --- | --- |
| Overview | Is anything failing, stuck, slow, overdue or held right now? Schedules that cannot fire are listed with their latest error and since when, linking to the schedule's job. |
| Report | How each job did over the last 7, 14 or 30 days: runs and failures per day (a day's failures link to that day's failed runs; a day with no failure but warned runs says how many), failure rate, typical and longest time, and yesterday's failed runs and runs that succeeded with warnings, counted from the runs the history still holds. It shows the jobs that ran in those days unless you ask for every job, and finds a job by name. |
| Calendar | What runs on a date, after day rules, overrides and pauses, found by schedule or job; on today, **Now** scrolls to the next entry still to come. A dated override turning a date off is added here. |
| Pipelines and Pipeline | Each pipeline's jobs and links, coloured by its recent chains. |
| Chain | One chain job by job, with reasons, "retry this step", and cancel. |
| Jobs and Job | What exists, each job with its summary, found by name, pipeline or description; for one job, its description, what starts it, its policies, its runs; start, pause, backfill (a [dated job](02-jobs.md#dated-jobs) that is not `latest_date_only`), and run one of its schedules now; for a dated job, its last 30 dates, each succeeded, failed, skipped, missing, off, queued or running, a missing or failed one opening Backfill from that date. |
| Runs | One list of runs, filtered by status, reason, job, pipeline, queue (with the names suggested), a time window (From and To, in your zone) or an input field. |
| Run | The reason first, then the job's description, timing, every call, warnings, progress, input, output, error and logs; cancel, check now, retry, restart (a new start with the run's input), mark as succeeded. |
| Queues | Queued and running per queue, why the queued ones wait, the workers serving each; pause. |
| Audit | Who did what to jobs, from the scheduler's audit. The console's own events are in its log. |
| Access | Your scope on each scheduler. Grants are changed in the configuration file. |

The text of a find box, and the Report's "every job", are kept in the address, so a reload, the
back button or a shared link keeps them.

The screens keep up with the scheduler:

- After any action, everything on the screen is read again.
- While a screen shows queued or running work, it reads that work every 5 seconds, so a run's
  status, a job's runs and dates, the queue counts and the Overview move on by themselves. It
  stops when nothing shown is unfinished, and while the browser tab is hidden.
- **Refresh**, where a screen has it, reads everything at once.

### Starting a job by hand

The Job screen's **Start…** opens a form built from the job's input type, filled in from its last
run. Its fields come from the job's input shape (`JobView.input`), and each field's editor from
the job's JSON Schema (`JobView.input_schema`):

- Each field says its type in plain words (the Rust type is its tooltip) and shows its doc
  comment. An enum field is a select, and a list of an enum is a set of checkboxes.
- An empty field shows no mistake until it has been changed, and a value that cannot be read shows
  one at once; the footer names the fields to fill in or correct.
- **Same input as a schedule** fills the input the schedule would give a run started when the Job
  screen loaded, and a linked job can take a parent's latest output.
- Each start option says what it does. The timeout is typed as `90s`, `10m` or `1h30m`.
- **What this sends** shows the request, and the same start as a `downbeat call` command to copy
  into a script.

## Versions

The console and a scheduler are released separately, so the control API is versioned. A console
supports the API version it was built with and the one before. `GET /api/me` reports each
scheduler's version and whether it is supported.
