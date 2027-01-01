# Security policy

## Reporting a vulnerability

Please do not open a public issue for a security problem. Report it through GitHub's
[private vulnerability reporting](https://github.com/saanuregh/downbeat/security/advisories/new)
with a description, the affected version or commit, and steps to reproduce. Only the maintainers
see it. We aim to acknowledge a report within a few working days, and to agree a disclosure date
with you.

## Supported versions

Until 1.0, only the latest release (and the default branch) receives security fixes.

## Threat model in brief

downbeat runs a product's own code with the product's own credentials. It is built for one
product's environment, not for tenants who distrust each other.

| Party | Trusted to |
| --- | --- |
| Code in the product (tasks and the programs they run, callbacks, schedule, `dates` and `accepts` rules, links' `.when` and `map`) | Do anything; it is reviewed and deployed like any code. |
| A service with an API key | Call every API method by default, or only what `DOWNBEAT_ROLE_*`, `DOWNBEAT_DATABASE_ROLES=true`, or `Definition::access_for` grants it. |
| A person who signs in to the console | Do everything the console offers by default, or only what `DOWNBEAT_ROLE_*`, `DOWNBEAT_DATABASE_ROLES=true`, or `Definition::access_for` grants them. The allowed emails, domains and groups, or the active role authority, decide who gets in. |
| A console admin (`admin` in `downbeat.access_grant`) | View, operate, and grant, update, demote, or revoke non-key access grants from `/access` (never changing their own access or granting `admin`). |
| An operator with `DOWNBEAT_DATABASE_URL` access (`<binary> access`) | Grant, update, or revoke `viewer`, `operator`, `admin`, and `Definition::role` grants (including API keys) in `downbeat.access_grant` when `DOWNBEAT_DATABASE_ROLES=true`. |
| The identity provider | Say who a person is, that their email is verified, and which groups they belong to. |
| Anyone else, including others on the private network | Nothing. |

What downbeat protects against:

- **One run harming others.** Every function run has a child process of its own, killed with its
  process group at its timeout, cancel, a lost lease or the end of the run. Children
  never write to the engine's tables, and a child dies with its worker (parent-death signal).
- **A worker that lost its run still writing.** Every write carries a fencing counter; once a run
  is taken back, the old worker's writes change nothing.
- **Command injection.** A program's arguments are a list passed without a shell; a value can
  never add an argument, and a value that looks like an option is refused unless the program
  allows it. A program starts with an empty environment and gets only the variables it names.
- **Forged API calls.** Every call carries a bearer key. The server holds only each key's SHA-256,
  from `DOWNBEAT_API_KEYS`, compares every hash in full, and answers a missing or unknown key with
  HTTP 401. `keygen` makes keys of 32 random bytes. A refusal of `DOWNBEAT_API_KEYS` never shows
  an item, in case a key was pasted in its place.
- **Untraceable actions.** Every change writes an audit row naming the API key's name or the
  person's email.
- **Runtime changes without review.** The API and the console cannot create or edit tasks,
  schedules, limits, queues or programs. What they change at runtime is runs (start, cancel,
  retry, mark as succeeded), pauses, dated overrides and backfills, each previewed first and
  audited.
- **Console sign-in.** OpenID Connect with the authorization-code flow, PKCE, `state` and `nonce`.
  Identity tokens must be signed with `RS256`, `ES256`, or `EdDSA`; the server refuses to start when
  the provider lists none of them. The email must be verified by the provider, pass any configured
  allowlists (`DOWNBEAT_ALLOWED_DOMAINS`, `DOWNBEAT_ALLOWED_EMAILS`, `DOWNBEAT_ALLOWED_GROUPS`), and
  resolve to at least view access under the active authority before a cookie is issued. Calls to the
  provider follow no redirects and fail after 30 seconds.
- **Console sessions.** The session is an encrypted, authenticated `HttpOnly; Secure;
  SameSite=Lax` cookie with the `__Host-` prefix, limited by idle and absolute lifetimes and capped
  at 3,800 bytes encoded; the console keeps no session store. Every request re-checks configured
  email and domain allowlists, and—when an access authority is active—configured group allowlists
  and the active authority itself: a revoked session clears its cookie and redirects to sign-in,
  while a transient `Definition::access_for` or database-role lookup error answers `503` without
  clearing the cookie.
  Because session cookies hold the group snapshot captured at sign-in, rotate `DOWNBEAT_COOKIE_KEY`
  when changing the access authority, `DOWNBEAT_GROUPS_CLAIM`, or `DOWNBEAT_ALLOWED_GROUPS`. Every
  change needs the session's CSRF token, and every page sends a strict Content Security Policy and
  refuses framing.
- **Access control.** Optional built-in roles from environment variables
  (`DOWNBEAT_ROLE_VIEWER`, `DOWNBEAT_ROLE_OPERATOR`), Postgres-backed multi-role grants
  (`DOWNBEAT_DATABASE_ROLES=true`, supporting `viewer`, `operator`, hybrid `admin`, and custom
  `Definition::role` roles managed via `<binary> access` and the console `/access` UI), or a custom
  `Definition::access_for` hook with typed `AccessArea` boundaries and optional per-queue pause
  grants (`Access::allow_pause_queue`), mutually exclusive at startup. Under
  `DOWNBEAT_DATABASE_ROLES=true`, `/access` is read-only unless a database-privileged operator
  bootstraps an `admin` via `<binary> access grant --role admin`; console admins can grant, edit,
  demote, and revoke other users' roles (never changing their own resolved access, promoting to
  `admin`, or touching API key grants), and every grant or revoke writes a transactional
  `grant_access` / `revoke_access` audit row. Viewing is global; mutating
  operations check permission before input validation or idempotency replay and require a proof
  token to write an audit row. Callers without view access receive `forbidden` on unknown targets
  (no existence oracle and no area or queue names in refusal messages) and cannot sign in to the
  console (`403` with no cookie). Both `DOWNBEAT_DATABASE_ROLES=true` and `Definition::access_for`
  enforce a 5-second lookup timeout with no internal caching and fail closed (`503` on the console,
  `internal` on RPC); `.access_for` also runs behind a panic guard, and any caching or fallback
  belongs to the product.
- **Secrets in settings.** Settings come from `DOWNBEAT_` environment variables, never from flags or files.
  The console's client secret and cookie key are read only from the environment and never shown,
  and the child process that runs a task function does not get them. This stops
  accidental leaks only: a server's or worker's process cannot be inspected by others of its user, so
  task code cannot read its environment through `/proc`, but the worker itself runs `dates` and `accepts` rules
  and links' `.when` and `map`
  (the server runs schedule rules, `dates` rules and `on_event`). To keep the
  secrets from task code, run the console in a `server` process and the tasks in separate `worker`
  processes started without the console's variables.
  A `DOWNBEAT_` variable the binary does not read stops it at start, so a misspelt setting is not
  silently ignored. The value of every secret variable passed to a program is replaced with
  `[redacted]` in its standard output and standard error before they are logged or stored, except a
  value (or a line of one) shorter than four bytes, which would blank ordinary text.
- **The local try-out mode used for real.** `DOWNBEAT_LOCAL=true` trusts a published development key and signs
  in no one, so it listens on a loopback address only, and it answers only requests
  addressed to this machine, and none whose headers (`Forwarded`, `Via`, `X-Forwarded-*`) say they came
  through a proxy. A proxy that adds none of these is not noticed, so never put one in front of it.
  Optional `DOWNBEAT_LOCAL_ROLE` (`viewer`, `operator`, or a `Definition::role` name) previews
  restricted local console and RPC access and is refused unless `DOWNBEAT_LOCAL=true` is set.

What downbeat does not protect against, and leaves to you:

- A task misusing files, the network or shared credentials: children run as the same user, with
  the same credentials, and are not sandboxed.
- A task using all CPU: there is no CPU limit. Use a one-slot worker in a sized container.
- Transport security: the listener speaks plain HTTP. Put a proxy or load balancer in front that
  terminates TLS, keep the server's port on a private network only the proxy reaches, and serve
  the console over HTTPS. The Rust client refuses plain HTTP except to this machine.
- Key management: keeping each service's API key, the console's client secret and its cookie key
  in a secret store, and rotating API keys by overlap. Changing the cookie key ends every session.
- Who may sign in: the allowed emails, domains and groups, and the identity provider's own security.
- Secrets in data: never put secrets in inputs, outputs, progress, checkpoints or error messages.
  Only the values of secret variables passed to a program are hidden from its output.
- Database roles: the engine needs its own schema only, and `CREATE` on the database to make it the
  first time; what tasks can reach is the product's
  choice.
