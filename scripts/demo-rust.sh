#!/usr/bin/env bash
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"
cargo build --workspace --locked
run_dir="$(mktemp -d "${TMPDIR:-/tmp}/codeana-demo.XXXXXX")"
daemon_pid=""
cleanup() {
  if [[ -n "$daemon_pid" ]]; then
    kill "$daemon_pid" 2>/dev/null || true
    wait "$daemon_pid" 2>/dev/null || true
  fi
  rm -rf "$run_dir"
}
trap cleanup EXIT
cp -R tests/fixtures/java/base "$run_dir/project"
./target/debug/codeana-daemon --home "$run_dir/home" --dev-mock-fixtures "$repo_root/tests/fixtures/mock.json" >"$run_dir/daemon.log" 2>&1 &
daemon_pid=$!
for _ in {1..100}; do
  if ./target/debug/codeana-cli --home "$run_dir/home" daemon status >/dev/null 2>&1; then break; fi
  sleep 0.05
done
cli() { ./target/debug/codeana-cli --home "$run_dir/home" --project "$run_dir/project" "$@"; }
git_fixture() {
  git -C "$run_dir/project" -c user.name=Fixture -c user.email=fixture@example.test -c commit.gpgsign=false "$@"
}
git_fixture init -q
git_fixture add -A -f
git_fixture commit -qm before
before="$(git_fixture rev-parse HEAD)"
cli index build
cli calls main
cli call-sites main
cp tests/fixtures/java/edited/src/App.java "$run_dir/project/src/App.java"
git_fixture add -A -f
git_fixture commit -qm after
after="$(git_fixture rev-parse HEAD)"
cli index build
cli compare "$before" "$after"
cli source greet
cli storage gc
