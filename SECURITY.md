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
| A service with an API key | Call every API method. There are no scopes: a key is trust in that service. |
| A person who signs in to the console | Do everything the console offers. There are no roles: the allowed domains and groups decide who gets in. |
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
  Identity tokens must be signed with RS256; the server refuses to start when the provider does
  not list it. The email must be verified by the
  provider, and its domain or one of the person's groups allowed. Calls to the provider follow no
  redirects and fail after 30 seconds.
- **Console sessions.** The session is an encrypted, authenticated `HttpOnly; Secure;
  SameSite=Lax` cookie with the `__Host-` prefix, limited by idle and absolute lifetimes; the
  console keeps no session store. Every change needs the session's CSRF token, and every page
  sends a strict Content Security Policy and refuses framing.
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

What downbeat does not protect against, and leaves to you:

- A task misusing files, the network or shared credentials: children run as the same user, with
  the same credentials, and are not sandboxed.
- A task using all CPU: there is no CPU limit. Use a one-slot worker in a sized container.
- Transport security: the listener speaks plain HTTP. Put a proxy or load balancer in front that
  terminates TLS, keep the server's port on a private network only the proxy reaches, and serve
  the console over HTTPS. The Rust client refuses plain HTTP except to this machine.
- Key management: keeping each service's API key, the console's client secret and its cookie key
  in a secret store, and rotating API keys by overlap. Changing the cookie key ends every session.
- Who may sign in: the allowed domains and groups, and the identity provider's own security.
- Secrets in data: never put secrets in inputs, outputs, progress, checkpoints or error messages.
  Only the values of secret variables passed to a program are hidden from its output.
- Database roles: the engine needs its own schema only, and `CREATE` on the database to make it the
  first time; what tasks can reach is the product's
  choice.
