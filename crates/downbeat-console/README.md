# downbeat-console

The console of [downbeat](https://github.com/downbeat-rs/downbeat): OpenID Connect sign-in, grants by scheduler and scope in its configuration file, and the screens for seeing and controlling jobs, in front of any number of schedulers. It keeps no database.

Download the binary for your machine from the repository's
[releases](https://github.com/downbeat-rs/downbeat/releases): Linux on x86_64 or aarch64, with the
screens built in. Each archive has a `.sha256` file beside it.

Or build it from a checkout of the repository (the screens are built with Bun and compiled into
the binary):

```sh
(cd crates/downbeat-console/web && bun install --frozen-lockfile && bun run build)
cargo build --release -p downbeat-console
target/release/downbeat-console --local   # beside a scheduler started with --local
```

Deploying it is described in [the console guide](https://github.com/downbeat-rs/downbeat/blob/main/docs/guide/06-console.md).

Licensed under the MIT license.
