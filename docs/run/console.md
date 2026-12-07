# Console setup

For operators who turn the console on. It covers trying it locally, setting up OpenID Connect
sign-in, the secrets, and how sessions work. What the screens show is in [Screens](../operate/screens.md).

The console is part of the server. A server with `DOWNBEAT_LISTEN` serves it on that address,
beside the API and the health checks, when `DOWNBEAT_CONSOLE_URL` is set or with
`DOWNBEAT_LOCAL=true`. There
is nothing else to install.

- The pages are rendered on the server as plain HTML. The only script is a vendored copy of htmx,
  which refreshes the live parts of a page.
- The console calls the same operations as the [API](../reference/api.md), so it shows and does
  what the API does.
- It keeps no tables of its own: a session is an encrypted cookie, and the audit names each person
  by email.
- A console shows the database and environment of the server that serves it.

## Try it locally

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct
export DOWNBEAT_ENVIRONMENT=dev
export DOWNBEAT_LOCAL=true
<binary> server worker
```

Then open the address the server logs as `listening`, by default <http://127.0.0.1:7400>.

- `DOWNBEAT_LOCAL=true` skips sign-in. Every visitor is one stand-in person, `local@localhost`.
- It listens on `127.0.0.1:7400`, or on `DOWNBEAT_LISTEN`, which must then be a loopback address.
- The console answers only requests whose `Host` is `127.0.0.1`, `localhost` or `[::1]` on that
  port, so another site cannot reach it through the browser.
- `DOWNBEAT_LOCAL=true` is refused with `DOWNBEAT_CONSOLE_URL`.

## Turn it on

1. **Register the console with your identity provider** as an OpenID Connect client that uses
   the authorization-code flow. Its redirect URI is `<console URL>/auth/callback`. The console
   asks for the `openid`, `email` and `profile` scopes.
2. **Make a cookie key.** `openssl rand -base64 64` prints one: 64 random bytes in base64. Keep
   it in your secret store.
3. **Set the variables** on the server, for example in its environment file:

   ```sh
   DOWNBEAT_CONSOLE_URL=https://tasks.example.com
   DOWNBEAT_OIDC_ISSUER=https://login.example.com
   DOWNBEAT_OIDC_CLIENT_ID=downbeat
   DOWNBEAT_OIDC_CLIENT_SECRET=<from your secret store>
   DOWNBEAT_COOKIE_KEY=<from your secret store>
   DOWNBEAT_ALLOWED_DOMAINS=example.com
   DOWNBEAT_LISTEN=10.0.0.5:7400
   ```

   Every variable and its default are in the
   [environment reference](../reference/environment.md#the-console).
4. **Start the server** with `<binary> server`. `DOWNBEAT_LISTEN` above is where it serves the
   console. API keys are optional beside the console; without them, every API call is refused. See the
   [service files](deploy.md#example-service-files).
5. **Put it behind HTTPS** ([TLS at the proxy](deploy.md#the-listener-and-tls)).
   `DOWNBEAT_CONSOLE_URL` must be `https`, or plain `http` on a loopback host such as
   `127.0.0.1`, because the session cookie is sent only over an encrypted connection.

The server checks all of this at start and refuses to start, naming the problem, when:

- a console variable is set without `DOWNBEAT_CONSOLE_URL`;
- `DOWNBEAT_CONSOLE_URL` is set without `DOWNBEAT_LISTEN`;
- neither `DOWNBEAT_ALLOWED_DOMAINS` nor `DOWNBEAT_ALLOWED_GROUPS` lists anyone, because
  otherwise anyone the provider knows could sign in;
- a secret is missing, or the cookie key is not 64 bytes in base64;
- the provider's discovery document cannot be read, or it does not list RS256 for identity tokens
  ([below](#signing-in)).

### Secrets

- `DOWNBEAT_OIDC_CLIENT_SECRET` and `DOWNBEAT_COOKIE_KEY` are never shown, and a task
  function's child process does not get them.
- A refusal names the variable but never shows its value.
- The child process that runs a task function does not get either variable. This stops
  accidental leaks only: task code runs as the same user and can read the worker's own
  environment, and conditions, links' `map` and `on_event` run inside the worker. To keep the
  secrets from task code, run the console in a `server` process and the tasks in separate `worker`
  processes started without the console's variables.
- Every server behind one console URL needs the same cookie key, because each must open the
  cookies the others wrote.
- Changing the cookie key signs everyone out.

### CA certificates

The console calls the identity provider over HTTPS and trusts the operating system's root
certificates. Install them in the server's image (for example the `ca-certificates` package),
or discovery fails at start.

## Signing in

The console uses OpenID Connect with the authorization-code flow, PKCE (`S256`), `state` and
`nonce`. It holds no passwords.

- At start it reads the provider's configuration from
  `<issuer>/.well-known/openid-configuration`.
- It accepts identity tokens signed with RS256 only, whatever else the provider lists, because
  every OpenID Connect provider supports it and a token signed with the client secret could be
  forged. A server whose provider does not list RS256 refuses to start, naming what the provider
  lists.
- It does not follow redirects when it calls the provider, because following them would let the
  console be used for request forgery.
- Each call to the provider fails after 30 seconds without an answer: at start the server then
  refuses to start, and during a sign-in that sign-in fails.
- The identity token must carry an `email` the provider has verified, because the audit names
  people by it.
- A person may sign in when their email's domain is in `DOWNBEAT_ALLOWED_DOMAINS` (in any case),
  or one of their groups is in `DOWNBEAT_ALLOWED_GROUPS`. Groups are read from the claim
  `DOWNBEAT_GROUPS_CLAIM` names, as an array of strings or one string.
- **With Google**, admit your Workspace by its `hd` claim, not by email domain: anyone can
  create a personal Google account with an existing address at your domain, and Google reports
  it as verified, while only accounts your Workspace manages carry `hd`. Set the issuer to
  `https://accounts.google.com`, `DOWNBEAT_GROUPS_CLAIM=hd`,
  `DOWNBEAT_ALLOWED_GROUPS=yourcompany.com`, and no `DOWNBEAT_ALLOWED_DOMAINS`.
