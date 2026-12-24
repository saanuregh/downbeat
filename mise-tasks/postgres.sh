# shellcheck shell=bash
# Sourced by the tasks that need a database, and not a task itself (it is not executable): starts a
# throwaway Postgres in a podman container, with its data in memory and its port on 127.0.0.1
# only, removes it on exit, and exports DEV_PG_URL for its `postgres` database.
# DEV_PG_IMAGE picks the Postgres image, such as docker.io/library/postgres:16.16 to test the oldest
# supported version.
# DEV_PG_OPTIONS adds server settings, such as `-c max_connections=5000`; a later setting wins.
# DEV_PG_ON_DISK, when set, keeps the data in a volume on disk instead, removed with the
# container, so that with `-c fsync=on` every commit waits for its flush.
postgres_image="${DEV_PG_IMAGE:-docker.io/library/postgres:18.7}"
if [ -n "${DEV_PG_OPTIONS:-}" ]; then
  mapfile -d '' -t postgres_options < <(
    python3 -I -c 'import os, shlex, sys; [sys.stdout.write(arg + "\0") for arg in shlex.split(os.environ["DEV_PG_OPTIONS"])]'
  )
  wait "$!"
else
  postgres_options=()
fi
# The image's declared volumes are where it keeps its data: /var/lib/postgresql/data up to
# Postgres 17, /var/lib/postgresql from 18 on.
podman image exists "$postgres_image" || podman pull --quiet "$postgres_image" >/dev/null
postgres_volumes="$(podman image inspect --format '{{range $path, $_ := .Config.Volumes}}{{$path}}{{"\n"}}{{end}}' "$postgres_image")"
mapfile -t postgres_paths <<<"$postgres_volumes"
postgres_data=()
for postgres_path in "${postgres_paths[@]}"; do
  [ -n "$postgres_path" ] || continue
  if [ -n "${DEV_PG_ON_DISK:-}" ]; then
    postgres_data+=(--volume "$postgres_path")
  else
    postgres_data+=(--tmpfs "$postgres_path")
  fi
done
if [ -n "${DEV_PG_ON_DISK:-}" ]; then
  postgres_fast=()
else
  postgres_fast=(-c synchronous_commit=off -c full_page_writes=off)
fi
postgres_container="$(podman run --detach --rm ${postgres_data[@]+"${postgres_data[@]}"} --shm-size 256m \
  --publish 127.0.0.1::5432 --env POSTGRES_USER=downbeat --env POSTGRES_HOST_AUTH_METHOD=trust \
  "$postgres_image" -c max_connections=400 -c fsync=off ${postgres_fast[@]+"${postgres_fast[@]}"} \
  ${postgres_options[@]+"${postgres_options[@]}"})"
stop_postgres() {
  podman rm --force --volumes --time 0 "$postgres_container" >/dev/null 2>&1 || true
}
trap stop_postgres EXIT
# The image first sets up the cluster with a server that listens on no TCP port, so a TCP check
# passes only once the real server is up.
for _ in $(seq 120); do
  podman exec "$postgres_container" pg_isready --quiet --host 127.0.0.1 --username downbeat && break
  sleep 0.5
done
podman exec "$postgres_container" pg_isready --quiet --host 127.0.0.1 --username downbeat
postgres_port="$(podman port "$postgres_container" 5432/tcp)"
export DEV_PG_URL="postgres://downbeat@127.0.0.1:${postgres_port##*:}/postgres"
