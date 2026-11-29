# The console's HTTP contract

What the console server gives its screens. Everything is same-origin JSON with the session cookie,
which the console encrypts and the screens never read.
Errors are `{ "error": "<code>", "message": "<sentence>" }` with a 4xx/5xx status.

## Session

- `GET /api/me` →
  ```json
  { "person": { "email": "asha@example.com", "name": "Asha" },
    "csrf_token": "…",
    "local": false,
    "schedulers": [ { "name": "production", "label": "Production",
                      "scope": "operate", "reachable": true, "api_version": 1,
                      "supported": true } ] }
  ```
  `scope` is `read`, `operate`, `administer`, or `null` (no grant: the scheduler is listed but
  nothing in it is shown). 401 when not signed in: the screens then send the browser to
  `/auth/login?return=<path>`.
- Every request that is not a GET must carry the header `x-csrf-token: <csrf_token>`.
- `POST /auth/logout` clears the session cookie (204), and needs the CSRF token like any change
  (403 without it); then go to `/`.

## A scheduler's control API

`/api/schedulers/{name}/v1/…` forwards to that scheduler's control API (`/v1/…`), signed for the
signed-in person. Method, query and JSON body pass through; the response is the scheduler's. The
request and response types are in `crates/downbeat-api/src/types.rs`; the endpoints are in
`crates/downbeat/src/api/mod.rs` (`router`). Every action accepts `?preview=true` and then returns
`Preview { effects: string[], false_conditions: string[] }` without changing anything.

## What the console no longer serves

The console keeps no state ([decision 88](decisions.md#88-the-console-keeps-no-state)), so it has
no endpoints for grants (`/api/grants`), people (`/api/people`), its own audit (`/api/audit`) or
preferences (`/api/preferences`); each answers 404.

- Grants are `[[grant]]` tables in the
  [configuration file](reference/configuration.md#the-console-configuration-file); `GET /api/me`
  gives the signed-in person's scope on each scheduler.
- Sign-ins, sign-outs and refusals are lines in the console's log. What people did to jobs is the
  scheduler's audit: `/api/schedulers/{name}/v1/audit`.
- The screens keep the time zone in the browser's `localStorage`.
