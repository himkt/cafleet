#!/bin/sh
set -eu

replace_once() {
  if ! awk -v needle="$1" -v replacement="$2" '
    index($0, needle) {
      start = index($0, needle)
      $0 = substr($0, 1, start - 1) replacement substr($0, start + length(needle))
      matches++
    }
    { print }
    END { if (matches != 1) exit 1 }
  ' "$3" > "$4"; then
    printf '%s\n' "Expected exactly one mutation site in $3: $1" >&2
    exit 1
  fi
}

expect_guard_failure() {
  expected=$1
  verifier=$2
  if output=$(lake env lean -DwarningAsError=true "$verifier" 2>&1); then
    printf '%s\n' "Mutation passed $verifier: expected $expected" >&2
    exit 1
  fi
  if ! printf '%s\n' "$output" | grep -F 'error:' | grep -Fq "$expected"; then
    printf '%s\n' "Expected $expected from $verifier" "$output" >&2
    exit 1
  fi
  printf '%s\n' "Rejected mutation: $expected"
}

mutate() (
  source=$1
  backup=$(mktemp)
  edited=$(mktemp)
  cp "$source" "$backup"
  trap 'cp "$backup" "$source"; rm -f "$backup" "$edited"' EXIT
  replace_once "$2" "$3" "$backup" "$edited"
  cp "$edited" "$source"
  if [ "$source" != ../SPEC.md ]; then
    if ! build=$(lake build Spec 2>&1); then
      printf '%s\n' "$build" >&2
      exit 1
    fi
  fi
  expect_guard_failure "$4" "$5"
)

mutate ../SPEC.md '[`Runtime.initial`](lean/Spec/Runtime.lean)' \
  '[`Runtime.initial`](lean/Spec/Events.lean)' \
  'Runtime.initial is defined in lean/Spec/Runtime.lean, linked to lean/Spec/Events.lean' check/Verify.lean

mutate Spec.lean 'import Spec.Runner.Interrupted' '' \
  'Spec.lean does not import Spec/Runner/Interrupted.lean' check/Imports.lean

mutate Spec/Runtime.lean 'theorem rejectsChangedEffects (accepted' \
  'theorem rejectsChangedEffects (_mutation : False) (accepted' \
  'Runtime.rejectsChangedEffects has a different type' check/Verify.lean

mutate Spec/Runtime.lean '  rejectsChangedEffects noTurnsAfterCompletion' \
  '  noTurnsAfterCompletion' \
  'Runtime.rejectsChangedEffects is missing the spec_entry label' check/Verify.lean
