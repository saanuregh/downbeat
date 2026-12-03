# The console's HTTP contract

What the console server gives its screens. Everything is same-origin JSON with the session cookie,
which the console encrypts and the screens never read.
Errors are `{ "error": "<code>", "message": "<sentence>" }` with a 4xx/5xx status.

## Session

- `GET /api/me` answers `Me` (`crates/downbeat-console/src/api.rs`, generated into the screens'
  `types.ts`): the person, the CSRF token, whether the console runs `--local`, and each scheduler
  with the person's scope, whether it answers, and its API version.
  `scope` is `read`, `operate`, `administer`, or `null` (no grant: the scheduler is listed but
  nothing in it is shown). 401 when not signed in: the screens then send the browser to
  `/auth/login?return=<path>`.
- Every request that is not a GET must carry the header `x-csrf-token: <csrf_token>`.
- `POST /auth/logout` clears the session cookie (204), and needs the CSRF token like any change
  (403 without it); then go to `/`.
- The console keeps no state ([decision 88](../decisions.md#88-the-console-keeps-no-state)).
  Grants are `[[grant]]` tables in the
  [configuration file](configuration.md#the-console-configuration-file). Sign-ins, sign-outs and
  refusals are lines in the console's log; what people did to jobs is the scheduler's audit,
  `/api/schedulers/{name}/v1/audit`. The screens keep the time zone in the browser's
  `localStorage`.

## A scheduler's control API

`/api/schedulers/{name}/v1/…` forwards to that scheduler's control API (`/v1/…`), signed for the
signed-in person. Method, query and JSON body pass through; the response is the scheduler's. The
request and response types are in `crates/downbeat-api/src/types.rs`; the endpoints are in
`crates/downbeat/src/api/mod.rs` (`router`). Every action accepts `?preview=true` and then returns
`Preview { effects: string[], false_conditions: string[] }` without changing anything.

In `types.ts`, each closed set of words is a union with the list of its words, such as
`RunStatus` and `RUN_STATUS_WORDS`, and `WAITING_ON_A_CHECK` lists the reasons "check now" applies
to. A field of an answer holding one is `OrNewer<RunStatus>`, any string, because the console and
a scheduler are released separately and a newer scheduler may send a word this console does not
know ([decision 128](../decisions.md#128-closed-sets-of-words-are-enums-end-to-end)).
