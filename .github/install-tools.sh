#!/usr/bin/env bash
# Installs the pinned versions of the tools mise.toml lists, for CI, which does not use mise. Each
# download is checked against its SHA-256, so a replaced release asset fails the build. Arguments
# name the tools to install: shellcheck, actionlint, cargo-audit.
set -euo pipefail

bin="$HOME/.local/bin"
mkdir -p "$bin"
echo "$bin" >>"$GITHUB_PATH"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Downloads $1, checks it against $2 and unpacks it into $work.
fetch() {
  curl --proto '=https' --tlsv1.2 --silent --show-error --fail --location \
    --retry 3 --retry-delay 2 --connect-timeout 15 --max-time 120 \
    --output "$work/archive" "$1"
  echo "$2  $work/archive" | sha256sum --check --quiet
  tar --extract --file "$work/archive" --directory "$work"
}

for tool in "$@"; do
  case "$tool" in
    shellcheck)
      fetch https://github.com/koalaman/shellcheck/releases/download/v0.11.0/shellcheck-v0.11.0.linux.x86_64.tar.xz \
        8c3be12b05d5c177a04c29e3c78ce89ac86f1595681cab149b65b97c4e227198
      install "$work/shellcheck-v0.11.0/shellcheck" "$bin"
      ;;
    actionlint)
      fetch https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz \
        8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
      install "$work/actionlint" "$bin"
      ;;
    cargo-audit)
      fetch https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv0.23.0/cargo-audit-x86_64-unknown-linux-musl-v0.23.0.tgz \
        4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811
      install "$work/cargo-audit-x86_64-unknown-linux-musl-v0.23.0/cargo-audit" "$bin"
      ;;
    *)
      echo "unknown tool: $tool" >&2
      exit 1
      ;;
  esac
done
