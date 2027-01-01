# Access control

By default, every person admitted to the console and every API key in `DOWNBEAT_API_KEYS` has full
operator access. This guide walks through setting up each level of access control, from a simple
console email allowlist to built-in environment or database-backed roles and custom per-area and
per-queue policies.

See [Running and deploying](running.md#console-and-tls) for the base console OIDC settings
(`DOWNBEAT_CONSOLE_URL`, `DOWNBEAT_OIDC_*`, `DOWNBEAT_COOKIE_KEY`) and
[API and clients](api.md#http-json-rpc) for generating API keys with `<binary> keygen`.

## Choosing a setup

| Need | What to configure | Affects API keys? | Rust changes? |
| --- | --- | --- | --- |
| Small team, everyone is an operator | `DOWNBEAT_ALLOWED_EMAILS` (with optional `DOWNBEAT_ALLOWED_DOMAINS` / `DOWNBEAT_ALLOWED_GROUPS`) | No | No |
| Read-only viewers and full operators (console and/or API keys, static config) | `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR` | Yes (every key must have a role) | No |
| Live role management without restarts (`viewer`, `operator`, `admin`, and optional custom area/queue roles), with console `/access` UI and CLI | `DOWNBEAT_DATABASE_ROLES=true` (plus optional `Definition::role`) and `<binary> access` | Yes (every key must have a grant) | Only for custom roles |
| External role store or policy engine (your own Postgres tables, Casbin, OpenID AuthZEN) | `AccessArea`, `Queue`, and `Definition::access_for` | Yes (`.access_for` decides every key) | Yes |

Choose **one** role authority per server: `DOWNBEAT_ROLE_*`, `DOWNBEAT_DATABASE_ROLES=true`, **or**
`Definition::access_for`. Setting more than one is refused at startup.

## 1. Simple console allowlist (no roles)

Use `DOWNBEAT_ALLOWED_EMAILS` when you only need to restrict who can sign in to the console and
want every admitted person and every API key to keep full access.

### Personal `@gmail.com` accounts

```sh
export DOWNBEAT_OIDC_ISSUER=https://accounts.google.com
export DOWNBEAT_OIDC_CLIENT_ID="your-client-id"
export DOWNBEAT_OIDC_CLIENT_SECRET="your-client-secret"
export DOWNBEAT_ALLOWED_EMAILS="
alice@gmail.com
bob@gmail.com
"
```

### Google Workspace accounts

For Google Workspace, always gate on Google's `hd` (hosted domain) claim with
`DOWNBEAT_GROUPS_CLAIM=hd` and `DOWNBEAT_ALLOWED_GROUPS=<workspace-domain>`. Do not rely on
`DOWNBEAT_ALLOWED_DOMAINS` alone with Google, because an unmanaged personal Google account can
verify a corporate email without carrying an `hd` claim.

```sh
export DOWNBEAT_OIDC_ISSUER=https://accounts.google.com
export DOWNBEAT_OIDC_CLIENT_ID="your-client-id"
export DOWNBEAT_OIDC_CLIENT_SECRET="your-client-secret"
export DOWNBEAT_GROUPS_CLAIM=hd
export DOWNBEAT_ALLOWED_GROUPS=example.com
# Optional: restrict sign-in to specific Workspace members instead of the whole domain:
export DOWNBEAT_ALLOWED_EMAILS="
alice@example.com
bob@example.com
"
```

### How allowlists combine and revoke sessions

- `DOWNBEAT_ALLOWED_DOMAINS` and `DOWNBEAT_ALLOWED_EMAILS` are **ORed** together for the address
  check, and **ANDed** with `DOWNBEAT_ALLOWED_GROUPS` when groups are set:
  `(domain || email) && group`.
- To avoid accidental narrowing mistakes, startup refuses any email in `DOWNBEAT_ALLOWED_EMAILS`
  whose domain is already listed in `DOWNBEAT_ALLOWED_DOMAINS`.
- `DOWNBEAT_ALLOWED_EMAILS` accepts comma- or newline-separated verified email addresses (ASCII
  case-insensitive). Present-but-empty values for `DOWNBEAT_ALLOWED_DOMAINS`,
  `DOWNBEAT_ALLOWED_EMAILS`, or `DOWNBEAT_ALLOWED_GROUPS` are refused at startup so a misrendered
  template variable cannot silently widen access.
- Open console sessions re-check `DOWNBEAT_ALLOWED_DOMAINS` and `DOWNBEAT_ALLOWED_EMAILS` on every
  request, so removing someone and restarting revokes their session immediately.

## 2. Built-in roles (`DOWNBEAT_ROLE_VIEWER`, `DOWNBEAT_ROLE_OPERATOR`)

Two roles cover most teams without writing Rust:

- **`viewer`**: reads every console page and every read RPC method. Mutating console controls are
  hidden, and direct POSTs or write RPC calls return `403` / `forbidden` with no audit row.
- **`operator`**: full read and write access across every task, schedule, queue, and global pause.

### Entry syntax

Both `DOWNBEAT_ROLE_VIEWER` and `DOWNBEAT_ROLE_OPERATOR` accept comma- or newline-separated
entries:

| Entry | Matches | Notes |
| --- | --- | --- |
| `alice@example.com` | Verified console email | Bare email (no `email:` prefix); ASCII case-insensitive. |
| `domain:example.com` | Verified console email domain | ASCII case-insensitive. |
| `group:downbeat-ops` | Extracted OIDC group or role | Exact match against `DOWNBEAT_GROUPS_CLAIM`. |
| `key:billing-service` | API key name from `DOWNBEAT_API_KEYS` | Exact match; unknown key names are refused at startup. |

Important rules when either `DOWNBEAT_ROLE_*` variable is set:

- **Deny by default:** every key in `DOWNBEAT_API_KEYS` must appear in `DOWNBEAT_ROLE_VIEWER` or
  `DOWNBEAT_ROLE_OPERATOR` (unmapped keys are refused at startup), and enabling the console
  requires at least one person entry (`email`, `domain:`, or `group:`).
- **Widest role wins:** rules only add permissions. Someone matching both a viewer rule and an
  operator rule gets `operator`. To catch accidental narrowing mistakes, startup refuses a viewer
  email whose domain is already listed in `DOWNBEAT_ROLE_OPERATOR`.
- **Allowlists still apply:** if any `DOWNBEAT_ALLOWED_*` variable is also set, a person must pass
  both the allowlist and a role rule to sign in.
- **Fail-closed startup:** present-but-empty `DOWNBEAT_ALLOWED_*` or `DOWNBEAT_ROLE_*` variables
  are refused. `DOWNBEAT_ROLE_*` is also refused without `DOWNBEAT_LISTEN` or alongside
  `DOWNBEAT_LOCAL=true`.

### Recipe: Google Workspace or email-only team

```sh
export DOWNBEAT_OIDC_ISSUER=https://accounts.google.com
export DOWNBEAT_OIDC_CLIENT_ID="your-client-id"
export DOWNBEAT_OIDC_CLIENT_SECRET="your-client-secret"
export DOWNBEAT_GROUPS_CLAIM=hd
export DOWNBEAT_ALLOWED_GROUPS=example.com

export DOWNBEAT_ROLE_VIEWER="
alice@example.com
bob@example.com
key:metrics-reader
"
export DOWNBEAT_ROLE_OPERATOR="
carol@example.com
key:billing-service
"
```

### Recipe: Keycloak (nested realm or client roles)

`DOWNBEAT_GROUPS_CLAIM` follows a two-rule lookup: a value starting with `/` is an RFC 6901 JSON
Pointer into the ID token claims (escaping `~` as `~0` and `/` as `~1`); any other value is an
exact top-level claim name. Add extra OIDC scopes with `DOWNBEAT_OIDC_SCOPES` (comma- or
space-separated, added to `email profile`).

```sh
export DOWNBEAT_OIDC_ISSUER="https://sso.example.com/realms/prod"
export DOWNBEAT_OIDC_CLIENT_ID="downbeat"
export DOWNBEAT_OIDC_CLIENT_SECRET="your-client-secret"
export DOWNBEAT_OIDC_SCOPES="roles"

# Realm roles (or use "/resource_access/my.app/roles" for client roles):
export DOWNBEAT_GROUPS_CLAIM="/realm_access/roles"
export DOWNBEAT_ROLE_VIEWER="group:downbeat-viewer,key:metrics-reader"
export DOWNBEAT_ROLE_OPERATOR="group:downbeat-operator,key:deploy-bot"
```

### Recipe: Okta and Authentik

Configure your Okta or Authentik application to include a `groups` claim in the ID token, and
filter that claim at the provider (for example to `downbeat-*`) so the encrypted session cookie
stays under its 3,800-byte limit.

```sh
export DOWNBEAT_OIDC_ISSUER="https://example.okta.com/oauth2/default"
export DOWNBEAT_OIDC_CLIENT_ID="your-client-id"
export DOWNBEAT_OIDC_CLIENT_SECRET="your-client-secret"
export DOWNBEAT_OIDC_SCOPES="groups"
export DOWNBEAT_GROUPS_CLAIM="groups"

export DOWNBEAT_ROLE_VIEWER="group:downbeat-viewer"
export DOWNBEAT_ROLE_OPERATOR="group:downbeat-operator"
```

### Recipe: Auth0 (namespaced top-level claim)

Because Auth0 custom claims use a URL as a top-level JSON key, omit the leading `/` so
`DOWNBEAT_GROUPS_CLAIM` performs an exact top-level lookup rather than a JSON Pointer traversal:

```sh
export DOWNBEAT_OIDC_ISSUER="https://example.us.auth0.com/"
export DOWNBEAT_OIDC_CLIENT_ID="your-client-id"
export DOWNBEAT_OIDC_CLIENT_SECRET="your-client-secret"
export DOWNBEAT_GROUPS_CLAIM="https://example.com/roles"

export DOWNBEAT_ROLE_VIEWER="group:viewer"
export DOWNBEAT_ROLE_OPERATOR="group:operator"
```

### Recipe: Restricting RPC API keys

Generate one key per service:

```sh
<binary> keygen --name metrics-reader
<binary> keygen --name deploy-bot
```

Put every `name=<sha256>` entry in `DOWNBEAT_API_KEYS` and assign each key a role:

```sh
export DOWNBEAT_API_KEYS="metrics-reader=<sha256>,deploy-bot=<sha256>"
export DOWNBEAT_ROLE_VIEWER="key:metrics-reader"
export DOWNBEAT_ROLE_OPERATOR="key:deploy-bot"
```

Over `POST /rpc`, authorization refusals return HTTP `200` with JSON-RPC code `-32000` and
`error.data.code = "forbidden"`. `downbeat_client::types::ErrorCode` is `#[non_exhaustive]`, so
include a `_ =>` arm when matching on it:

```rust
use downbeat_client::methods::TasksStart;
use downbeat_client::types::{ErrorCode, StartRequest};

async fn start_or_report(client: &downbeat_client::Client, date: Date) -> anyhow::Result<()> {
    let call = TasksStart {
        name: "daily_report".into(),
        request: StartRequest::default().for_date(date),
        idempotency_key: None,
    };
    match client.call(call).await {
        Ok(started) => println!("started {}", started.run_id()),
        Err(downbeat_client::Error::Refused { error_code: Some(ErrorCode::Forbidden), message, .. }) => {
            eprintln!("access denied: {message}");
        }
        Err(downbeat_client::Error::Refused { error_code: Some(code), message, .. }) => match code {
            ErrorCode::NotFound => eprintln!("unknown task: {message}"),
            _ => eprintln!("refused ({code}): {message}"),
        },
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
```

## 3. Database-backed roles (`DOWNBEAT_DATABASE_ROLES=true`, `/access`, and `Definition::role`)

Use database-backed roles when you want live role management without restarting `server`—with
built-in `viewer`, `operator`, and `admin` roles, optional custom `AccessArea`/`Queue` roles via
`Definition::role`, multiple roles per subject, a built-in `/access` console UI, and an audit
trail for every grant change.

### Step 1: Enable database roles on `server`

```sh
export DOWNBEAT_DATABASE_URL="postgres://..."
export DOWNBEAT_LISTEN="0.0.0.0:7400"
export DOWNBEAT_DATABASE_ROLES=true
```

When using Google Workspace or console admins, pair this with `DOWNBEAT_GROUPS_CLAIM=hd` and
`DOWNBEAT_ALLOWED_GROUPS=<workspace-domain>` (or `DOWNBEAT_ALLOWED_DOMAINS` /
`DOWNBEAT_ALLOWED_EMAILS`) as an outer sign-in guard so a compromised admin session cannot admit
arbitrary outside addresses. If no `DOWNBEAT_ALLOWED_*` variable is set, `downbeat.access_grant`
alone gates console sign-in.

### Step 2: Optionally define custom roles in Rust (`Definition::role`)

To combine Postgres-backed live grants with scoped `AccessArea`s and queue pauses, attach areas to
pipelines/tasks and register named roles on `Definition`:

```rust
fn billing_with_roles() -> Definition<Market> {
    definition()
        .pipeline("billing", billing)
        .role(
            "payments_ops",
            Access::viewer()
                .allow_in(PAYMENTS, Actions::ALL.without(Action::MarkSucceeded))
                .allow_pause_queue(HEAVY),
        )
        .role("invoicing_bot", Access::none().allow_in(INVOICING, Action::Start))
}
```

- Role names use `[A-Za-z0-9_-]+`, cannot reuse `viewer`, `operator`, or `admin`, and must grant
  at least one permission. `Definition::role` is mutually exclusive with `Definition::access_for`
  and `DOWNBEAT_ROLE_*`, and requires `DOWNBEAT_DATABASE_ROLES=true` on a live server.
- `<binary> check` warns (without failing) when a role names an unused `AccessArea` or `Queue`,
  and `downbeat::testing::check(def)?.roles()` exposes the registered roles for unit tests.
- Deploy a new role to every server before granting it; stored role names not present in a build
  resolve to `Access::none()` (fail closed), log a startup warning, and show as unknown in `/access`.

### Step 3: Manage grants via CLI (`<binary> access`) and console (`/access`)

Run `<binary> access` from any environment with `DOWNBEAT_DATABASE_URL` (for example a deploy box,
CI runner, or admin container):

```sh
# Bootstrap the first console admin (CLI-only; email or group only)
<binary> access grant --email lead@example.com --role admin --note "bootstrap"

# Grant one or more roles per subject (idempotent replace)
<binary> access grant --email alice@example.com --role operator --note "oncall"
<binary> access grant --email bob@example.com --role payments_ops --role billing_ops
<binary> access grant --domain example.com --role viewer
<binary> access grant --group downbeat-ops --role operator
<binary> access grant --key invoicing-service --role invoicing_bot

# Inspect grants (bounded; default --limit 200, max 1000)
<binary> access list
<binary> access list --role payments_ops --limit 100

# Revoke all roles for a subject, or remove one role / demote an admin
<binary> access revoke --email bob@example.com --note "offboarded"
<binary> access revoke --email bob@example.com --role billing_ops
<binary> access revoke --email lead@example.com --role admin   # demotes plain admin to operator
<binary> access revoke --key invoicing-service
```

Once at least one `admin` exists, console admins can manage grants from **Records → Access**
(`/access`, shortcut `g x`):

- **Read-only for everyone else:** every signed-in user can view `/access` (with a **Show admins**
  link); `GET/POST /access/grant` and `POST /access/revoke` answer `403` for non-admins with no
  audit row. Under non-database authorities, `/access` returns `404` and is omitted from the sidebar.
- **Hybrid admin boundaries:** console admins can grant, edit, demote, or revoke *other* people's,
  domains', and groups' roles—including demoting or revoking another admin—through preview-then-confirm
  forms. Console admins cannot change their own resolved access (preventing self-lockout), cannot
  grant `admin` (CLI-only), and cannot modify `key` rows (`CLI only` in the table).

### How database-backed roles work

- **Deny by default, live updates, transactional auditing:** an empty `downbeat.access_grant`
  table and unmapped `DOWNBEAT_API_KEYS` are allowed at startup and fail closed at request time
  (`403` on the console, `forbidden` on RPC). Every request queries Postgres directly over the
  listener's existing pool with a 5-second timeout and no caching. Every grant, role update, and
  revoke (CLI and console) runs under a Postgres advisory lock and writes a `grant_access` or
  `revoke_access` row to `downbeat.audit` in the same transaction.
- **Multi-role union & domain-narrowing guard:** all roles on a subject and across matching
  `email`, `domain`, and `group` rows are unioned (widest permission wins). Granting an email whose
  resolved access is strictly narrower than its domain grant is refused; granting a domain lists up
  to 50 strictly narrower email grants that it shadows.
- **Allowlists and OIDC group cookies:** any configured `DOWNBEAT_ALLOWED_*` allowlist still
  applies as an outer gate. At sign-in, session cookies store only OIDC groups that match a `group`
  grant in `downbeat.access_grant` or `DOWNBEAT_ALLOWED_GROUPS`. Adding a new `group` grant takes
  effect for already-signed-in members at their next sign-in, and leaving an identity-provider group
  ends group-derived access (including group `admin`) when the session expires (or when
  `DOWNBEAT_COOKIE_KEY` is rotated); revoking the `group` grant itself applies on the next request.
- **Upgrading from 0.10.0:** migration 14 is additive (`breaking: false`), keeping the primary key
  `(subject_kind, subject)` and storing `role = 'operator'` on `admin` rows so 0.10.0 servers keep
  resolving admins as operators during rolling deploys. Manage `admin` and multi-role grants only
  with the new CLI or console, because the 0.10.0 CLI upsert does not clear `admin` or `extra_roles`.

## 4. Custom access control (`AccessArea`, `Queue`, `Definition::access_for`)

Use custom access control when you need per-area permissions, queue-scoped pauses, write-only API
keys, or rules stored in Postgres, Casbin, or OpenID AuthZEN. For a complete multi-pipeline
product example, read [`crates/downbeat/examples/market/access.rs`](../crates/downbeat/examples/market/access.rs)
and its tests in [`crates/downbeat/examples/market/tests/access.rs`](../crates/downbeat/examples/market/tests/access.rs).

### Step 1: Attach `AccessArea`s and `Queue`s to pipelines and tasks

Define each `AccessArea` and `Queue` once as a `const` (invalid names fail to compile). Call
`.access_area(...)` on a pipeline to cover all its tasks, and/or on an individual task entry to
add another area. Leave sensitive global tasks (such as `housekeeping` in the market example)
without an area so only callers with `everywhere` access can act on them.

```rust
use downbeat::access::{Access, Action, Actions, Who};

const PAYMENTS: AccessArea = AccessArea::named("payments");
const INVOICING: AccessArea = AccessArea::named("invoicing");
const AREAS: [AccessArea; 2] = [PAYMENTS, INVOICING];
const HEAVY: Queue = Queue::named("heavy");

#[task]
async fn charge_card(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn send_invoice(_run: Run) -> TaskResult<()> {
    Ok(())
}

fn billing(pipeline: &mut Pipeline<Market>) {
    pipeline.access_area(PAYMENTS);
    pipeline.task(charge_card).queue(HEAVY).schedule(daily_at([time!("09:00")]));
    // Entry-level areas add to the pipeline's areas.
    pipeline.task(send_invoice).after(charge_card).access_area(INVOICING);
}
```

### Step 2: Register `.access_for(...)` on `Definition`

#### OIDC groups, scoped operators, queue pauses, and write-only API keys

```rust
async fn resolve_access(who: Who) -> Access {
    // Write-only API key: can only start tasks in INVOICING, cannot read anything.
    if who.key_name() == Some("invoicing-bot") {
        return Access::none().allow_in(INVOICING, Action::Start);
    }
    // Scoped operator: views everything, acts in PAYMENTS except mark_succeeded,
    // and may pause or resume the HEAVY queue (never other queues or Pause everything).
    if who.in_group("payments-ops") {
        return Access::viewer()
            .allow_in(PAYMENTS, Actions::ALL.without(Action::MarkSucceeded))
            .allow_pause_queue(HEAVY);
    }
    // Case-insensitive email check (OIDC providers may preserve mixed case).
    if who.has_email("admin@example.com") {
        return Access::operator();
    }
    Access::none()
}

fn billing_definition() -> Definition<Market> {
    definition().pipeline("billing", billing).access_for(resolve_access)
}
```

When `Definition::access_for` is set without any `DOWNBEAT_ALLOWED_*` variable, `.access_for` is
the sole console sign-in gate, so always default unknown callers to `Access::none()`. For
`who.groups()` and `who.in_group(...)` to receive OIDC groups under `Definition::access_for`, set
`DOWNBEAT_GROUPS_CLAIM` explicitly (for example `DOWNBEAT_GROUPS_CLAIM=groups` or
`DOWNBEAT_GROUPS_CLAIM=/realm_access/roles`); otherwise groups are omitted from the session cookie
unless `DOWNBEAT_ALLOWED_GROUPS` is set. Note also that `Actions::ALL` grows if a future release
adds a mutating `Action`; use `Actions::of(&[...])` when a grant must remain a fixed set across
upgrades.

#### Custom per-area roles from your own Postgres table

If you only need `viewer`, `operator`, `admin`, or named `Definition::role` roles stored in
Postgres, use the built-in
[database-backed roles](#3-database-backed-roles-downbeat_database_rolestrue-access-and-definitionrole)
instead. When you need per-area or per-queue grants from your product's own tables, initialize the
database pool lazily inside `.access_for` with `tokio::sync::OnceCell` rather than inside
`definition()`: `<binary> check` calls `definition()` without a Tokio runtime, whereas
`.access_for` runs on the server's runtime. `get_or_try_init` caches only a successful connection
and retries on transient startup failures, and returning `Result<Access, E>` fails closed (`503`
on the console without clearing the session cookie, `internal` over RPC):

```rust
fn access_from_role_store<Store, F, OpenFut, LoadFut>(
    open_pool: F,
    load_rows: fn(Store, Who) -> LoadFut,
) -> Definition<Market>
where
    Store: Clone + Send + Sync + 'static,
    F: Fn() -> OpenFut + Send + Sync + 'static,
    OpenFut: std::future::Future<Output = anyhow::Result<Store>> + Send + 'static,
    LoadFut: std::future::Future<Output = anyhow::Result<Option<Vec<(String, String)>>>> + Send + 'static,
{
    let pool = std::sync::Arc::new(tokio::sync::OnceCell::<Store>::new());
    let open_pool = std::sync::Arc::new(open_pool);
    definition().pipeline("billing", billing).access_for(move |who| {
        let pool = pool.clone();
        let open_pool = open_pool.clone();
        async move {
            let store = pool.get_or_try_init(|| open_pool()).await?.clone();
            let Some(rows) = load_rows(store, who).await? else {
                return Ok::<_, anyhow::Error>(Access::none());
            };
            AREAS.into_iter().try_fold(Access::viewer(), |access, area| {
                let actions: Actions = rows
                    .iter()
                    .filter(|(name, _)| name == area.name())
                    .map(|(_, word)| word.parse::<Action>())
                    .collect::<Result<Actions, _>>()?;
                Ok::<_, anyhow::Error>(access.allow_in(area, actions))
            })
        }
    })
}
```

#### Policy engine (Casbin or OpenID AuthZEN)

Check view permission first (returning `Access::none()` if denied), then evaluate `AREAS × Action::ALL`.
For a remote policy server such as OpenID AuthZEN, send one batched evaluation request for those
pairs—and cache inside the hook if your revocation window allows—so calls stay well inside the
5-second hook timeout:

```rust
async fn access_from_policy_engine<F, Fut>(who: &Who, check_pair: F) -> anyhow::Result<Access>
where
    F: Fn(&Who, &str, &str) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<bool>>,
{
    if !check_pair(who, "*", "view").await? {
        return Ok(Access::none());
    }
    let mut access = Access::viewer();
    for area in AREAS {
        let mut allowed = Actions::NONE;
        for &action in Action::ALL {
            if check_pair(who, area.name(), action.as_str()).await? {
                allowed = allowed.with(action);
            }
        }
        access = access.allow_in(area, allowed);
    }
    Ok(access)
}
```

### Step 3: Inspect statically and test without Postgres

Run `<binary> check` to verify every task's areas and print the reverse `area -> tasks` index
(including unscoped tasks). `<binary> check`, `downbeat::testing::check`, and `server` startup all
refuse a definition that declares access areas without `.access_for` or `.role(...)`. `<binary> tasks` shows each
task's areas beside its pipeline and queue.

```sh
<binary> check
<binary> tasks
```

Test area coverage, queue coverage, and your `.access_for` rules in `cargo test` without Postgres
using `downbeat::testing::check`:

```rust
async fn check_billing_access() {
    let checked = downbeat::testing::check(billing_definition()).unwrap();
    assert_eq!(checked.areas(), &std::collections::BTreeSet::from(AREAS));
    assert_eq!(checked.queues(), &std::collections::BTreeSet::from([Queue::DEFAULT, HEAVY]));

    let bot = resolve_access(Who::key("invoicing-bot")).await;
    assert!(!bot.can_view());
    assert_eq!(bot, Access::none().allow_in(INVOICING, Action::Start));
    assert!(checked.allows(&bot, Action::Start, send_invoice));
    assert!(!checked.allows(&bot, Action::Start, charge_card));
    assert!(!checked.allows_pause_queue(&bot, HEAVY));

    let ops = resolve_access(Who::person("ops@example.com", "sub-1").with_groups(["payments-ops"])).await;
    assert!(ops.can_view());
    assert!(checked.allows(&ops, Action::Start, charge_card));
    assert!(!checked.allows(&ops, Action::MarkSucceeded, charge_card));
    assert!(checked.allows_pause_queue(&ops, HEAVY));
    assert!(!checked.allows_pause_queue(&ops, Queue::DEFAULT));
}
```

`check` inspects static `area -> tasks` coverage only; it never calls `.access_for`.

## 5. Previewing locally (`DOWNBEAT_LOCAL_ROLE`)

When running locally with `DOWNBEAT_LOCAL=true`, set `DOWNBEAT_LOCAL_ROLE` to `viewer`, `operator`,
or any custom `Definition::role` name to preview access control across both the local console and
`POST /rpc` (using `LOCAL_DEVELOPMENT_KEY`) without setting up an OIDC provider:

```sh
# Preview the built-in market example console in read-only mode:
DOWNBEAT_LOCAL_ROLE=viewer mise run demo
```

Or against your own product binary:

```sh
export DOWNBEAT_DATABASE_URL=postgres://localhost/myproduct
export DOWNBEAT_LOCAL=true
export DOWNBEAT_LOCAL_ROLE=viewer
cargo run -- server worker
```

- With `DOWNBEAT_LOCAL_ROLE=viewer`, the console sidebar shows `local@localhost · viewer · local mode`,
  hides mutating controls, answers `403` on mutating POSTs, and returns `forbidden` on write RPC
  calls.
- With `DOWNBEAT_LOCAL_ROLE` unset, local mode stays unrestricted (`local@localhost · local mode`).
- `DOWNBEAT_LOCAL_ROLE` is refused unless `DOWNBEAT_LOCAL=true` is set, and refuses empty, `admin`,
  or unrecognized values. In local mode, `DOWNBEAT_LOCAL=true` bypasses `Definition::access_for`,
  and bypasses `Definition::role` unless `DOWNBEAT_LOCAL_ROLE` names a defined role (logged at
  startup).

## Enforcement rules and operational checklist

- **Global reads:** viewing is a single `view: bool` flag (`Access::viewer()`), never filtered per
  task or pipeline.
- **Write-only callers:** a key with `Access::none().allow_in(...)` (or `.allow_pause_queue(...)`)
  can call its permitted writes, receives `forbidden` on every read method and on unknown targets
  (no existence oracle and no area or queue names in refusal messages), and a write-only person
  receives `403` with no cookie on the console.
- **Linked tasks, cancels, backfills, and pauses:**
  - Permission is checked on the tasks a request names; downstream tasks linked by `.after(...)`
    belong to the definition.
  - `chains.cancel` checks the chain's `first_task`; `backfills.cancel` checks the backfill's root
    task.
  - `backfills.start` checks the root task, `run_first`, and `ignore_conditions_of` (not
    `leave_out`).
  - `Access::allow_pause_queue(queue)` grants both `Action::Pause` and `Action::Resume` on that
    queue only. Pausing everything (`PauseKind::All`), pausing other queues, and acting on unscoped
    tasks or removed tasks/schedules require `everywhere` permission.
- **Cookies and OIDC groups:** encoded session cookies are capped at 3,800 bytes. Under
  `DOWNBEAT_ROLE_*` and `DOWNBEAT_DATABASE_ROLES=true`, only groups matching
  `DOWNBEAT_ALLOWED_GROUPS` or an active `group` rule/grant are stored in the cookie. Under
  `Definition::access_for`, when `DOWNBEAT_GROUPS_CLAIM` is explicitly set, all groups from that
  claim are stored in the cookie unfiltered (so filter large group claims at the provider);
  otherwise, if `DOWNBEAT_ALLOWED_GROUPS` is set, only matching groups from the default `groups`
  claim are stored; if neither is set, no groups are stored.
- **Runtime guarantees:** `DOWNBEAT_DATABASE_ROLES=true` and `Definition::access_for` both enforce
  a 5-second timeout, perform no internal caching, and fail closed (`503` on the console without
  clearing the session cookie, `internal` over RPC) on lookup errors. `.access_for` also runs
  behind a panic guard and logs a one-time warning if it grants an `AccessArea` or `Queue` that no
  task in the definition uses. Products own any caching or break-glass fallback.
- **Rotating `DOWNBEAT_COOKIE_KEY`:** because a session cookie keeps the filtered group snapshot
  captured at sign-in, rotate `DOWNBEAT_COOKIE_KEY` whenever you switch the active access authority
  or change `DOWNBEAT_GROUPS_CLAIM` or `DOWNBEAT_ALLOWED_GROUPS`.
- **Upgrading from 0.9:** 0.9 servers refuse the new `DOWNBEAT_*` access variables at startup and
  strip the new `subject` and `groups` session cookie fields if they renew a cookie. Upgrade all
  servers before enabling `DOWNBEAT_ALLOWED_EMAILS`, `DOWNBEAT_OIDC_SCOPES`, `DOWNBEAT_ROLE_*`,
  `DOWNBEAT_DATABASE_ROLES`, `DOWNBEAT_LOCAL_ROLE`, or `Definition::access_for`.

## Troubleshooting startup refusals

| Startup error | Cause and fix |
| --- | --- |
| `tasks declare access areas, but Definition::access_for is not set and no Definition::role is defined` | One or more pipelines/tasks call `.access_area(...)` without `.access_for(...)` or `.role(...)` on `Definition`. Register one of them or remove the areas. |
| `Definition::role requires DOWNBEAT_DATABASE_ROLES=true` | Roles are registered on `Definition` without enabling database roles on a live server. Set `DOWNBEAT_DATABASE_ROLES=true` (or use `DOWNBEAT_LOCAL=true` locally). |
| `DOWNBEAT_ROLE_VIEWER and DOWNBEAT_ROLE_OPERATOR cannot be used when Definition::access_for is set` | Both env roles and `.access_for` are configured. Pick one authority per server. |
| `DOWNBEAT_DATABASE_ROLES=true cannot be used with …` | `DOWNBEAT_DATABASE_ROLES=true` is mutually exclusive with `DOWNBEAT_ROLE_*`, `Definition::access_for`, and `DOWNBEAT_LOCAL=true`. Pick one authority per server. |
| `DOWNBEAT_DATABASE_ROLES=true requires DOWNBEAT_LISTEN to be set` | Set `DOWNBEAT_LISTEN` (and `DOWNBEAT_API_KEYS` and/or `DOWNBEAT_CONSOLE_URL`) on servers that use database roles. |
| `API key … in DOWNBEAT_API_KEYS has no key:… entry in DOWNBEAT_ROLE_VIEWER or DOWNBEAT_ROLE_OPERATOR` | Once either `DOWNBEAT_ROLE_*` variable is set, every key in `DOWNBEAT_API_KEYS` must appear as `key:<name>` in `DOWNBEAT_ROLE_VIEWER` or `DOWNBEAT_ROLE_OPERATOR`. |
| `DOWNBEAT_ROLE_* item N …` (`email:` prefix or unknown key) | Write bare emails (`alice@example.com`, no `email:` prefix) and ensure every `key:<name>` matches an entry in `DOWNBEAT_API_KEYS`. |
| `DOWNBEAT_ALLOWED_EMAILS` email already covered by `DOWNBEAT_ALLOWED_DOMAINS` | Remove the domain or the redundant email; the two variables are ORed, not intersected. |
| `DOWNBEAT_ROLE_VIEWER` email covered by `DOWNBEAT_ROLE_OPERATOR` domain | Role rules only add permissions, so an operator `domain:` overrides a viewer email. Remove the domain or switch to explicit emails/groups. |
| `DOWNBEAT_LOCAL_ROLE works only with DOWNBEAT_LOCAL=true` | Unset `DOWNBEAT_LOCAL_ROLE` outside local development, or set `DOWNBEAT_LOCAL=true`. |