- **Whoever may sign in may do everything.** There are no roles or access lists; the identity
  provider decides who gets in. Keep the allowed domains and groups to the people who run tasks.

### Sessions

- What the callback must check waits for ten minutes in an encrypted `__Host-downbeat_sign_in`
  cookie, cleared at the callback. A page address longer than 1 KB to come back to after sign-in
  is replaced by the Overview.
- The session is the encrypted cookie `__Host-downbeat_session`: `HttpOnly`, `Secure`,
  `SameSite=Lax`, for the whole host. `Lax`, not `Strict`, because the provider's redirect back
  and links from mail or chat come from another site and must still arrive signed in.
- On a loopback `http` URL the cookies go without `Secure` and therefore without the `__Host-`
  prefix.
- A session ends after `DOWNBEAT_SESSION_IDLE_HOURS` without use or
  `DOWNBEAT_SESSION_ABSOLUTE_HOURS` after sign-in; their defaults and limits are in the
  [environment reference](../reference/environment.md#the-console).
- The session holds the email, the CSRF token and its two times. Groups are checked only at
  sign-in, so someone removed from an allowed group keeps their session until it ends.
- Signing out clears the browser's cookie. The console keeps no list of sessions, so a copy of the
  cookie taken earlier works until its limits run out. To end every session at once, change the
  cookie key.

### Other protections

- Every form carries the session's CSRF token in a hidden field.
- Every page sends a strict Content Security Policy: scripts, styles and form posts only from the
  console itself, and no framing.

## Logs

The server logs each sign-in and sign-out as `sign_in` and `sign_out` at `info`, and each refused
sign-in as `sign_in_refused` at `warn` with its reason, with the person's email as `actor` when it
is known. What people do to tasks is in the [audit](../operate/screens.md), under their email.
